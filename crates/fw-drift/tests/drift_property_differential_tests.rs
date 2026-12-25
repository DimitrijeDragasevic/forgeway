//! Property-based and differential tests for `fw-drift`:
//! - CEL policy evaluator invariants (boolean negation, De Morgan, `==`/`!=`, numeric comparisons, fuzz no-panic)
//! - Brownfield drift detection idempotency & HCL resource identifier sanitization safety
//! - Differential test: declarative CEL policy rule evaluation vs. Wasmtime `.wasm` extension module evaluation

use std::collections::BTreeMap;

use fw_drift::{
    assemble_minimal_wasm_byte_scan_module, detect_drift_and_generate_imports, escape_hcl_string,
    evaluate_cel_expression, evaluate_policies, execute_wasm_check, sanitize_hcl_identifier,
    CloudResourceSnapshot, PolicyRule, WasmExtensionManifest, DEFAULT_WASM_MAX_FUEL,
};
use fw_protocol::{sha256_hex, CloudProvider, RiskLevel};
use proptest::prelude::*;
use serde_json::{json, Value};

fn arb_cloud_provider() -> impl Strategy<Value = CloudProvider> {
    prop_oneof![
        Just(CloudProvider::Aws),
        Just(CloudProvider::Gcp),
        Just(CloudProvider::Azure),
    ]
}

