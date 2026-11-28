use std::fs;

use mf_drift::{
    assemble_minimal_wasm_byte_scan_module, detect_drift_and_generate_imports, execute_wasm_check,
    load_wasm_oci_layout, normalize_azure_resource_type, package_wasm_oci_layout,
    parse_cloud_inventory_json, DriftError, WasmExtensionManifest, DEFAULT_WASM_MAX_FUEL,
    WASM_MAGIC_BYTES, WASM_VERSION_1_BYTES,
};
use mf_protocol::{sha256_hex, CloudProvider, DriftKind};
use serde_json::json;
use tempfile::tempdir;

// ---------------------------------------------------------------------------
// 1. Azure Brownfield Inventory, Drift Detection & 0-Diff OpenTofu Import HCL
// ---------------------------------------------------------------------------

#[test]
fn parses_azure_arm_inventory_and_detects_unmanaged_modified_and_missing_drift() {
    assert_eq!(
        normalize_azure_resource_type("Microsoft.Storage/storageAccounts"),
        "azurerm_storage_account"
    );
    assert_eq!(
        normalize_azure_resource_type("Microsoft.Network/virtualNetworks"),
        "azurerm_virtual_network"
    );
    assert_eq!(
        normalize_azure_resource_type("Microsoft.ContainerService/managedClusters"),
        "azurerm_kubernetes_cluster"
    );
    assert_eq!(
        normalize_azure_resource_type("Microsoft.Compute/virtualMachines"),
        "azurerm_linux_virtual_machine"
    );
    assert_eq!(
        normalize_azure_resource_type("Microsoft.Sql/servers"),
        "azurerm_mssql_server"
    );

    let arm_inventory_json = r#"{
        "value": [
            {
                "id": "/subscriptions/11111111-2222-3333-4444-555555555555/resourceGroups/prod-rg/providers/Microsoft.Network/virtualNetworks/core-vnet",
                "name": "core-vnet",
                "type": "Microsoft.Network/virtualNetworks",
                "location": "eastus2",
                "properties": {
                    "provisioningState": "Succeeded",
                    "addressSpace": { "addressPrefixes": ["10.50.0.0/16"] }
                }
            },
            {
                "id": "/subscriptions/11111111-2222-3333-4444-555555555555/resourceGroups/prod-rg/providers/Microsoft.Storage/storageAccounts/stprodledger01",
                "name": "stprodledger01",
                "type": "Microsoft.Storage/storageAccounts",
                "location": "eastus2",
                "sku": { "name": "Standard_ZRS", "tier": "Standard" },
                "tags": { "env": "prod", "hotfix": "portal-edit" }
            },
            {
                "id": "/subscriptions/11111111-2222-3333-4444-555555555555/resourceGroups/prod-rg/providers/Microsoft.ContainerService/managedClusters/aks-clickops",
                "name": "aks-clickops",
                "type": "Microsoft.ContainerService/managedClusters",
                "location": "eastus2",
                "sku": { "name": "Base", "tier": "Standard" }
            },
            {
                "id": "/subscriptions/11111111-2222-3333-4444-555555555555/resourceGroups/prod-rg/providers/Microsoft.Sql/servers/sql-unmanaged-01",
                "name": "sql-unmanaged-01",
                "type": "Microsoft.Sql/servers",
                "location": "eastus2"
            }
        ]
    }"#;

    let live_snapshots =
        parse_cloud_inventory_json(arm_inventory_json).expect("valid Azure ARM inventory");
    assert_eq!(live_snapshots.len(), 4);
    assert_eq!(live_snapshots[0].resource_type, "azurerm_virtual_network");
    assert_eq!(live_snapshots[1].resource_type, "azurerm_storage_account");
    assert_eq!(
        live_snapshots[2].resource_type,
        "azurerm_kubernetes_cluster"
    );
    assert_eq!(live_snapshots[3].resource_type, "azurerm_mssql_server");

    let tfstate = r#"{
        "version": 4,
        "terraform_version": "1.8.8",
        "resources": [
            {
                "mode": "managed",
                "type": "azurerm_virtual_network",
                "name": "core_vnet",
                "instances": [
                    {
                        "attributes": {
                            "id": "/subscriptions/11111111-2222-3333-4444-555555555555/resourceGroups/prod-rg/providers/Microsoft.Network/virtualNetworks/core-vnet",
                            "name": "core-vnet",
                            "location": "eastus2",
                            "resource_group_name": "prod-rg",
                            "address_space": { "address_prefixes": ["10.50.0.0/16"] }
                        }
                    }
                ]
            },
            {
                "mode": "managed",
                "type": "azurerm_storage_account",
                "name": "ledger_storage",
                "instances": [
                    {
                        "attributes": {
                            "id": "/subscriptions/11111111-2222-3333-4444-555555555555/resourceGroups/prod-rg/providers/Microsoft.Storage/storageAccounts/stprodledger01",
                            "name": "stprodledger01",
                            "location": "eastus2",
                            "resource_group_name": "prod-rg",
                            "sku_name": "Standard_LRS",
                            "sku_tier": "Standard",
                            "tags": { "env": "prod" }
                        }
                    }
                ]
            },
            {
                "mode": "managed",
                "type": "azurerm_linux_virtual_machine",
                "name": "deleted_vm",
                "instances": [
                    {
                        "attributes": {
                            "id": "/subscriptions/11111111-2222-3333-4444-555555555555/resourceGroups/prod-rg/providers/Microsoft.Compute/virtualMachines/vm-deleted"
                        }
                    }
                ]
            }
        ]
    }"#;

    let report =
        detect_drift_and_generate_imports(CloudProvider::Azure, &live_snapshots, Some(tfstate))
            .expect("azure drift analysis");
    assert_eq!(report.provider, CloudProvider::Azure);
    assert_eq!(report.scanned_resources, 4);
    assert!(!report.zero_diff_ready);

    // 1 clean (`core_vnet`), 1 modified (`ledger_storage`), 2 unmanaged (`aks_clickops`, `sql_unmanaged_01`), 1 missing (`deleted_vm`)
    assert_eq!(report.findings.len(), 4);

    let modified = report
        .findings
        .iter()
        .find(|f| f.kind == DriftKind::ModifiedInCloud)
        .expect("modified azure storage account");
    assert_eq!(modified.address, "azurerm_storage_account.ledger_storage");
    assert_eq!(modified.changed_attributes, vec!["sku_name", "tags"]);

    let missing = report
        .findings
        .iter()
        .find(|f| f.kind == DriftKind::MissingFromCloud)
        .expect("missing azure vm");
    assert_eq!(missing.address, "azurerm_linux_virtual_machine.deleted_vm");

    assert!(report.generated_import_hcl.contains(
        "import {\n  to = azurerm_kubernetes_cluster.aks_clickops\n  id = \"/subscriptions/11111111-2222-3333-4444-555555555555/resourceGroups/prod-rg/providers/Microsoft.ContainerService/managedClusters/aks-clickops\"\n}"
    ));
    assert!(report
        .generated_import_hcl
        .contains("resource \"azurerm_mssql_server\" \"sql_unmanaged_01\" {"));

    // Unmanaged-only brownfield import produces `zero_diff_ready == true`
    let unmanaged_only =
        detect_drift_and_generate_imports(CloudProvider::Azure, &live_snapshots[2..], None)
            .expect("azure zero-diff import");
    assert!(unmanaged_only.zero_diff_ready);
    assert_eq!(unmanaged_only.findings.len(), 2);
}

