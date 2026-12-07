use mf_drift::{
    audit_catalogue_entries, builtin_stack_catalogue, detect_drift_and_generate_imports,
    evaluate_cel_expression, evaluate_policies, parse_cloud_inventory_json,
    verify_wasm_extension_bytes, CloudResourceSnapshot, DriftError, PolicyRule,
    WasmExtensionManifest, FORBIDDEN_LICENSES, FORBIDDEN_SHIPPED_TOOLS,
};
use mf_protocol::{
    sha256_hex, BrowserProofReport, CloudProvider, DriftKind, ExternalCheckSignal,
    IacBlastRadiusReport, ProofBundleInput, ProtocolError, ResourceActionCounts, RiskLevel,
    SqlMigrationLintReport, StackComponentEntry, TriForkProofReport,
};
use serde_json::json;
use std::collections::BTreeMap;

// ---------------------------------------------------------------------------
// 1. Brownfield Inventory Parsing (Makefast, AWS Cloud Control, GCP CAI)
// ---------------------------------------------------------------------------

#[test]
fn parses_aws_cloud_control_resource_descriptions_and_normalizes_types() {
    let raw_aws = r#"{
        "TypeName": "AWS::S3::Bucket",
        "ResourceDescriptions": [
            {
                "Identifier": "checkout-audit-logs",
                "Properties": "{\"BucketName\":\"checkout-audit-logs\",\"PublicAccessBlockConfiguration\":{\"BlockPublicAcls\":true},\"Tags\":[{\"Key\":\"Name\",\"Value\":\"audit-logs-prod\"},{\"Key\":\"kubernetes.io/cluster/main\",\"Value\":\"owned\"}]}"
            },
            {
                "TypeName": "AWS::EC2::VPC",
                "Identifier": "vpc-0a1b2c3d4e",
                "Properties": {
                    "CidrBlock": "10.42.0.0/16",
                    "EnableDnsHostnames": true
                }
            },
            {
                "TypeName": "AWS::DynamoDB::Table",
                "Identifier": "idempotency-keys",
                "Properties": "{\"TableName\":\"idempotency-keys\",\"BillingMode\":\"PAY_PER_REQUEST\"}"
            }
        ]
    }"#;

    let snapshots = parse_cloud_inventory_json(raw_aws).expect("valid AWS Cloud Control JSON");
    assert_eq!(snapshots.len(), 3);

    assert_eq!(snapshots[0].resource_type, "aws_s3_bucket");
    assert_eq!(snapshots[0].resource_id, "checkout-audit-logs");
    assert_eq!(
        snapshots[0].suggested_name.as_deref(),
        Some("audit-logs-prod")
    );
    assert_eq!(
        snapshots[0].attributes.get("bucket_name"),
        Some(&json!("checkout-audit-logs"))
    );
    assert_eq!(
        snapshots[0].attributes.get("tags"),
        Some(&json!({
            "Name": "audit-logs-prod",
            "kubernetes.io/cluster/main": "owned"
        }))
    );

    assert_eq!(snapshots[1].resource_type, "aws_vpc");
    assert_eq!(snapshots[1].resource_id, "vpc-0a1b2c3d4e");
    assert_eq!(
        snapshots[1].attributes.get("cidr_block"),
        Some(&json!("10.42.0.0/16"))
    );
    assert_eq!(
        snapshots[1].attributes.get("enable_dns_hostnames"),
        Some(&json!(true))
    );

    assert_eq!(snapshots[2].resource_type, "aws_dynamodb_table");
    assert_eq!(snapshots[2].resource_id, "idempotency-keys");
}