fn manifest_for_wasm(name: &str, wasm_bytes: &[u8]) -> WasmExtensionManifest {
    let digest = sha256_hex(wasm_bytes);
    WasmExtensionManifest {
        name: name.to_string(),
        oci_ref: format!("ghcr.io/forgeway/checks/{name}@sha256:{digest}"),
        wasm_sha256: format!("sha256:{digest}"),
        capabilities: vec!["read_proof_bundle".to_string()],
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn cel_boolean_negation_demorgan_equality_and_numeric_comparison_laws(
        a in -10_000i64..=10_000i64,
        b in -10_000i64..=10_000i64,
        p in any::<bool>(),
        q in any::<bool>(),
    ) {
        let doc = json!({
            "a": a,
            "b": b,
            "p": p,
            "q": q,
        });

        // Double negation & negation complementarity
        prop_assert_eq!(evaluate_cel_expression("p", &doc).unwrap(), p);
        prop_assert_eq!(evaluate_cel_expression("!p", &doc).unwrap(), !p);
        prop_assert_eq!(evaluate_cel_expression("!!p", &doc).unwrap(), p);

        // De Morgan's laws
        let lhs_and = evaluate_cel_expression("!(p && q)", &doc).unwrap();
        let rhs_and = evaluate_cel_expression("!p || !q", &doc).unwrap();
        prop_assert_eq!(lhs_and, rhs_and);

        let lhs_or = evaluate_cel_expression("!(p || q)", &doc).unwrap();
        let rhs_or = evaluate_cel_expression("!p && !q", &doc).unwrap();
        prop_assert_eq!(lhs_or, rhs_or);

        // Equality / inequality complementarity
        let eq = evaluate_cel_expression("a == b", &doc).unwrap();
        let neq = evaluate_cel_expression("a != b", &doc).unwrap();
        prop_assert_eq!(eq, a == b);
        prop_assert_eq!(neq, !eq);

        // Strict and non-strict numeric total order laws
        let lt = evaluate_cel_expression("a < b", &doc).unwrap();
        let le = evaluate_cel_expression("a <= b", &doc).unwrap();
        let gt = evaluate_cel_expression("a > b", &doc).unwrap();
        let ge = evaluate_cel_expression("a >= b", &doc).unwrap();

        prop_assert_eq!(lt, a < b);
        prop_assert_eq!(le, a <= b);
        prop_assert_eq!(gt, a > b);
        prop_assert_eq!(ge, a >= b);
        prop_assert_eq!(lt, evaluate_cel_expression("b > a", &doc).unwrap());
        prop_assert_eq!(le, !gt);
        prop_assert_eq!(ge, !lt);
    }

    #[test]
    fn cel_evaluator_never_panics_on_arbitrary_fuzz_expressions(
        expr in "[\\x00-\\x7f]{0,80}",
    ) {
        let doc = json!({
            "iac": { "actions": { "delete": 0, "create": 2 } },
            "tags": ["prod", "pci"],
            "cloud": "aws"
        });
        // Must cleanly return Ok(bool) or Err(DriftError), never panic.
        let _ = evaluate_cel_expression(&expr, &doc);
    }

    #[test]
    fn hcl_identifier_sanitization_and_string_escaping_safety(
        raw_id in ".{0,120}",
    ) {
        let ident = sanitize_hcl_identifier(&raw_id);
        prop_assert!(!ident.is_empty());
        let bytes = ident.as_bytes();
        prop_assert!(
            bytes[0].is_ascii_lowercase() || bytes[0] == b'_',
            "sanitized ident `{}` must start with [a-z_]",
            ident
        );
        prop_assert!(
            bytes
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_'),
            "sanitized ident `{}` contains forbidden characters",
            ident
        );

        let escaped = escape_hcl_string(&raw_id);
        prop_assert!(!escaped.contains('\n'));
        prop_assert!(!escaped.contains('\r'));
        // Verify no unescaped `${` or `%{` interpolation sequences survive:
        let chars: Vec<char> = escaped.chars().collect();
        for i in 0..chars.len().saturating_sub(1) {
            if (chars[i] == '$' || chars[i] == '%') && chars[i + 1] == '{' {
                prop_assert!(
                    i > 0 && chars[i - 1] == chars[i],
                    "unescaped interpolation in `{}`",
                    escaped
                );
            }
        }
    }

    #[test]
    fn brownfield_drift_detection_is_idempotent_across_arbitrary_resource_ids(
        provider in arb_cloud_provider(),
        raw_ids in prop::collection::vec("[A-Za-z0-9/:_. -]{1,40}", 1..=8),
    ) {
        let snapshots: Vec<CloudResourceSnapshot> = raw_ids
            .iter()
            .enumerate()
            .filter(|(_, id)| !id.trim().is_empty())
            .map(|(idx, id)| {
                let mut attrs = BTreeMap::new();
                attrs.insert("env".to_string(), Value::String("prod".to_string()));
                attrs.insert("index".to_string(), Value::from(idx as u64));
                CloudResourceSnapshot {
                    resource_type: match provider {
                        CloudProvider::Aws => "aws_s3_bucket".to_string(),
                        CloudProvider::Gcp => "google_storage_bucket".to_string(),
                        CloudProvider::Azure => "azurerm_storage_account".to_string(),
                    },
                    resource_id: format!("res-{idx}-{id}"),
                    suggested_name: Some(id.clone()),
                    attributes: attrs,
                }
            })
            .collect();

        prop_assume!(!snapshots.is_empty());

        let report_1 = detect_drift_and_generate_imports(provider, &snapshots, None)
            .expect("drift detection pass 1");
        let report_2 = detect_drift_and_generate_imports(provider, &snapshots, None)
            .expect("drift detection pass 2");

        prop_assert_eq!(
            serde_json::to_value(&report_1).expect("serialize report_1"),
            serde_json::to_value(&report_2).expect("serialize report_2")
        );
        prop_assert_eq!(report_1.scanned_resources, snapshots.len());
        prop_assert_eq!(report_1.findings.len(), snapshots.len());
        prop_assert!(report_1.zero_diff_ready);

        // Every generated local resource address must have a safe HCL identifier suffix.
        for finding in &report_1.findings {
            let local_name = finding
                .address
                .split_once('.')
                .map(|(_, name)| name)
                .expect("resource_type.local_name");
            prop_assert!(!local_name.is_empty());
            prop_assert!(
                local_name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
                "unsafe generated HCL address `{}`",
                finding.address
            );
        }
    }
}

// ===========================================================================
// Differential Test: Declarative CEL Policy vs. Wasmtime `.wasm` Extension
// ===========================================================================

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn cel_policy_and_wasmtime_module_agree_on_proof_bundle_verdicts(
        repo_slug in "[a-z][a-z0-9-]{2,14}",
        create_cnt in 0u32..=20u32,
        update_cnt in 0u32..=20u32,
        delete_cnt in 0u32..=15u32,
        is_public in any::<bool>(),
    ) {
        // Canonical compact JSON sorts object keys lexicographically:
        // `"actions":{"create":C,"delete":D,"update":U}` -> `"delete":1,` occurs iff `delete == 1`.
        // `"public":true` occurs iff `is_public == true`.
        let proof_bundle = json!({
            "repo": format!("acme/{repo_slug}"),
            "public": is_public,
            "iac": {
                "actions": {
                    "create": create_cnt,
                    "delete": delete_cnt,
                    "update": update_cnt,
                }
            }
        });
        let bundle_bytes = serde_json::to_vec(&proof_bundle).expect("serialize proof bundle");

        // Pair 1: Forbid `iac.actions.delete == 1`
        let cel_rule_delete = [PolicyRule {
            id: "forbid-delete-one".to_string(),
            description: "Disallow plans with delete count equal to 1".to_string(),
            expression: "iac.actions.delete != 1".to_string(),
            severity: RiskLevel::High,
        }];
        let cel_delete_report =
            evaluate_policies(&cel_rule_delete, &proof_bundle).expect("CEL delete eval");

        let wasm_delete_bytes = assemble_minimal_wasm_byte_scan_module(br#""delete":1,"#);
        let wasm_delete_manifest = manifest_for_wasm("cel-parity-delete", &wasm_delete_bytes);
        let wasm_delete_outcome = execute_wasm_check(
            &wasm_delete_manifest,
            &wasm_delete_bytes,
            &bundle_bytes,
            DEFAULT_WASM_MAX_FUEL,
        )
        .expect("Wasmtime delete check");

        prop_assert_eq!(
            cel_delete_report.passed,
            wasm_delete_outcome.passed,
            "CEL vs Wasmtime verdict mismatch for delete_cnt={}",
            delete_cnt
        );
        prop_assert!(wasm_delete_outcome.fuel_consumed > 0);

        // Pair 2: Forbid `public == true`
        let cel_rule_public = [PolicyRule {
            id: "forbid-public".to_string(),
            description: "Disallow public exposure".to_string(),
            expression: "!public".to_string(),
            severity: RiskLevel::Critical,
        }];
        let cel_public_report =
            evaluate_policies(&cel_rule_public, &proof_bundle).expect("CEL public eval");

        let wasm_public_bytes = assemble_minimal_wasm_byte_scan_module(br#""public":true"#);
        let wasm_public_manifest = manifest_for_wasm("cel-parity-public", &wasm_public_bytes);
        let wasm_public_outcome = execute_wasm_check(
            &wasm_public_manifest,
            &wasm_public_bytes,
            &bundle_bytes,
            DEFAULT_WASM_MAX_FUEL,
        )
        .expect("Wasmtime public check");

        prop_assert_eq!(
            cel_public_report.passed,
            wasm_public_outcome.passed,
            "CEL vs Wasmtime verdict mismatch for is_public={}",
            is_public
        );
    }
}