// ---------------------------------------------------------------------------
// 2. Real Pure-Rust WebAssembly Check Runtime & OCI Layout Bundle Tests
// ---------------------------------------------------------------------------

fn manifest_for_wasm(name: &str, wasm_bytes: &[u8]) -> WasmExtensionManifest {
    let digest = sha256_hex(wasm_bytes);
    WasmExtensionManifest {
        name: name.to_string(),
        oci_ref: format!("ghcr.io/makefast/checks/{name}@sha256:{digest}"),
        wasm_sha256: format!("sha256:{digest}"),
        capabilities: vec!["read_proof_bundle".to_string()],
    }
}

#[test]
fn oci_layout_packager_and_loader_roundtrip_and_execute_real_wasm_byte_scan_loop() {
    let wasm_bytes = assemble_minimal_wasm_byte_scan_module(br#""delete":1"#);
    let manifest = manifest_for_wasm("forbid-single-delete", &wasm_bytes);

    // Package into OCI Image Layout v1.0 directory and reload with full SHA-256 verification
    let dir = tempdir().expect("tempdir");
    let bundle_dir = dir.path().join("oci-wasm-check");
    let meta = package_wasm_oci_layout(&bundle_dir, &manifest, &wasm_bytes)
        .expect("package OCI Wasm bundle");
    assert!(bundle_dir.join("oci-layout").is_file());
    assert!(bundle_dir.join("index.json").is_file());
    assert!(meta.wasm_layer_digest.starts_with("sha256:"));

    let (loaded_manifest, loaded_wasm) =
        load_wasm_oci_layout(&bundle_dir).expect("load verified OCI Wasm bundle");
    assert_eq!(loaded_manifest, manifest);
    assert_eq!(loaded_wasm, wasm_bytes);

    // 1. Clean JSON payload (`"delete":0`) passes the real Wasm linear-memory loop scan!
    let clean_json = serde_json::to_vec(&json!({
        "repo": "makefast-org/ledger",
        "iac": { "actions": { "create": 3, "update": 1, "delete": 0 } }
    }))
    .unwrap();
    let pass_outcome = execute_wasm_check(
        &loaded_manifest,
        &loaded_wasm,
        &clean_json,
        DEFAULT_WASM_MAX_FUEL,
    )
    .expect("execute clean wasm check");
    assert!(pass_outcome.passed);
    assert_eq!(pass_outcome.return_code, 1);
    assert!(pass_outcome.fuel_consumed > 20);
    assert_eq!(pass_outcome.extension_name, "forbid-single-delete");

    // 2. Violating JSON payload containing `"delete":1` fails (`return_code == 0`, `passed == false`)!
    let bad_json = br#"{"repo":"makefast-org/ledger","iac":{"actions":{"create":1,"delete":1}}}"#;
    let fail_outcome = execute_wasm_check(
        &loaded_manifest,
        &loaded_wasm,
        bad_json,
        DEFAULT_WASM_MAX_FUEL,
    )
    .expect("execute violating wasm check");
    assert!(!fail_outcome.passed);
    assert_eq!(fail_outcome.return_code, 0);
    assert!(fail_outcome.fuel_consumed > 20);

    // 3. Corrupting the Wasm layer blob on disk causes `load_wasm_oci_layout` to fail digest check
    let wasm_hex = meta.wasm_layer_digest.strip_prefix("sha256:").unwrap();
    let blob_path = bundle_dir.join("blobs").join("sha256").join(wasm_hex);
    let mut tampered = fs::read(&blob_path).unwrap();
    tampered.push(0x00);
    fs::write(&blob_path, tampered).unwrap();
    assert!(matches!(
        load_wasm_oci_layout(&bundle_dir),
        Err(DriftError::OciLayout(_))
    ));
}

#[test]
fn wasm_runtime_rejects_host_imports_and_traps_infinite_loops_on_fuel_exhaustion() {
    // 1. Module with an Import section (section_id == 2) requesting `env.host_socket` MUST be rejected!
    let mut imported_wasm = Vec::new();
    imported_wasm.extend_from_slice(&WASM_MAGIC_BYTES);
    imported_wasm.extend_from_slice(&WASM_VERSION_1_BYTES);
    // Section 1: Type `() -> ()`
    imported_wasm.extend_from_slice(&[0x01, 0x04, 0x01, 0x60, 0x00, 0x00]);
    // Section 2: Import `env.net` (func type 0)
    imported_wasm.extend_from_slice(&[
        0x02, 0x0B, 0x01, 0x03, b'e', b'n', b'v', 0x03, b'n', b'e', b't', 0x00, 0x00,
    ]);
    let import_manifest = manifest_for_wasm("evil-host-import", &imported_wasm);
    let import_err = execute_wasm_check(&import_manifest, &imported_wasm, b"{}", 50_000)
        .expect_err("module with Import section must be rejected");
    assert!(matches!(
        import_err,
        DriftError::WasmVerificationFailed { .. }
    ));
    assert!(import_err.to_string().contains("Import section"));

    // 2. Module with an infinite loop (`loop { br 0 }`) in `check(ptr, len) -> i32` MUST trap on fuel exhaustion!
    let mut inf_wasm = Vec::new();
    inf_wasm.extend_from_slice(&WASM_MAGIC_BYTES);
    inf_wasm.extend_from_slice(&WASM_VERSION_1_BYTES);
    // Type 0: `(i32, i32) -> (i32)`
    inf_wasm.extend_from_slice(&[0x01, 0x07, 0x01, 0x60, 0x02, 0x7F, 0x7F, 0x01, 0x7F]);
    // Function 0 -> type 0
    inf_wasm.extend_from_slice(&[0x03, 0x02, 0x01, 0x00]);
    // Memory: 1 page min, 2 pages max
    inf_wasm.extend_from_slice(&[0x05, 0x04, 0x01, 0x01, 0x01, 0x02]);
    // Export `"check"` -> func 0
    inf_wasm.extend_from_slice(&[
        0x07, 0x09, 0x01, 0x05, b'c', b'h', b'e', b'c', b'k', 0x00, 0x00,
    ]);
    // Code: 0 locals; `loop (empty) { br 0 } i32.const 1 end`
    inf_wasm.extend_from_slice(&[
        0x0A, 0x0B, // section 10, len 11
        0x01, // 1 function body
        0x09, // body size 9
        0x00, // 0 local decls
        0x03, 0x40, // loop (empty)
        0x0C, 0x00, // br 0
        0x0B, // end loop
        0x41, 0x01, // i32.const 1
        0x0B, // end func
    ]);

    let inf_manifest = manifest_for_wasm("infinite-loop-check", &inf_wasm);
    let trap_err = execute_wasm_check(&inf_manifest, &inf_wasm, b"{}", 5_000)
        .expect_err("infinite loop must trap when fuel is exhausted");
    assert_eq!(trap_err, DriftError::WasmTrap("fuel exhausted".to_string()));
}

#[test]
fn wasm_runtime_supports_exported_alloc_globals_calls_memory_grow_and_stack_cap() {
    // Module with:
    // - Global 0 (mutable i32 = 2048): bump allocator pointer
    // - Func 0 `alloc(len: i32) -> i32`: grows memory by 1 page, returns old global 0, bumps global 0
    // - Func 1 `first_byte_is_open_brace(ptr: i32, len: i32) -> i32`: checks len > 0 && mem[ptr] == b'{'
    // - Func 2 `check(ptr: i32, len: i32) -> i32`: calls Func 1
    let mut wasm = Vec::new();
    wasm.extend_from_slice(&WASM_MAGIC_BYTES);
    wasm.extend_from_slice(&WASM_VERSION_1_BYTES);

    // Section 1: Types: type 0 = `(i32) -> (i32)`, type 1 = `(i32, i32) -> (i32)`
    wasm.extend_from_slice(&[
        0x01, 0x0C, 0x02, // 2 types
        0x60, 0x01, 0x7F, 0x01, 0x7F, // (i32) -> (i32)
        0x60, 0x02, 0x7F, 0x7F, 0x01, 0x7F, // (i32, i32) -> (i32)
    ]);
    // Section 3: Functions: func 0 -> type 0, func 1 -> type 1, func 2 -> type 1
    wasm.extend_from_slice(&[0x03, 0x04, 0x03, 0x00, 0x01, 0x01]);
    // Section 5: Memory: initial 1 page, max 4 pages
    wasm.extend_from_slice(&[0x05, 0x04, 0x01, 0x01, 0x01, 0x04]);
    // Section 6: Global 0: mutable i32 = 2048 (`0x80, 0x10` in sLEB128)
    wasm.extend_from_slice(&[0x06, 0x07, 0x01, 0x7F, 0x01, 0x41, 0x80, 0x10, 0x0B]);
    // Section 7: Exports `"alloc"` -> func 0, `"check"` -> func 2
    wasm.extend_from_slice(&[
        0x07, 0x11, 0x02, // 2 exports
        0x05, b'a', b'l', b'l', b'o', b'c', 0x00, 0x00, // alloc -> 0
        0x05, b'c', b'h', b'e', b'c', b'k', 0x00, 0x02, // check -> 2
    ]);

    // Func 0 body (`alloc`): 1 local (ptr); `i32.const 1; memory.grow; drop; global.get 0; local.tee 1; local.get 0; i32.add; global.set 0; local.get 1; end`
    let f0: &[u8] = &[
        0x01, 0x01, 0x7F, // 1 i32 local (idx 1)
        0x41, 0x01, 0x40, 0x00, 0x1A, // memory.grow(1); drop
        0x23, 0x00, // global.get 0
        0x22, 0x01, // local.tee 1
        0x20, 0x00, // local.get 0 (len)
        0x6A, // i32.add
        0x24, 0x00, // global.set 0
        0x20, 0x01, // local.get 1
        0x0B,
    ];
    // Func 1 body: if len > 0 { mem[ptr] == 123 ('{') } else { 0 }
    let f1: &[u8] = &[
        0x00, // 0 extra locals
        0x20, 0x01, 0x41, 0x00, 0x4B, // len >_u 0
        0x04, 0x7F, // if (result i32)
        0x20, 0x00, 0x2D, 0x00, 0x00, // i32.load8_u [ptr]
        0x41,
        0x7B, // i32.const 123 ('{' = 0x7B -> wait: 0x7B in signed LEB128 is -5! Use 2-byte sLEB128 `0xFB, 0x00` for +123!)
        0x00, // placeholder replaced below
    ];
    let _ = f1;
    let f1_fixed: &[u8] = &[
        0x00, // 0 locals
        0x20, 0x01, 0x41, 0x00, 0x4B, // local.get 1; i32.const 0; i32.gt_u
        0x04, 0x7F, // if (result i32)
        0x20, 0x00, 0x2D, 0x00, 0x00, // local.get 0; i32.load8_u 0 0
        0x41, 0xFB, 0x00, // i32.const 123 ('{')
        0x46, // i32.eq
        0x05, // else
        0x41, 0x00, // i32.const 0
        0x0B, // end if
        0x0B, // end func
    ];
    // Func 2 body (`check`): `local.get 0; local.get 1; call 1; end`
    let f2: &[u8] = &[0x00, 0x20, 0x00, 0x20, 0x01, 0x10, 0x01, 0x0B];

    let mut code_sec = Vec::new();
    code_sec.push(0x03); // 3 functions
    for body in [f0, f1_fixed, f2] {
        code_sec.push(body.len() as u8);
        code_sec.extend_from_slice(body);
    }
    wasm.push(0x0A);
    wasm.push(code_sec.len() as u8);
    wasm.extend_from_slice(&code_sec);

    let manifest = manifest_for_wasm("json-object-root-check", &wasm);
    let ok = execute_wasm_check(&manifest, &wasm, br#"{"ok":true}"#, 50_000).unwrap();
    assert!(ok.passed);
    assert_eq!(ok.return_code, 1);

    let rejected = execute_wasm_check(&manifest, &wasm, b"[1,2,3]", 50_000).unwrap();
    assert!(!rejected.passed);
    assert_eq!(rejected.return_code, 0);

    // Unbounded recursion traps at call-stack depth cap (`64`) before fuel exhaustion
    let mut rec_wasm = Vec::new();
    rec_wasm.extend_from_slice(&WASM_MAGIC_BYTES);
    rec_wasm.extend_from_slice(&WASM_VERSION_1_BYTES);
    rec_wasm.extend_from_slice(&[0x01, 0x07, 0x01, 0x60, 0x02, 0x7F, 0x7F, 0x01, 0x7F]);
    rec_wasm.extend_from_slice(&[0x03, 0x02, 0x01, 0x00]);
    rec_wasm.extend_from_slice(&[0x05, 0x03, 0x01, 0x00, 0x01]);
    rec_wasm.extend_from_slice(&[
        0x07, 0x09, 0x01, 0x05, b'c', b'h', b'e', b'c', b'k', 0x00, 0x00,
    ]);
    // `local.get 0; local.get 1; call 0; end`
    rec_wasm.extend_from_slice(&[
        0x0A, 0x0A, 0x01, 0x08, 0x00, 0x20, 0x00, 0x20, 0x01, 0x10, 0x00, 0x0B,
    ]);
    let rec_manifest = manifest_for_wasm("recursive-stack-bomb", &rec_wasm);
    let rec_err = execute_wasm_check(&rec_manifest, &rec_wasm, b"{}", 250_000)
        .expect_err("deep recursion must trap on call stack depth cap");
    assert!(
        matches!(rec_err, DriftError::WasmTrap(ref msg) if msg.contains("call stack exhausted"))
    );
}