#[test]
fn parses_gcp_cloud_asset_inventory_shapes() {
    let raw_gcp = r#"{
        "assets": [
            {
                "name": "//storage.googleapis.com/mf-prod-artifacts",
                "assetType": "storage.googleapis.com/Bucket",
                "resource": {
                    "version": "v1",
                    "location": "US-CENTRAL1",
                    "data": {
                        "id": "mf-prod-artifacts",
                        "name": "mf-prod-artifacts",
                        "storageClass": "STANDARD",
                        "uniformBucketLevelAccess": { "enabled": true },
                        "labels": {
                            "env": "prod",
                            "app.kubernetes.io/managed-by": "makefast"
                        }
                    }
                }
            },
            {
                "name": "//compute.googleapis.com/projects/acme-prod/global/networks/core-vpc",
                "assetType": "compute.googleapis.com/Network",
                "resource": {
                    "version": "v1",
                    "data": {
                        "name": "core-vpc",
                        "autoCreateSubnetworks": false
                    }
                }
            },
            {
                "name": "//sqladmin.googleapis.com/projects/acme-prod/instances/orders-pg",
                "assetType": "sqladmin.googleapis.com/Instance",
                "displayName": "orders-pg"
            }
        ]
    }"#;

    let snapshots = parse_cloud_inventory_json(raw_gcp).expect("valid GCP CAI JSON");
    assert_eq!(snapshots.len(), 3);

    assert_eq!(snapshots[0].resource_type, "google_storage_bucket");
    assert_eq!(snapshots[0].resource_id, "mf-prod-artifacts");
    assert_eq!(
        snapshots[0].attributes.get("storage_class"),
        Some(&json!("STANDARD"))
    );
    assert_eq!(
        snapshots[0].attributes.get("labels"),
        Some(&json!({
            "env": "prod",
            "app.kubernetes.io/managed-by": "makefast"
        }))
    );

    assert_eq!(snapshots[1].resource_type, "google_compute_network");
    assert_eq!(
        snapshots[1].resource_id,
        "projects/acme-prod/global/networks/core-vpc"
    );
    assert_eq!(snapshots[1].suggested_name.as_deref(), Some("core-vpc"));
    assert_eq!(
        snapshots[1].attributes.get("auto_create_subnetworks"),
        Some(&json!(false))
    );

    assert_eq!(snapshots[2].resource_type, "google_sql_database_instance");
    assert_eq!(
        snapshots[2].resource_id,
        "projects/acme-prod/instances/orders-pg"
    );
}

#[test]
fn parses_makefast_native_inventory_and_rejects_malformed_inputs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let inv_path = dir.path().join("inventory.json");
    let payload = r#"[
        {
            "resource_type": "aws_kms_key",
            "resource_id": "1234abcd-12ab-34cd-56ef-1234567890ab",
            "suggested_name": "receipt_signing_kms",
            "attributes": {
                "enable_key_rotation": true,
                "deletion_window_in_days": 30
            }
        }
    ]"#;
    std::fs::write(&inv_path, payload).expect("write inventory");
    let read_back = std::fs::read_to_string(&inv_path).expect("read inventory");
    let snaps = parse_cloud_inventory_json(&read_back).expect("parse native inventory");
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].resource_type, "aws_kms_key");

    // Reject injection attempt in resource_type
    let bad_type =
        r#"[{"resource_type":"aws_vpc\" }\nprovisioner \"local-exec\" {","resource_id":"vpc-1"}]"#;
    assert!(matches!(
        parse_cloud_inventory_json(bad_type),
        Err(DriftError::InvalidResource(_))
    ));

    // Reject invalid JSON
    assert!(matches!(
        parse_cloud_inventory_json("{not valid json"),
        Err(DriftError::InvalidInventoryJson(_))
    ));
}

// ---------------------------------------------------------------------------
// 2. Drift Detection & Injection-Safe OpenTofu 1.8+ Import HCL Generation
// ---------------------------------------------------------------------------

#[test]
fn detects_unmanaged_modified_and_missing_drift_against_tfstate_v4() {
    let tfstate = r#"{
        "version": 4,
        "terraform_version": "1.8.8",
        "serial": 12,
        "resources": [
            {
                "mode": "data",
                "type": "aws_caller_identity",
                "name": "current",
                "instances": [
                    { "attributes": { "id": "123456789012" } }
                ]
            },
            {
                "mode": "managed",
                "type": "aws_vpc",
                "name": "clean_vpc",
                "instances": [
                    {
                        "attributes": {
                            "id": "vpc-clean",
                            "arn": "arn:aws:ec2:us-east-1:123456789012:vpc/vpc-clean",
                            "cidr_block": "10.0.0.0/16",
                            "enable_dns_hostnames": true
                        }
                    }
                ]
            },
            {
                "mode": "managed",
                "type": "aws_s3_bucket",
                "name": "drifted_bucket",
                "instances": [
                    {
                        "attributes": {
                            "id": "prod-data-bucket",
                            "acl": "private",
                            "versioning": "Enabled",
                            "tags": { "env": "prod" }
                        }
                    }
                ]
            },
            {
                "module": "module.edge",
                "mode": "managed",
                "type": "aws_security_group",
                "name": "deleted_in_console",
                "instances": [
                    {
                        "attributes": {
                            "id": "sg-missing999",
                            "description": "edge ingress"
                        }
                    }
                ]
            }
        ]
    }"#;

    let live_cloud = vec![
        // 1. Clean in-sync resource (state has extra `arn` and `id` metadata -> must NOT false-positive)
        CloudResourceSnapshot {
            resource_type: "aws_vpc".to_string(),
            resource_id: "vpc-clean".to_string(),
            suggested_name: Some("clean_vpc".to_string()),
            attributes: BTreeMap::from([
                ("cidr_block".to_string(), json!("10.0.0.0/16")),
                ("enable_dns_hostnames".to_string(), json!(true)),
            ]),
        },
        // 2. Modified in cloud (`acl` and `tags` changed)
        CloudResourceSnapshot {
            resource_type: "aws_s3_bucket".to_string(),
            resource_id: "prod-data-bucket".to_string(),
            suggested_name: Some("drifted_bucket".to_string()),
            attributes: BTreeMap::from([
                ("acl".to_string(), json!("public-read")),
                ("versioning".to_string(), json!("Enabled")),
                (
                    "tags".to_string(),
                    json!({ "env": "prod", "hotfix": "manual" }),
                ),
            ]),
        },
        // 3. Unmanaged clickops resource created outside OpenTofu
        CloudResourceSnapshot {
            resource_type: "aws_sqs_queue".to_string(),
            resource_id: "https://sqs.us-east-1.amazonaws.com/123456789012/dlq-events".to_string(),
            suggested_name: Some("dlq-events".to_string()),
            attributes: BTreeMap::from([
                ("name".to_string(), json!("dlq-events")),
                ("message_retention_seconds".to_string(), json!(1209600)),
            ]),
        },
    ];

    let report = detect_drift_and_generate_imports(CloudProvider::Aws, &live_cloud, Some(tfstate))
        .expect("drift analysis succeeds");

    assert_eq!(report.provider, CloudProvider::Aws);
    assert_eq!(report.scanned_resources, 3);
    assert!(
        !report.zero_diff_ready,
        "conflicting ModifiedInCloud and MissingFromCloud must set zero_diff_ready = false"
    );
    assert_eq!(report.findings.len(), 3);

    let modified = report
        .findings
        .iter()
        .find(|f| f.kind == DriftKind::ModifiedInCloud)
        .expect("ModifiedInCloud finding");
    assert_eq!(modified.address, "aws_s3_bucket.drifted_bucket");
    assert_eq!(modified.changed_attributes, vec!["acl", "tags"]);

    let unmanaged = report
        .findings
        .iter()
        .find(|f| f.kind == DriftKind::UnmanagedInCloud)
        .expect("UnmanagedInCloud finding");
    assert_eq!(unmanaged.address, "aws_sqs_queue.dlq_events");

    let missing = report
        .findings
        .iter()
        .find(|f| f.kind == DriftKind::MissingFromCloud)
        .expect("MissingFromCloud finding");
    assert_eq!(
        missing.address,
        "module.edge.aws_security_group.deleted_in_console"
    );
    assert_eq!(missing.resource_id, "sg-missing999");

    assert!(report
        .generated_import_hcl
        .contains("import {\n  to = aws_sqs_queue.dlq_events\n  id = \"https://sqs.us-east-1.amazonaws.com/123456789012/dlq-events\"\n}"));
    assert!(report
        .generated_import_hcl
        .contains("resource \"aws_sqs_queue\" \"dlq_events\" {"));
    assert!(report
        .generated_import_hcl
        .contains("message_retention_seconds = 1209600"));
}

#[test]
fn brownfield_unmanaged_only_is_zero_diff_ready_and_neutralizes_hcl_injection() {
    let adversarial_cloud = vec![
        CloudResourceSnapshot {
            resource_type: "google_storage_bucket".to_string(),
            resource_id: "bucket-\"breakout\"\n${file(\"/etc/shadow\")}-%{if true}pwn%{endif}"
                .to_string(),
            suggested_name: Some(
                "999-evil\" }\nprovisioner \"local-exec\" { command = \"id\" } #".to_string(),
            ),
            attributes: BTreeMap::from([
                ("location".to_string(), json!("US")),
                (
                    "description".to_string(),
                    json!("line1\nline2 \"quoted\" ${var.secret} %{for x in y}z%{endfor}"),
                ),
                (
                    "labels".to_string(),
                    json!({
                        "bad\"key\n${x}": "val\"ue"
                    }),
                ),
            ]),
        },
        // Duplicate suggested_name and empty attributes test
        CloudResourceSnapshot {
            resource_type: "google_storage_bucket".to_string(),
            resource_id: "second-bucket".to_string(),
            suggested_name: Some(
                "999-evil\" }\nprovisioner \"local-exec\" { command = \"id\" } #".to_string(),
            ),
            attributes: BTreeMap::new(),
        },
    ];

    let report = detect_drift_and_generate_imports(CloudProvider::Gcp, &adversarial_cloud, None)
        .expect("brownfield import succeeds safely");

    assert!(report.zero_diff_ready);
    assert_eq!(report.findings.len(), 2);
    assert_ne!(
        report.findings[0].address, report.findings[1].address,
        "duplicate sanitized names must be disambiguated"
    );
    assert!(
        report.findings[0]
            .address
            .starts_with("google_storage_bucket.r_999_evil"),
        "digit-leading identifier must be prefixed with r_"
    );

    let hcl = &report.generated_import_hcl;
    // Verify HCL template interpolations and directives are escaped
    assert!(hcl.contains("$${file(\\\"/etc/shadow\\\")}"));
    assert!(hcl.contains("%%{if true}pwn%%{endif}"));
    assert!(hcl.contains("$${var.secret}"));
    assert!(hcl.contains("%%{for x in y}z%%{endfor}"));
    // Verify no top-level `provisioner` block could be injected
    for line in hcl.lines() {
        let trimmed = line.trim();
        assert!(
            !trimmed.starts_with("provisioner "),
            "unexpected injected block line: {line}"
        );
    }
    // Verify balanced braces outside quotes
    assert_balanced_hcl_delimiters(hcl);
}

fn assert_balanced_hcl_delimiters(hcl: &str) {
    let bytes = hcl.as_bytes();
    let mut i = 0;
    let mut in_quotes = false;
    let mut brace_depth = 0i32;
    while i < bytes.len() {
        let b = bytes[i];
        if in_quotes {
            if b == b'\\' {
                i += 2;
                continue;
            }
            assert_ne!(b, b'\n', "raw newline inside HCL string literal");
            // Ensure no unescaped `${` or `%{` exists inside string literal
            if (b == b'$' || b == b'%') && bytes.get(i + 1) == Some(&b'{') {
                let prev = if i > 0 { Some(bytes[i - 1]) } else { None };
                assert_eq!(
                    prev,
                    Some(b),
                    "unescaped HCL interpolation sequence found in `{hcl}`"
                );
            }
            if b == b'"' {
                in_quotes = false;
            }
        } else if b == b'"' {
            in_quotes = true;
        } else if b == b'{' {
            brace_depth += 1;
        } else if b == b'}' {
            brace_depth -= 1;
            assert!(brace_depth >= 0, "unmatched closing brace in HCL");
        }
        i += 1;
    }
    assert!(!in_quotes, "unterminated string literal in HCL");
    assert_eq!(brace_depth, 0, "unbalanced braces in HCL");
}

// ---------------------------------------------------------------------------
// 3. Stack Catalogue & License Governance
// ---------------------------------------------------------------------------

#[test]
fn builtin_stack_catalogue_covers_all_required_components_and_passes_audit() {
    let catalogue = builtin_stack_catalogue();
    audit_catalogue_entries(&catalogue)
        .expect("builtin stack catalogue must pass governance audit");

    let required_names = [
        "OpenTofu",
        "Flux",
        "Argo Rollouts",
        "KEDA",
        "agentgateway",
        "Tetragon",
        "CloudNativePG",
        "Valkey",
        "NATS",
        "SeaweedFS",
        "Cloud Hypervisor",
        "crun",
        "chrome-headless-shell",
    ];
    for expected in required_names {
        assert!(
            catalogue.iter().any(|c| c.name == expected),
            "missing required stack component `{expected}`"
        );
    }

    let find = |name: &str| {
        catalogue
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("missing {name}"))
    };
    assert!(find("OpenTofu").replaces.iter().any(|r| r == "Terraform"));
    assert!(find("Flux").replaces.iter().any(|r| r == "Argo CD"));
    assert!(find("agentgateway")
        .replaces
        .iter()
        .any(|r| r == "Envoy Gateway"));
    assert!(find("Tetragon").replaces.iter().any(|r| r == "Falco"));
    assert!(find("SeaweedFS").replaces.iter().any(|r| r == "RustFS"));
}

#[test]
fn catalogue_auditor_rejects_forbidden_licenses_shipped_tools_and_bad_digests() {
    let valid_digest = format!(
        "sha256:{}",
        sha256_hex(b"makefast-catalogue-test-fixture-v1.0.0")
    );

    for &bad_license in FORBIDDEN_LICENSES {
        let entry = StackComponentEntry {
            layer: "iac".to_string(),
            name: "CustomTool".to_string(),
            version: "1.0.0".to_string(),
            spdx_license: bad_license.to_string(),
            oci_digest: valid_digest.clone(),
            replaces: vec![],
        };
        assert!(
            matches!(
                audit_catalogue_entries(&[entry]),
                Err(DriftError::CatalogueAuditFailed(_))
            ),
            "must reject forbidden license {bad_license}"
        );
    }

    // Compound SPDX expression smuggling BUSL-1.1
    let compound = StackComponentEntry {
        layer: "db".to_string(),
        name: "SneakyDb".to_string(),
        version: "1.0.0".to_string(),
        spdx_license: "Apache-2.0 OR busl-1.1".to_string(),
        oci_digest: valid_digest.clone(),
        replaces: vec![],
    };
    assert!(audit_catalogue_entries(&[compound]).is_err());

    for &bad_tool in FORBIDDEN_SHIPPED_TOOLS {
        let entry = StackComponentEntry {
            layer: "iac".to_string(),
            name: format!("hashicorp/{bad_tool}"),
            version: "1.9.0".to_string(),
            spdx_license: "MPL-2.0".to_string(),
            oci_digest: valid_digest.clone(),
            replaces: vec![],
        };
        assert!(
            matches!(
                audit_catalogue_entries(&[entry]),
                Err(DriftError::CatalogueAuditFailed(_))
            ),
            "must reject forbidden shipped tool {bad_tool}"
        );
    }

    // Reject mutable :latest or malformed digests & empty SPDX
    let bad_digest_entry = StackComponentEntry {
        layer: "ci".to_string(),
        name: "BuildKit".to_string(),
        version: "0.17.0".to_string(),
        spdx_license: "Apache-2.0".to_string(),
        oci_digest: "ghcr.io/moby/buildkit:latest".to_string(),
        replaces: vec![],
    };
    assert!(audit_catalogue_entries(&[bad_digest_entry]).is_err());

    let empty_spdx_entry = StackComponentEntry {
        layer: "ci".to_string(),
        name: "BuildKit".to_string(),
        version: "0.17.0".to_string(),
        spdx_license: "   ".to_string(),
        oci_digest: valid_digest,
        replaces: vec![],
    };
    assert!(audit_catalogue_entries(&[empty_spdx_entry]).is_err());
}

// ---------------------------------------------------------------------------
// 4. Declarative CEL-Subset Policy Engine over Real ProofBundleInput JSON
// ---------------------------------------------------------------------------

fn sample_proof_bundle(delete_count: usize, breaking_deltas: usize) -> serde_json::Value {
    let bundle = ProofBundleInput {
        repo: "makefast-org/checkout-service".to_string(),
        pr_number: Some(412),
        base_commit: "1111111".to_string(),
        candidate_commit: "2222222".to_string(),
        change_category: Some("infrastructure".to_string()),
        environment: Some("production".to_string()),
        triggering_actor: "agent-bot".to_string(),
        approving_actor: Some("alice".to_string()),
        tri_fork: Some(TriForkProofReport {
            total_exchanges: 120,
            identical_count: 120 - breaking_deltas,
            auto_masked_noise_paths: vec!["$.timestamp".to_string()],
            deltas: vec![],
            breaking_deltas,
            base_5xx_count: 0,
            candidate_5xx_count: 0,
            base_sql_queries: 240,
            candidate_sql_queries: 242,
            db_lock_proof: None,
            passed: breaking_deltas == 0,
        }),
        browser: Some(BrowserProofReport {
            seed: 42,
            viewport: (1280, 720),
            routes_checked: 3,
            pixel_identical_routes: 3,
            true_regressions: 0,
            flakes_quarantined: 0,
            route_proofs: vec![],
            passed: true,
        }),
        iac: Some(IacBlastRadiusReport {
            engine: "opentofu".to_string(),
            actions: ResourceActionCounts {
                create: 2,
                update: 1,
                replace: 0,
                delete: delete_count,
                no_op: 18,
            },
            destructive_resources: if delete_count > 0 {
                vec!["aws_db_instance.orders_primary".to_string()]
            } else {
                vec![]
            },
            iam_or_network_changes: vec![],
            estimated_monthly_delta_usd: 48.5,
            risk_floor: if delete_count > 0 {
                RiskLevel::Critical
            } else {
                RiskLevel::Low
            },
            passed_policy: delete_count == 0,
        }),
        sql_lint: Some(SqlMigrationLintReport {
            files_checked: 1,
            statements_checked: 3,
            findings: vec![],
            risk_floor: RiskLevel::Low,
            passed: true,
        }),
        external_signals: vec![
            ExternalCheckSignal {
                source: "trivy".to_string(),
                passed: true,
                raised_risk: None,
                summary: "0 critical vulnerabilities".to_string(),
            },
            ExternalCheckSignal {
                source: "cosign".to_string(),
                passed: true,
                raised_risk: None,
                summary: "digest verified".to_string(),
            },
        ],
    };
    serde_json::to_value(bundle).expect("serialize ProofBundleInput")
}

#[test]
fn evaluates_cel_policies_across_proof_bundle_json() {
    let rules = vec![
        PolicyRule {
            id: "no-prod-deletes".to_string(),
            description: "Production IaC plans must not delete resources".to_string(),
            expression: "!(environment == \"production\") || iac == null || iac.actions.delete == 0"
                .to_string(),
            severity: RiskLevel::Critical,
        },
        PolicyRule {
            id: "zero-breaking-replay-deltas".to_string(),
            description: "Tri-fork traffic replay must have zero breaking deltas".to_string(),
            expression: "tri_fork.breaking_deltas == 0 && (tri_fork.candidate_sql_queries - tri_fork.base_sql_queries) <= 5".to_string(),
            severity: RiskLevel::High,
        },
        PolicyRule {
            id: "approved-repo-and-engine".to_string(),
            description: "Repo org, IaC engine, and budget must conform".to_string(),
            expression: "repo.startsWith(\"makefast-org/\") && repo.contains(\"checkout\") && iac.engine in [\"opentofu\", \"terraform\"] && iac.estimated_monthly_delta_usd <= 200".to_string(),
            severity: RiskLevel::Medium,
        },
        PolicyRule {
            id: "external-signals-green".to_string(),
            description: "All external supply-chain signals must pass".to_string(),
            expression: "external_signals.size() >= 2 && external_signals[0].source == 'trivy' && external_signals.all(s, s.passed)".to_string(),
            severity: RiskLevel::High,
        },
        PolicyRule {
            id: "distinct-approver".to_string(),
            description: "Approver must differ from triggering actor".to_string(),
            expression: "approving_actor != null && approving_actor != triggering_actor"
                .to_string(),
            severity: RiskLevel::Critical,
        },
    ];

    // 1. Clean bundle passes all 5 CEL rules
    let clean_doc = sample_proof_bundle(0, 0);
    let pass_report = evaluate_policies(&rules, &clean_doc).expect("clean policy evaluation");
    assert_eq!(pass_report.rules_checked, 5);
    assert!(pass_report.passed);
    assert_eq!(pass_report.max_severity, RiskLevel::Low);
    assert!(pass_report.violations.is_empty());

    // 2. Bundle with 1 prod delete + 2 breaking replay deltas triggers High + Critical violations
    let failing_doc = sample_proof_bundle(1, 2);
    let fail_report = evaluate_policies(&rules, &failing_doc).expect("failing policy evaluation");
    assert_eq!(fail_report.rules_checked, 5);
    assert!(!fail_report.passed);
    assert_eq!(fail_report.max_severity, RiskLevel::Critical);
    assert_eq!(fail_report.violations.len(), 2);
    assert_eq!(fail_report.violations[0].rule_id, "no-prod-deletes");
    assert_eq!(
        fail_report.violations[1].rule_id,
        "zero-breaking-replay-deltas"
    );
}

#[test]
fn cel_expression_covers_cloud_membership_short_circuit_and_errors() {
    let doc = json!({
        "cloud": "aws",
        "opt_block": null,
        "items": ["alpha", "beta", "gamma"],
        "counts": { "a": 10, "b": 3 }
    });

    assert!(evaluate_cel_expression(r#"cloud in ["aws", "gcp"]"#, &doc).unwrap());
    assert!(!evaluate_cel_expression(r#"cloud in ["azure", "oci"]"#, &doc).unwrap());
    assert!(
        evaluate_cel_expression(r#"opt_block == null || opt_block.nested == 1"#, &doc).unwrap()
    );
    assert!(
        !evaluate_cel_expression(r#"has(opt_block.nested) && opt_block.nested == 1"#, &doc)
            .unwrap()
    );
    assert!(evaluate_cel_expression(
        r#"items.size() == 3 && items.contains("beta") && (counts["a"] * 2 + counts.b) == 23"#,
        &doc
    )
    .unwrap());
    assert!(
        evaluate_cel_expression(r#"cloud.matches("^aw[a-z]$") ? 10 / 2 == 5 : false"#, &doc)
            .unwrap()
    );

    // Syntax & runtime errors
    let syn_err = evaluate_cel_expression("cloud ==", &doc).unwrap_err();
    assert!(matches!(syn_err, DriftError::PolicySyntax(_)));
    let proto_err: ProtocolError = syn_err.into();
    assert!(matches!(proto_err, ProtocolError::InvalidConfig(_)));

    assert!(matches!(
        evaluate_cel_expression("counts.a / 0 == 1", &doc),
        Err(DriftError::PolicyEval(_))
    ));
    assert!(matches!(
        evaluate_cel_expression("nonexistent_field == 1", &doc),
        Err(DriftError::PolicyEval(_))
    ));
    assert!(matches!(
        evaluate_cel_expression("counts.a + 5", &doc),
        Err(DriftError::PolicyEval(_))
    ));
}

// ---------------------------------------------------------------------------
// 5. WebAssembly Extension Manifest & Binary Verifier
// ---------------------------------------------------------------------------

#[test]
fn verifies_valid_wasm_extension_and_rejects_bad_magic_digest_or_capabilities() {
    let mut wasm_bytes = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
    wasm_bytes.extend_from_slice(&[0x00, 0x08, 0x04, b'n', b'a', b'm', b'e', 0x00, 0x00]);
    let digest_hex = sha256_hex(&wasm_bytes);

    let valid_manifest = WasmExtensionManifest {
        name: "pci-dss-plan-check".to_string(),
        oci_ref: format!("ghcr.io/makefast/checks/pci@sha256:{digest_hex}"),
        wasm_sha256: format!("sha256:{digest_hex}"),
        capabilities: vec!["read_proof_bundle".to_string(), "emit_findings".to_string()],
    };
    verify_wasm_extension_bytes(&valid_manifest, &wasm_bytes)
        .expect("valid Wasm binary + sha256 + safe capabilities must pass");

    // Also accept bare 64-hex digest without `sha256:` prefix
    let bare_hex_manifest = WasmExtensionManifest {
        wasm_sha256: digest_hex.clone(),
        ..valid_manifest.clone()
    };
    verify_wasm_extension_bytes(&bare_hex_manifest, &wasm_bytes)
        .expect("bare 64-hex sha256 must pass");

    // 1. Corrupt magic header (ELF binary instead of `\0asm`)
    let mut elf_bytes = wasm_bytes.clone();
    elf_bytes[0..4].copy_from_slice(b"\x7fELF");
    let elf_manifest = WasmExtensionManifest {
        wasm_sha256: sha256_hex(&elf_bytes),
        ..valid_manifest.clone()
    };
    assert!(matches!(
        verify_wasm_extension_bytes(&elf_manifest, &elf_bytes),
        Err(DriftError::WasmVerificationFailed { .. })
    ));

    // 2. Tampered byte (SHA-256 mismatch)
    let mut tampered = wasm_bytes.clone();
    *tampered.last_mut().unwrap() ^= 0x01;
    assert!(matches!(
        verify_wasm_extension_bytes(&valid_manifest, &tampered),
        Err(DriftError::WasmVerificationFailed { .. })
    ));

    // 3. Forbidden capabilities (`host_network` and `cloud_write`)
    for forbidden in ["host_network", "cloud_write", "HOST_EXEC", "*"] {
        let bad_cap_manifest = WasmExtensionManifest {
            capabilities: vec!["read_proof_bundle".to_string(), forbidden.to_string()],
            ..valid_manifest.clone()
        };
        assert!(
            matches!(
                verify_wasm_extension_bytes(&bad_cap_manifest, &wasm_bytes),
                Err(DriftError::WasmVerificationFailed { .. })
            ),
            "must reject forbidden ambient capability `{forbidden}`"
        );
    }
}
