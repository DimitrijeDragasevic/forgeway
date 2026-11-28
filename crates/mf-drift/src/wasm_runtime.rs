#![forbid(unsafe_code)]
//! Pure-Rust, fuel-metered, memory-capped WebAssembly 1.0 check runtime and
//! OCI Image Layout v1.0 extension packager/loader (`product-plan.md §3.7`).
//!
//! Guarantees 100% hermetic execution:
//! - `#![forbid(unsafe_code)]` across the entire parser and stack-machine VM,
//! - Rejects any module containing an Import Section (`section_id == 2`) or Start Section (`section_id == 8`),
//! - Enforces `verify_wasm_extension_bytes(manifest, wasm_bytes)` SHA-256 + capability policy before instantiation,
//! - Caps linear memory at [`MAX_WASM_MEMORY_PAGES`] (`16` pages = `1 MiB`),
//! - Caps call-stack depth at [`MAX_WASM_CALL_DEPTH`] (`64`),
//! - Meters every executed instruction against `max_fuel`, trapping with `DriftError::WasmTrap("fuel exhausted")`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use mf_protocol::sha256_hex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::policy::{verify_wasm_extension_bytes, WasmExtensionManifest, WASM_MAGIC_BYTES};
use crate::DriftError;

/// WebAssembly 1.0 binary format version bytes (`[0x01, 0x00, 0x00, 0x00]`).
pub const WASM_VERSION_1_BYTES: [u8; 4] = [0x01, 0x00, 0x00, 0x00];

/// WebAssembly page size in bytes (`64 KiB`).
pub const WASM_PAGE_BYTES: usize = 65_536;

/// Maximum permitted linear memory pages per check instance (`16` pages = `1 MiB`).
pub const MAX_WASM_MEMORY_PAGES: u32 = 16;

/// Maximum permitted Wasm call-stack depth.
pub const MAX_WASM_CALL_DEPTH: usize = 64;

/// Maximum local variables permitted per Wasm function body.
const MAX_LOCALS_PER_FUNC: usize = 1024;

/// Default byte offset in linear memory where `json_input` is placed when `alloc` is not exported.
pub const DEFAULT_WASM_INPUT_OFFSET: usize = 1024;

/// Recommended default fuel budget for policy check invocations (`250_000` instructions).
pub const DEFAULT_WASM_MAX_FUEL: u64 = 250_000;

const OCI_IMAGE_LAYOUT_VERSION: &str = "1.0.0";
const OCI_INDEX_MEDIA_TYPE: &str = "application/vnd.oci.image.index.v1+json";
const OCI_MANIFEST_MEDIA_TYPE: &str = "application/vnd.oci.image.manifest.v1+json";
const OCI_WASM_CONFIG_MEDIA_TYPE: &str = "application/vnd.makefast.wasm.config.v1+json";
const OCI_WASM_LAYER_MEDIA_TYPE: &str = "application/vnd.wasm.content.layer.v1+wasm";
const OCI_WASM_ARTIFACT_TYPE: &str = "application/vnd.makefast.wasm.check.v1";

/// Deterministic execution result returned by [`execute_wasm_check`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmCheckOutcome {
    pub extension_name: String,
    pub passed: bool,
    pub return_code: i32,
    pub fuel_consumed: u64,
}

/// Digest metadata produced by [`package_wasm_oci_layout`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OciWasmBundleMetadata {
    pub root_dir: PathBuf,
    pub manifest_digest: String,
    pub config_digest: String,
    pub wasm_layer_digest: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ValType {
    I32,
    I64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WasmVal {
    I32(i32),
    I64(i64),
}

impl WasmVal {
    fn default_for(ty: ValType) -> Self {
        match ty {
            ValType::I32 => Self::I32(0),
            ValType::I64 => Self::I64(0),
        }
    }

    fn as_i32(self) -> Result<i32, DriftError> {
        match self {
            Self::I32(v) => Ok(v),
            Self::I64(_) => Err(DriftError::WasmTrap(
                "type mismatch: expected i32 on operand stack, found i64".to_string(),
            )),
        }
    }
}

#[derive(Debug, Clone)]
struct FuncType {
    params: Vec<ValType>,
    results: Vec<ValType>,
}

#[derive(Debug, Clone)]
struct GlobalDef {
    val_type: ValType,
    mutable: bool,
    init: WasmVal,
}

#[derive(Debug, Clone)]
enum ExportKind {
    Func(u32),
    Table,
    Memory,
    Global,
}

#[derive(Debug, Clone)]
struct DataSegment {
    offset: u32,
    bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
enum Instr {
    Unreachable,
    Nop,
    Block {
        end_after_pc: usize,
        arity: usize,
    },
    Loop {
        arity: usize,
    },
    If {
        else_pc: Option<usize>,
        end_after_pc: usize,
        arity: usize,
    },
    Else {
        end_after_pc: usize,
    },
    End,
    Br(u32),
    BrIf(u32),
    BrTable {
        targets: Vec<u32>,
        default_target: u32,
    },
    Return,
    Call(u32),
    Drop,
    Select,
    LocalGet(u32),
    LocalSet(u32),
    LocalTee(u32),
    GlobalGet(u32),
    GlobalSet(u32),
    I32Load {
        offset: u32,
    },
    I32Load8S {
        offset: u32,
    },
    I32Load8U {
        offset: u32,
    },
    I32Load16S {
        offset: u32,
    },
    I32Load16U {
        offset: u32,
    },
    I32Store {
        offset: u32,
    },
    I32Store8 {
        offset: u32,
    },
    I32Store16 {
        offset: u32,
    },
    MemorySize,
    MemoryGrow,
    I32Const(i32),
    I64Const(i64),
    I32Eqz,
    I32Eq,
    I32Ne,
    I32LtS,
    I32LtU,
    I32GtS,
    I32GtU,
    I32LeS,
    I32LeU,
    I32GeS,
    I32GeU,
    I32Clz,
    I32Ctz,
    I32Popcnt,
    I32Add,
    I32Sub,
    I32Mul,
    I32DivS,
    I32DivU,
    I32RemS,
    I32RemU,
    I32And,
    I32Or,
    I32Xor,
    I32Shl,
    I32ShrS,
    I32ShrU,
    I32Rotl,
    I32Rotr,
}

#[derive(Debug, Clone)]
struct DecodedFunction {
    type_idx: u32,
    local_types: Vec<ValType>,
    instrs: Vec<Instr>,
}

#[derive(Debug, Clone)]
struct DecodedModule {
    types: Vec<FuncType>,
    functions: Vec<DecodedFunction>,
    initial_pages: u32,
    max_pages: u32,
    has_memory: bool,
    globals: Vec<GlobalDef>,
    exports: BTreeMap<String, ExportKind>,
    data_segments: Vec<DataSegment>,
}

// ===========================================================================
// Public Entrypoint: Hermetic Wasm Check Execution
// ===========================================================================

/// Validates `manifest` + `wasm_bytes`, instantiates the module in a hermetic
/// zero-import sandbox, writes `json_input` into linear memory, and invokes
/// exported `check(ptr: i32, len: i32) -> i32` under `max_fuel` instruction metering.
///
/// Return code convention:
/// - `1` -> compliant (`passed == true`)
/// - `0` (or any value `!= 1`) -> policy violation (`passed == false`)
pub fn execute_wasm_check(
    manifest: &WasmExtensionManifest,
    wasm_bytes: &[u8],
    json_input: &[u8],
    max_fuel: u64,
) -> Result<WasmCheckOutcome, DriftError> {
    verify_wasm_extension_bytes(manifest, wasm_bytes)?;

    let module = parse_wasm_module(&manifest.name, wasm_bytes)?;
    let mut vm = WasmInstance::instantiate(module, max_fuel)?;

    let input_len = i32::try_from(json_input.len())
        .map_err(|_| DriftError::WasmTrap("json_input exceeds i32 length".to_string()))?;

    let input_ptr: usize = if vm.has_exported_func("alloc") {
        let raw_ptr = vm.invoke_export_i32("alloc", &[WasmVal::I32(input_len)])?;
        if raw_ptr < 0 {
            return Err(DriftError::WasmTrap(format!(
                "exported `alloc` returned negative pointer {raw_ptr}"
            )));
        }
        raw_ptr as usize
    } else {
        DEFAULT_WASM_INPUT_OFFSET
    };

    vm.write_input_slice(input_ptr, json_input)?;

    let ptr_i32 = i32::try_from(input_ptr)
        .map_err(|_| DriftError::WasmTrap("input pointer overflows i32".to_string()))?;
    let return_code =
        vm.invoke_export_i32("check", &[WasmVal::I32(ptr_i32), WasmVal::I32(input_len)])?;

    Ok(WasmCheckOutcome {
        extension_name: manifest.name.clone(),
        passed: return_code == 1,
        return_code,
        fuel_consumed: vm.fuel_consumed,
    })
}

// ===========================================================================
// Public Helper: Minimal Wasm Byte-Scan Module Assembler
// ===========================================================================

/// Assembles a spec-valid WebAssembly 1.0 `.wasm` binary module whose exported
/// `check(ptr: i32, len: i32) -> i32` scans linear memory `[ptr..ptr + len]` in a
/// nested Wasm `loop` and returns `0` if `forbidden_substring` occurs anywhere in
/// the input slice, or `1` otherwise.
pub fn assemble_minimal_wasm_byte_scan_module(forbidden_substring: &[u8]) -> Vec<u8> {
    let capped_pat = if forbidden_substring.len() > DEFAULT_WASM_INPUT_OFFSET {
        &forbidden_substring[..DEFAULT_WASM_INPUT_OFFSET]
    } else {
        forbidden_substring
    };
    let pat_len = capped_pat.len() as i32;

    let mut wasm = Vec::with_capacity(256 + capped_pat.len());
    // 8-byte Wasm 1.0 header: `\0asm` + version 1
    wasm.extend_from_slice(&WASM_MAGIC_BYTES);
    wasm.extend_from_slice(&WASM_VERSION_1_BYTES);

    // Section 1: Type section — 1 functype `(i32, i32) -> (i32)`
    let type_payload = vec![0x01, 0x60, 0x02, 0x7F, 0x7F, 0x01, 0x7F];
    append_section(&mut wasm, 1, &type_payload);

    // Section 3: Function section — func 0 uses type 0
    append_section(&mut wasm, 3, &[0x01, 0x00]);

    // Section 5: Memory section — 1 linear memory (min = 2 pages, max = 16 pages)
    append_section(
        &mut wasm,
        5,
        &[0x01, 0x01, 0x02, MAX_WASM_MEMORY_PAGES as u8],
    );

    // Section 7: Export section — export `"memory"` (mem 0) and `"check"` (func 0)
    let mut export_payload = Vec::new();
    encode_u32_leb128(2, &mut export_payload);
    // "memory"
    encode_u32_leb128(6, &mut export_payload);
    export_payload.extend_from_slice(b"memory");
    export_payload.push(0x02);
    encode_u32_leb128(0, &mut export_payload);
    // "check"
    encode_u32_leb128(5, &mut export_payload);
    export_payload.extend_from_slice(b"check");
    export_payload.push(0x00);
    encode_u32_leb128(0, &mut export_payload);
    append_section(&mut wasm, 7, &export_payload);

    // Section 10: Code section — `check(ptr: local 0, len: local 1) -> i32`
    // Locals: local 2 = i, local 3 = j, local 4 = mismatch
    let mut func_body = Vec::new();
    if pat_len == 0 {
        // 0 extra locals; empty pattern immediately violates -> return 0
        encode_u32_leb128(0, &mut func_body);
        func_body.push(0x41); // i32.const 0
        encode_i32_leb128(0, &mut func_body);
        func_body.push(0x0B); // end
    } else {
        // 1 local declaration group: 3 x i32 (`local 2..=4`)
        encode_u32_leb128(1, &mut func_body);
        encode_u32_leb128(3, &mut func_body);
        func_body.push(0x7F);

        // if (len < pat_len) return 1;
        func_body.extend_from_slice(&[0x20, 0x01]); // local.get $len
        func_body.push(0x41);
        encode_i32_leb128(pat_len, &mut func_body);
        func_body.push(0x49); // i32.lt_u
        func_body.extend_from_slice(&[0x04, 0x40]); // if (empty)
        func_body.extend_from_slice(&[0x41, 0x01, 0x0F]); // i32.const 1; return
        func_body.push(0x0B); // end if

        // i = 0
        func_body.extend_from_slice(&[0x41, 0x00, 0x21, 0x02]);

        // block $outer_done
        func_body.extend_from_slice(&[0x02, 0x40]);
        // loop $outer_loop
        func_body.extend_from_slice(&[0x03, 0x40]);

        // br_if $outer_done (depth 1) when (i + pat_len) > len
        func_body.extend_from_slice(&[0x20, 0x02]); // local.get $i
        func_body.push(0x41);
        encode_i32_leb128(pat_len, &mut func_body);
        func_body.push(0x6A); // i32.add
        func_body.extend_from_slice(&[0x20, 0x01]); // local.get $len
        func_body.push(0x4B); // i32.gt_u
        func_body.extend_from_slice(&[0x0D, 0x01]); // br_if 1 ($outer_done)

        // j = 0; mismatch = 0
        func_body.extend_from_slice(&[0x41, 0x00, 0x21, 0x03]);
        func_body.extend_from_slice(&[0x41, 0x00, 0x21, 0x04]);

        // block $inner_done
        func_body.extend_from_slice(&[0x02, 0x40]);
        // loop $inner_loop
        func_body.extend_from_slice(&[0x03, 0x40]);

        // br_if $inner_done (depth 1) when j >= pat_len
        func_body.extend_from_slice(&[0x20, 0x03]); // local.get $j
        func_body.push(0x41);
        encode_i32_leb128(pat_len, &mut func_body);
        func_body.push(0x4F); // i32.ge_u
        func_body.extend_from_slice(&[0x0D, 0x01]); // br_if 1 ($inner_done)

        // mem[ptr + i + j] != mem[0 + j]
        func_body.extend_from_slice(&[
            0x20, 0x00, // local.get $ptr
            0x20, 0x02, // local.get $i
            0x6A, // i32.add
            0x20, 0x03, // local.get $j
            0x6A, // i32.add
            0x2D, 0x00, 0x00, // i32.load8_u align=0 offset=0
            0x20, 0x03, // local.get $j
            0x2D, 0x00, 0x00, // i32.load8_u align=0 offset=0
            0x47, // i32.ne
            0x04, 0x40, // if (empty)
            0x41, 0x01, 0x21, 0x04, // mismatch = 1
            0x0C, 0x02, // br 2 ($inner_done)
            0x0B, // end if
        ]);

        // j = j + 1; br 0 ($inner_loop)
        func_body.extend_from_slice(&[
            0x20, 0x03, // local.get $j
            0x41, 0x01, // i32.const 1
            0x6A, // i32.add
            0x21, 0x03, // local.set $j
            0x0C, 0x00, // br 0 ($inner_loop)
            0x0B, // end $inner_loop
            0x0B, // end $inner_done
        ]);

        // if (mismatch == 0) return 0;
        func_body.extend_from_slice(&[
            0x20, 0x04, // local.get $mismatch
            0x45, // i32.eqz
            0x04, 0x40, // if (empty)
            0x41, 0x00, // i32.const 0
            0x0F, // return
            0x0B, // end if
        ]);

        // i = i + 1; br 0 ($outer_loop)
        func_body.extend_from_slice(&[
            0x20, 0x02, // local.get $i
            0x41, 0x01, // i32.const 1
            0x6A, // i32.add
            0x21, 0x02, // local.set $i
            0x0C, 0x00, // br 0 ($outer_loop)
            0x0B, // end $outer_loop
            0x0B, // end $outer_done
        ]);

        // Default pass -> return 1
        func_body.extend_from_slice(&[0x41, 0x01, 0x0B]);
    }

    let mut code_payload = Vec::new();
    encode_u32_leb128(1, &mut code_payload);
    encode_u32_leb128(func_body.len() as u32, &mut code_payload);
    code_payload.extend_from_slice(&func_body);
    append_section(&mut wasm, 10, &code_payload);

    // Section 11: Data section — store `capped_pat` at memory offset 0
    if !capped_pat.is_empty() {
        let mut data_payload = Vec::new();
        encode_u32_leb128(1, &mut data_payload);
        data_payload.push(0x00); // active segment, memory 0
        data_payload.extend_from_slice(&[0x41, 0x00, 0x0B]); // i32.const 0; end
        encode_u32_leb128(capped_pat.len() as u32, &mut data_payload);
        data_payload.extend_from_slice(capped_pat);
        append_section(&mut wasm, 11, &data_payload);
    }

    wasm
}

// ===========================================================================
// Public OCI Image Layout v1.0 Packager & Loader
// ===========================================================================

/// Packages a verified [`WasmExtensionManifest`] and `.wasm` binary into a standard
/// OCI Image Layout v1.0 directory (`oci-layout`, `index.json`, and `blobs/sha256/<digest>`).
pub fn package_wasm_oci_layout(
    dir: &Path,
    manifest: &WasmExtensionManifest,
    wasm_bytes: &[u8],
) -> Result<OciWasmBundleMetadata, DriftError> {
    verify_wasm_extension_bytes(manifest, wasm_bytes)?;

    let blobs_dir = dir.join("blobs").join("sha256");
    fs::create_dir_all(&blobs_dir)
        .map_err(|e| DriftError::OciLayout(format!("failed to create OCI blobs dir: {e}")))?;

    // 1. Write `oci-layout`
    let oci_layout_bytes = serde_json::to_vec_pretty(&json!({
        "imageLayoutVersion": OCI_IMAGE_LAYOUT_VERSION,
    }))
    .map_err(|e| DriftError::OciLayout(e.to_string()))?;
    fs::write(dir.join("oci-layout"), &oci_layout_bytes)
        .map_err(|e| DriftError::OciLayout(format!("failed to write oci-layout: {e}")))?;

    // 2. Write config blob (`WasmExtensionManifest`)
    let config_bytes =
        serde_json::to_vec_pretty(manifest).map_err(|e| DriftError::OciLayout(e.to_string()))?;
    let config_hex = sha256_hex(&config_bytes);
    fs::write(blobs_dir.join(&config_hex), &config_bytes)
        .map_err(|e| DriftError::OciLayout(format!("failed to write config blob: {e}")))?;

    // 3. Write Wasm layer blob
    let wasm_hex = sha256_hex(wasm_bytes);
    fs::write(blobs_dir.join(&wasm_hex), wasm_bytes)
        .map_err(|e| DriftError::OciLayout(format!("failed to write wasm layer blob: {e}")))?;

    // 4. Write OCI Image Manifest blob
    let config_digest = format!("sha256:{config_hex}");
    let wasm_layer_digest = format!("sha256:{wasm_hex}");
    let oci_manifest_json = json!({
        "schemaVersion": 2,
        "mediaType": OCI_MANIFEST_MEDIA_TYPE,
        "artifactType": OCI_WASM_ARTIFACT_TYPE,
        "config": {
            "mediaType": OCI_WASM_CONFIG_MEDIA_TYPE,
            "digest": config_digest,
            "size": config_bytes.len(),
        },
        "layers": [
            {
                "mediaType": OCI_WASM_LAYER_MEDIA_TYPE,
                "digest": wasm_layer_digest,
                "size": wasm_bytes.len(),
            }
        ],
        "annotations": {
            "io.makefast.extension.name": manifest.name,
            "org.opencontainers.image.ref.name": manifest.oci_ref,
        }
    });
    let oci_manifest_bytes = serde_json::to_vec_pretty(&oci_manifest_json)
        .map_err(|e| DriftError::OciLayout(e.to_string()))?;
    let manifest_hex = sha256_hex(&oci_manifest_bytes);
    let manifest_digest = format!("sha256:{manifest_hex}");
    fs::write(blobs_dir.join(&manifest_hex), &oci_manifest_bytes)
        .map_err(|e| DriftError::OciLayout(format!("failed to write OCI manifest blob: {e}")))?;

    // 5. Write `index.json`
    let index_json = json!({
        "schemaVersion": 2,
        "mediaType": OCI_INDEX_MEDIA_TYPE,
        "manifests": [
            {
                "mediaType": OCI_MANIFEST_MEDIA_TYPE,
                "artifactType": OCI_WASM_ARTIFACT_TYPE,
                "digest": manifest_digest,
                "size": oci_manifest_bytes.len(),
                "annotations": {
                    "io.makefast.extension.name": manifest.name,
                    "org.opencontainers.image.ref.name": manifest.oci_ref,
                }
            }
        ]
    });
    let index_bytes =
        serde_json::to_vec_pretty(&index_json).map_err(|e| DriftError::OciLayout(e.to_string()))?;
    fs::write(dir.join("index.json"), &index_bytes)
        .map_err(|e| DriftError::OciLayout(format!("failed to write index.json: {e}")))?;

    Ok(OciWasmBundleMetadata {
        root_dir: dir.to_path_buf(),
        manifest_digest,
        config_digest,
        wasm_layer_digest,
    })
}

/// Loads and cryptographically verifies an OCI Image Layout v1.0 Wasm bundle from `dir`,
/// checking every blob's SHA-256 digest and capability policy before returning `(manifest, wasm_bytes)`.
pub fn load_wasm_oci_layout(dir: &Path) -> Result<(WasmExtensionManifest, Vec<u8>), DriftError> {
    let layout_raw = fs::read_to_string(dir.join("oci-layout"))
        .map_err(|e| DriftError::OciLayout(format!("missing or unreadable oci-layout: {e}")))?;
    let layout_json: Value = serde_json::from_str(&layout_raw)
        .map_err(|e| DriftError::OciLayout(format!("invalid oci-layout JSON: {e}")))?;
    let version = layout_json
        .get("imageLayoutVersion")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if version != OCI_IMAGE_LAYOUT_VERSION {
        return Err(DriftError::OciLayout(format!(
            "unsupported imageLayoutVersion `{version}` (expected `{OCI_IMAGE_LAYOUT_VERSION}`)"
        )));
    }

    let index_raw = fs::read_to_string(dir.join("index.json"))
        .map_err(|e| DriftError::OciLayout(format!("missing or unreadable index.json: {e}")))?;
    let index_json: Value = serde_json::from_str(&index_raw)
        .map_err(|e| DriftError::OciLayout(format!("invalid index.json: {e}")))?;
    let manifest_desc = index_json
        .get("manifests")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .ok_or_else(|| {
            DriftError::OciLayout("index.json contains zero manifest descriptors".to_string())
        })?;

    let manifest_digest = manifest_desc
        .get("digest")
        .and_then(Value::as_str)
        .ok_or_else(|| DriftError::OciLayout("manifest descriptor missing `digest`".to_string()))?;
    let manifest_bytes = read_verified_oci_blob(dir, manifest_digest)?;
    let oci_manifest: Value = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| DriftError::OciLayout(format!("invalid OCI manifest JSON: {e}")))?;

    let config_digest = oci_manifest
        .get("config")
        .and_then(|c| c.get("digest"))
        .and_then(Value::as_str)
        .ok_or_else(|| DriftError::OciLayout("OCI manifest missing `config.digest`".to_string()))?;
    let config_bytes = read_verified_oci_blob(dir, config_digest)?;
    let ext_manifest: WasmExtensionManifest = serde_json::from_slice(&config_bytes)
        .map_err(|e| DriftError::OciLayout(format!("invalid WasmExtensionManifest blob: {e}")))?;

    let layer_digest = oci_manifest
        .get("layers")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|l| l.get("digest"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            DriftError::OciLayout("OCI manifest missing Wasm layer `digest`".to_string())
        })?;
    let wasm_bytes = read_verified_oci_blob(dir, layer_digest)?;

    verify_wasm_extension_bytes(&ext_manifest, &wasm_bytes)?;
    Ok((ext_manifest, wasm_bytes))
}

fn read_verified_oci_blob(dir: &Path, digest: &str) -> Result<Vec<u8>, DriftError> {
    let hex = digest.strip_prefix("sha256:").ok_or_else(|| {
        DriftError::OciLayout(format!("OCI digest `{digest}` must begin with `sha256:`"))
    })?;
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DriftError::OciLayout(format!(
            "invalid sha256 hex digest `{digest}`"
        )));
    }
    let hex_lower = hex.to_ascii_lowercase();
    let blob_path = dir.join("blobs").join("sha256").join(&hex_lower);
    let bytes = fs::read(&blob_path).map_err(|e| {
        DriftError::OciLayout(format!(
            "failed to read OCI blob `{}`: {e}",
            blob_path.display()
        ))
    })?;
    let actual_hex = sha256_hex(&bytes);
    if actual_hex != hex_lower {
        return Err(DriftError::OciLayout(format!(
            "OCI blob digest mismatch: expected `sha256:{hex_lower}`, computed `sha256:{actual_hex}`"
        )));
    }
    Ok(bytes)
}

// ===========================================================================
// WebAssembly 1.0 Binary Reader & Module Decoder
// ===========================================================================

struct ByteReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> ByteReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn is_empty(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn read_u8(&mut self) -> Result<u8, DriftError> {
        let b = *self.bytes.get(self.pos).ok_or_else(|| {
            DriftError::WasmDecode("unexpected EOF while reading WebAssembly binary".to_string())
        })?;
        self.pos += 1;
        Ok(b)
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], DriftError> {
        let end = self.pos.checked_add(len).ok_or_else(|| {
            DriftError::WasmDecode("byte length overflow in WebAssembly binary".to_string())
        })?;
        if end > self.bytes.len() {
            return Err(DriftError::WasmDecode(
                "unexpected EOF in WebAssembly section payload".to_string(),
            ));
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u32_leb128(&mut self) -> Result<u32, DriftError> {
        let mut result = 0u32;
        let mut shift = 0u32;
        for idx in 0..5 {
            let byte = self.read_u8()?;
            if idx == 4 && (byte & 0xF0) != 0 {
                return Err(DriftError::WasmDecode(
                    "u32 LEB128 integer overflow".to_string(),
                ));
            }
            result |= u32::from(byte & 0x7F) << shift;
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
            shift += 7;
        }
        Err(DriftError::WasmDecode(
            "unterminated u32 LEB128 integer".to_string(),
        ))
    }

    fn read_i32_leb128(&mut self) -> Result<i32, DriftError> {
        let mut result = 0i32;
        let mut shift = 0u32;
        for idx in 0..5 {
            let byte = self.read_u8()?;
            if idx == 4 {
                let sign_bit = (byte & 0x08) != 0;
                let upper = byte & 0xF0;
                if (sign_bit && upper != 0x70) || (!sign_bit && upper != 0x00) {
                    return Err(DriftError::WasmDecode(
                        "i32 sLEB128 integer overflow".to_string(),
                    ));
                }
            }
            result |= i32::from(byte & 0x7F) << shift;
            shift += 7;
            if (byte & 0x80) == 0 {
                if shift < 32 && (byte & 0x40) != 0 {
                    result |= !0i32 << shift;
                }
                return Ok(result);
            }
        }
        Err(DriftError::WasmDecode(
            "unterminated i32 sLEB128 integer".to_string(),
        ))
    }

    fn read_i64_leb128(&mut self) -> Result<i64, DriftError> {
        let mut result = 0i64;
        let mut shift = 0u32;
        for idx in 0..10 {
            let byte = self.read_u8()?;
            if idx == 9 {
                let sign_bit = (byte & 0x01) != 0;
                let upper = byte & 0xFE;
                if (sign_bit && upper != 0x7E) || (!sign_bit && upper != 0x00) {
                    return Err(DriftError::WasmDecode(
                        "i64 sLEB128 integer overflow".to_string(),
                    ));
                }
            }
            result |= i64::from(byte & 0x7F) << shift;
            shift += 7;
            if (byte & 0x80) == 0 {
                if shift < 64 && (byte & 0x40) != 0 {
                    result |= !0i64 << shift;
                }
                return Ok(result);
            }
        }
        Err(DriftError::WasmDecode(
            "unterminated i64 sLEB128 integer".to_string(),
        ))
    }

    fn read_valtype(&mut self) -> Result<ValType, DriftError> {
        match self.read_u8()? {
            0x7F => Ok(ValType::I32),
            0x7E => Ok(ValType::I64),
            other => Err(DriftError::WasmDecode(format!(
                "unsupported WebAssembly value type `0x{other:02x}` (MVP supports i32/i64)"
            ))),
        }
    }

    fn read_name(&mut self) -> Result<String, DriftError> {
        let len = self.read_u32_leb128()? as usize;
        let raw = self.read_bytes(len)?;
        std::str::from_utf8(raw)
            .map(ToOwned::to_owned)
            .map_err(|e| DriftError::WasmDecode(format!("invalid UTF-8 name in Wasm binary: {e}")))
    }
}

fn parse_wasm_module(ext_name: &str, wasm_bytes: &[u8]) -> Result<DecodedModule, DriftError> {
    if wasm_bytes.len() < 8
        || wasm_bytes[0..4] != WASM_MAGIC_BYTES
        || wasm_bytes[4..8] != WASM_VERSION_1_BYTES
    {
        return Err(DriftError::WasmVerificationFailed {
            extension: ext_name.to_string(),
            reason: "invalid WebAssembly 1.0 header (expected `\\0asm` version 1)".to_string(),
        });
    }

    let mut reader = ByteReader::new(&wasm_bytes[8..]);
    let mut types: Vec<FuncType> = Vec::new();
    let mut func_type_indices: Vec<u32> = Vec::new();
    let mut initial_pages = 0u32;
    let mut max_pages = MAX_WASM_MEMORY_PAGES;
    let mut has_memory = false;
    let mut globals: Vec<GlobalDef> = Vec::new();
    let mut exports: BTreeMap<String, ExportKind> = BTreeMap::new();
    let mut code_bodies: Vec<(Vec<ValType>, Vec<Instr>)> = Vec::new();
    let mut data_segments: Vec<DataSegment> = Vec::new();

    while !reader.is_empty() {
        let section_id = reader.read_u8()?;
        let payload_len = reader.read_u32_leb128()? as usize;
        let payload = reader.read_bytes(payload_len)?;
        let mut sec = ByteReader::new(payload);

        match section_id {
            0 => {
                // Custom section: safely ignored.
            }
            1 => {
                let count = sec.read_u32_leb128()? as usize;
                for _ in 0..count {
                    let form = sec.read_u8()?;
                    if form != 0x60 {
                        return Err(DriftError::WasmDecode(format!(
                            "expected functype tag 0x60, got 0x{form:02x}"
                        )));
                    }
                    let param_count = sec.read_u32_leb128()? as usize;
                    let mut params = Vec::with_capacity(param_count.min(64));
                    for _ in 0..param_count {
                        params.push(sec.read_valtype()?);
                    }
                    let result_count = sec.read_u32_leb128()? as usize;
                    if result_count > 1 {
                        return Err(DriftError::WasmDecode(
                            "Wasm 1.0 MVP functions may return at most 1 value".to_string(),
                        ));
                    }
                    let mut results = Vec::with_capacity(result_count);
                    for _ in 0..result_count {
                        results.push(sec.read_valtype()?);
                    }
                    types.push(FuncType { params, results });
                }
            }
            2 => {
                return Err(DriftError::WasmVerificationFailed {
                    extension: ext_name.to_string(),
                    reason:
                        "hermetic sandbox violation: WebAssembly Import section (id=2) is forbidden"
                            .to_string(),
                });
            }
            3 => {
                let count = sec.read_u32_leb128()? as usize;
                for _ in 0..count {
                    let type_idx = sec.read_u32_leb128()?;
                    if (type_idx as usize) >= types.len() {
                        return Err(DriftError::WasmDecode(format!(
                            "function references out-of-bounds type index {type_idx}"
                        )));
                    }
                    func_type_indices.push(type_idx);
                }
            }
            4 => {
                // Optional empty/unused table section.
                let count = sec.read_u32_leb128()?;
                for _ in 0..count {
                    let _elem_type = sec.read_u8()?;
                    let flags = sec.read_u8()?;
                    let _initial = sec.read_u32_leb128()?;
                    if (flags & 0x01) != 0 {
                        let _max = sec.read_u32_leb128()?;
                    }
                }
            }
            5 => {
                let count = sec.read_u32_leb128()?;
                if count > 1 {
                    return Err(DriftError::WasmDecode(
                        "Wasm 1.0 allows at most 1 linear memory".to_string(),
                    ));
                }
                if count == 1 {
                    let flags = sec.read_u8()?;
                    let init_p = sec.read_u32_leb128()?;
                    let declared_max = if (flags & 0x01) != 0 {
                        let m = sec.read_u32_leb128()?;
                        if init_p > m {
                            return Err(DriftError::WasmDecode(
                                "memory initial pages exceed declared maximum pages".to_string(),
                            ));
                        }
                        m
                    } else {
                        MAX_WASM_MEMORY_PAGES
                    };
                    if init_p > MAX_WASM_MEMORY_PAGES {
                        return Err(DriftError::WasmTrap(format!(
                            "initial memory {init_p} pages exceeds sandbox cap of {MAX_WASM_MEMORY_PAGES} pages"
                        )));
                    }
                    has_memory = true;
                    initial_pages = init_p;
                    max_pages = declared_max.min(MAX_WASM_MEMORY_PAGES);
                }
            }
            6 => {
                let count = sec.read_u32_leb128()? as usize;
                for _ in 0..count {
                    let val_type = sec.read_valtype()?;
                    let mut_byte = sec.read_u8()?;
                    let mutable = match mut_byte {
                        0x00 => false,
                        0x01 => true,
                        other => {
                            return Err(DriftError::WasmDecode(format!(
                                "invalid global mutability byte 0x{other:02x}"
                            )))
                        }
                    };
                    let init = decode_const_expr(&mut sec, val_type)?;
                    globals.push(GlobalDef {
                        val_type,
                        mutable,
                        init,
                    });
                }
            }
            7 => {
                let count = sec.read_u32_leb128()? as usize;
                for _ in 0..count {
                    let name = sec.read_name()?;
                    let kind_byte = sec.read_u8()?;
                    let index = sec.read_u32_leb128()?;
                    let kind = match kind_byte {
                        0x00 => {
                            if (index as usize) >= func_type_indices.len() {
                                return Err(DriftError::WasmDecode(format!(
                                    "exported function index {index} out of bounds"
                                )));
                            }
                            ExportKind::Func(index)
                        }
                        0x01 => ExportKind::Table,
                        0x02 => {
                            if index != 0 || !has_memory {
                                return Err(DriftError::WasmDecode(format!(
                                    "exported memory index {index} out of bounds"
                                )));
                            }
                            ExportKind::Memory
                        }
                        0x03 => {
                            if (index as usize) >= globals.len() {
                                return Err(DriftError::WasmDecode(format!(
                                    "exported global index {index} out of bounds"
                                )));
                            }
                            ExportKind::Global
                        }
                        other => {
                            return Err(DriftError::WasmDecode(format!(
                                "invalid export kind 0x{other:02x}"
                            )))
                        }
                    };
                    exports.insert(name, kind);
                }
            }
            8 => {
                return Err(DriftError::WasmVerificationFailed {
                    extension: ext_name.to_string(),
                    reason:
                        "hermetic sandbox violation: WebAssembly Start section (id=8) is forbidden"
                            .to_string(),
                });
            }
            10 => {
                let count = sec.read_u32_leb128()? as usize;
                if count != func_type_indices.len() {
                    return Err(DriftError::WasmDecode(format!(
                        "code section count ({count}) does not match function section count ({})",
                        func_type_indices.len()
                    )));
                }
                for &type_idx_u32 in &func_type_indices {
                    let body_len = sec.read_u32_leb128()? as usize;
                    let body_bytes = sec.read_bytes(body_len)?;
                    let type_idx = type_idx_u32 as usize;
                    let return_arity = types[type_idx].results.len();
                    code_bodies.push(decode_function_body(body_bytes, return_arity)?);
                }
            }
            11 => {
                let count = sec.read_u32_leb128()? as usize;
                for _ in 0..count {
                    let mode = sec.read_u32_leb128()?;
                    if mode != 0 {
                        return Err(DriftError::WasmDecode(format!(
                            "unsupported non-zero Wasm 1.0 data segment mode {mode}"
                        )));
                    }
                    let offset_val = decode_const_expr(&mut sec, ValType::I32)?;
                    let offset_i32 = offset_val.as_i32()?;
                    if offset_i32 < 0 {
                        return Err(DriftError::WasmTrap(
                            "negative active data segment offset".to_string(),
                        ));
                    }
                    let data_len = sec.read_u32_leb128()? as usize;
                    let bytes = sec.read_bytes(data_len)?.to_vec();
                    data_segments.push(DataSegment {
                        offset: offset_i32 as u32,
                        bytes,
                    });
                }
            }
            other => {
                return Err(DriftError::WasmDecode(format!(
                    "unsupported WebAssembly section id {other}"
                )));
            }
        }

        if !sec.is_empty() {
            return Err(DriftError::WasmDecode(format!(
                "trailing unparsed bytes in WebAssembly section {section_id}"
            )));
        }
    }

    if code_bodies.len() != func_type_indices.len() {
        return Err(DriftError::WasmDecode(
            "missing Code section for declared functions".to_string(),
        ));
    }

    let functions = func_type_indices
        .into_iter()
        .zip(code_bodies)
        .map(|(type_idx, (local_types, instrs))| DecodedFunction {
            type_idx,
            local_types,
            instrs,
        })
        .collect();

    Ok(DecodedModule {
        types,
        functions,
        initial_pages,
        max_pages,
        has_memory,
        globals,
        exports,
        data_segments,
    })
}

fn decode_const_expr(sec: &mut ByteReader<'_>, expected: ValType) -> Result<WasmVal, DriftError> {
    let op = sec.read_u8()?;
    let val = match (op, expected) {
        (0x41, ValType::I32) => WasmVal::I32(sec.read_i32_leb128()?),
        (0x42, ValType::I64) => WasmVal::I64(sec.read_i64_leb128()?),
        _ => {
            return Err(DriftError::WasmDecode(format!(
                "unsupported initializer opcode 0x{op:02x} for {expected:?}"
            )));
        }
    };
    let end = sec.read_u8()?;
    if end != 0x0B {
        return Err(DriftError::WasmDecode(
            "constant initializer expression missing trailing 0x0B `end`".to_string(),
        ));
    }
    Ok(val)
}

#[derive(Debug, Clone)]
enum CompileCtrlKind {
    Func,
    Block {
        block_instr_idx: usize,
    },
    Loop,
    If {
        if_instr_idx: usize,
        else_instr_idx: Option<usize>,
    },
}

#[derive(Debug, Clone)]
struct CompileCtrlFrame {
    kind: CompileCtrlKind,
    arity: usize,
}

fn read_block_arity(reader: &mut ByteReader<'_>) -> Result<usize, DriftError> {
    match reader.read_u8()? {
        0x40 => Ok(0),
        0x7F | 0x7E => Ok(1),
        other => Err(DriftError::WasmDecode(format!(
            "unsupported blocktype byte 0x{other:02x}"
        ))),
    }
}

fn decode_function_body(
    body_bytes: &[u8],
    return_arity: usize,
) -> Result<(Vec<ValType>, Vec<Instr>), DriftError> {
    let mut reader = ByteReader::new(body_bytes);
    let group_count = reader.read_u32_leb128()? as usize;
    let mut local_types = Vec::new();

    for _ in 0..group_count {
        let repeat = reader.read_u32_leb128()? as usize;
        let vt = reader.read_valtype()?;
        if local_types.len().saturating_add(repeat) > MAX_LOCALS_PER_FUNC {
            return Err(DriftError::WasmDecode(format!(
                "function exceeds maximum local count ({MAX_LOCALS_PER_FUNC})"
            )));
        }
        for _ in 0..repeat {
            local_types.push(vt);
        }
    }

    let mut instrs: Vec<Instr> = Vec::new();
    let mut ctrl_stack = vec![CompileCtrlFrame {
        kind: CompileCtrlKind::Func,
        arity: return_arity,
    }];

    while !ctrl_stack.is_empty() {
        let op = reader.read_u8()?;
        match op {
            0x00 => instrs.push(Instr::Unreachable),
            0x01 => instrs.push(Instr::Nop),
            0x02 => {
                let arity = read_block_arity(&mut reader)?;
                let idx = instrs.len();
                instrs.push(Instr::Block {
                    end_after_pc: 0,
                    arity,
                });
                ctrl_stack.push(CompileCtrlFrame {
                    kind: CompileCtrlKind::Block {
                        block_instr_idx: idx,
                    },
                    arity,
                });
            }
            0x03 => {
                let arity = read_block_arity(&mut reader)?;
                instrs.push(Instr::Loop { arity });
                ctrl_stack.push(CompileCtrlFrame {
                    kind: CompileCtrlKind::Loop,
                    arity,
                });
            }
            0x04 => {
                let arity = read_block_arity(&mut reader)?;
                let idx = instrs.len();
                instrs.push(Instr::If {
                    else_pc: None,
                    end_after_pc: 0,
                    arity,
                });
                ctrl_stack.push(CompileCtrlFrame {
                    kind: CompileCtrlKind::If {
                        if_instr_idx: idx,
                        else_instr_idx: None,
                    },
                    arity,
                });
            }
            0x05 => {
                let else_idx = instrs.len();
                let top = ctrl_stack.last_mut().ok_or_else(|| {
                    DriftError::WasmDecode("unexpected `else` with empty control stack".to_string())
                })?;
                match &mut top.kind {
                    CompileCtrlKind::If {
                        if_instr_idx,
                        else_instr_idx,
                    } if else_instr_idx.is_none() => {
                        let if_idx = *if_instr_idx;
                        *else_instr_idx = Some(else_idx);
                        if let Instr::If { else_pc, .. } = &mut instrs[if_idx] {
                            *else_pc = Some(else_idx);
                        }
                        instrs.push(Instr::Else { end_after_pc: 0 });
                    }
                    _ => {
                        return Err(DriftError::WasmDecode(
                            "`else` opcode must match an open `if` block".to_string(),
                        ));
                    }
                }
            }
            0x0B => {
                let popped = ctrl_stack.pop().ok_or_else(|| {
                    DriftError::WasmDecode("unmatched `end` in function body".to_string())
                })?;
                instrs.push(Instr::End);
                let end_after_pc = instrs.len();
                match popped.kind {
                    CompileCtrlKind::Func => {}
                    CompileCtrlKind::Loop => {}
                    CompileCtrlKind::Block { block_instr_idx } => {
                        if let Instr::Block {
                            end_after_pc: slot, ..
                        } = &mut instrs[block_instr_idx]
                        {
                            *slot = end_after_pc;
                        }
                    }
                    CompileCtrlKind::If {
                        if_instr_idx,
                        else_instr_idx,
                    } => {
                        if else_instr_idx.is_none() && popped.arity != 0 {
                            return Err(DriftError::WasmDecode(
                                "`if` block without `else` cannot have a result value".to_string(),
                            ));
                        }
                        if let Instr::If {
                            end_after_pc: slot, ..
                        } = &mut instrs[if_instr_idx]
                        {
                            *slot = end_after_pc;
                        }
                        if let Some(e_idx) = else_instr_idx {
                            if let Instr::Else { end_after_pc: slot } = &mut instrs[e_idx] {
                                *slot = end_after_pc;
                            }
                        }
                    }
                }
            }
            0x0C => instrs.push(Instr::Br(reader.read_u32_leb128()?)),
            0x0D => instrs.push(Instr::BrIf(reader.read_u32_leb128()?)),
            0x0E => {
                let count = reader.read_u32_leb128()? as usize;
                let mut targets = Vec::with_capacity(count.min(256));
                for _ in 0..count {
                    targets.push(reader.read_u32_leb128()?);
                }
                let default_target = reader.read_u32_leb128()?;
                instrs.push(Instr::BrTable {
                    targets,
                    default_target,
                });
            }
            0x0F => instrs.push(Instr::Return),
            0x10 => instrs.push(Instr::Call(reader.read_u32_leb128()?)),
            0x1A => instrs.push(Instr::Drop),
            0x1B => instrs.push(Instr::Select),
            0x20 => instrs.push(Instr::LocalGet(reader.read_u32_leb128()?)),
            0x21 => instrs.push(Instr::LocalSet(reader.read_u32_leb128()?)),
            0x22 => instrs.push(Instr::LocalTee(reader.read_u32_leb128()?)),
            0x23 => instrs.push(Instr::GlobalGet(reader.read_u32_leb128()?)),
            0x24 => instrs.push(Instr::GlobalSet(reader.read_u32_leb128()?)),
            0x28 => {
                let _align = reader.read_u32_leb128()?;
                instrs.push(Instr::I32Load {
                    offset: reader.read_u32_leb128()?,
                });
            }
            0x2C => {
                let _align = reader.read_u32_leb128()?;
                instrs.push(Instr::I32Load8S {
                    offset: reader.read_u32_leb128()?,
                });
            }
            0x2D => {
                let _align = reader.read_u32_leb128()?;
                instrs.push(Instr::I32Load8U {
                    offset: reader.read_u32_leb128()?,
                });
            }
            0x2E => {
                let _align = reader.read_u32_leb128()?;
                instrs.push(Instr::I32Load16S {
                    offset: reader.read_u32_leb128()?,
                });
            }
            0x2F => {
                let _align = reader.read_u32_leb128()?;
                instrs.push(Instr::I32Load16U {
                    offset: reader.read_u32_leb128()?,
                });
            }
            0x36 => {
                let _align = reader.read_u32_leb128()?;
                instrs.push(Instr::I32Store {
                    offset: reader.read_u32_leb128()?,
                });
            }
            0x3A => {
                let _align = reader.read_u32_leb128()?;
                instrs.push(Instr::I32Store8 {
                    offset: reader.read_u32_leb128()?,
                });
            }
            0x3B => {
                let _align = reader.read_u32_leb128()?;
                instrs.push(Instr::I32Store16 {
                    offset: reader.read_u32_leb128()?,
                });
            }
            0x3F => {
                let mem_idx = reader.read_u8()?;
                if mem_idx != 0 {
                    return Err(DriftError::WasmDecode(
                        "memory.size reserved byte must be 0x00".to_string(),
                    ));
                }
                instrs.push(Instr::MemorySize);
            }
            0x40 => {
                let mem_idx = reader.read_u8()?;
                if mem_idx != 0 {
                    return Err(DriftError::WasmDecode(
                        "memory.grow reserved byte must be 0x00".to_string(),
                    ));
                }
                instrs.push(Instr::MemoryGrow);
            }
            0x41 => instrs.push(Instr::I32Const(reader.read_i32_leb128()?)),
            0x42 => instrs.push(Instr::I64Const(reader.read_i64_leb128()?)),
            0x45 => instrs.push(Instr::I32Eqz),
            0x46 => instrs.push(Instr::I32Eq),
            0x47 => instrs.push(Instr::I32Ne),
            0x48 => instrs.push(Instr::I32LtS),
            0x49 => instrs.push(Instr::I32LtU),
            0x4A => instrs.push(Instr::I32GtS),
            0x4B => instrs.push(Instr::I32GtU),
            0x4C => instrs.push(Instr::I32LeS),
            0x4D => instrs.push(Instr::I32LeU),
            0x4E => instrs.push(Instr::I32GeS),
            0x4F => instrs.push(Instr::I32GeU),
            0x67 => instrs.push(Instr::I32Clz),
            0x68 => instrs.push(Instr::I32Ctz),
            0x69 => instrs.push(Instr::I32Popcnt),
            0x6A => instrs.push(Instr::I32Add),
            0x6B => instrs.push(Instr::I32Sub),
            0x6C => instrs.push(Instr::I32Mul),
            0x6D => instrs.push(Instr::I32DivS),
            0x6E => instrs.push(Instr::I32DivU),
            0x6F => instrs.push(Instr::I32RemS),
            0x70 => instrs.push(Instr::I32RemU),
            0x71 => instrs.push(Instr::I32And),
            0x72 => instrs.push(Instr::I32Or),
            0x73 => instrs.push(Instr::I32Xor),
            0x74 => instrs.push(Instr::I32Shl),
            0x75 => instrs.push(Instr::I32ShrS),
            0x76 => instrs.push(Instr::I32ShrU),
            0x77 => instrs.push(Instr::I32Rotl),
            0x78 => instrs.push(Instr::I32Rotr),
            other => {
                return Err(DriftError::WasmDecode(format!(
                    "unsupported WebAssembly opcode 0x{other:02x}"
                )));
            }
        }
    }

    if !reader.is_empty() {
        return Err(DriftError::WasmDecode(
            "trailing bytes after function `end` opcode".to_string(),
        ));
    }

    Ok((local_types, instrs))
}

// ===========================================================================
// Fuel-Metered Stack-Machine Interpreter
// ===========================================================================

#[derive(Debug, Clone)]
struct RuntimeLabel {
    target_pc: usize,
    branch_arity: usize,
    result_arity: usize,
    stack_height: usize,
}

struct WasmInstance {
    module: DecodedModule,
    memory: Vec<u8>,
    globals: Vec<(WasmVal, bool, ValType)>,
    value_stack: Vec<WasmVal>,
    fuel_consumed: u64,
    max_fuel: u64,
    call_depth: usize,
}

impl WasmInstance {
    fn instantiate(module: DecodedModule, max_fuel: u64) -> Result<Self, DriftError> {
        let initial_bytes = if module.has_memory {
            (module.initial_pages as usize) * WASM_PAGE_BYTES
        } else {
            0
        };
        let mut memory = vec![0u8; initial_bytes];

        for seg in &module.data_segments {
            if !module.has_memory {
                return Err(DriftError::WasmDecode(
                    "data segment present in module without linear memory".to_string(),
                ));
            }
            let start = seg.offset as usize;
            let end = start
                .checked_add(seg.bytes.len())
                .ok_or_else(|| DriftError::WasmTrap("data segment address overflow".to_string()))?;
            if end > memory.len() {
                return Err(DriftError::WasmTrap(
                    "data segment out of bounds of initial linear memory".to_string(),
                ));
            }
            memory[start..end].copy_from_slice(&seg.bytes);
        }

        let globals = module
            .globals
            .iter()
            .map(|g| (g.init, g.mutable, g.val_type))
            .collect();

        Ok(Self {
            module,
            memory,
            globals,
            value_stack: Vec::new(),
            fuel_consumed: 0,
            max_fuel,
            call_depth: 0,
        })
    }

    fn has_exported_func(&self, name: &str) -> bool {
        matches!(self.module.exports.get(name), Some(ExportKind::Func(_)))
    }

    fn write_input_slice(&mut self, offset: usize, data: &[u8]) -> Result<(), DriftError> {
        if !self.module.has_memory {
            return Err(DriftError::WasmTrap(
                "module does not declare linear memory".to_string(),
            ));
        }
        let end = offset
            .checked_add(data.len())
            .ok_or_else(|| DriftError::WasmTrap("input slice offset overflow".to_string()))?;

        if end > self.memory.len() {
            let needed_pages = end.div_ceil(WASM_PAGE_BYTES) as u32;
            if needed_pages > self.module.max_pages {
                return Err(DriftError::WasmTrap(format!(
                    "input requires {needed_pages} memory pages, exceeding cap of {} pages",
                    self.module.max_pages
                )));
            }
            self.memory
                .resize((needed_pages as usize) * WASM_PAGE_BYTES, 0);
        }

        self.memory[offset..end].copy_from_slice(data);
        Ok(())
    }

    fn invoke_export_i32(&mut self, name: &str, args: &[WasmVal]) -> Result<i32, DriftError> {
        let func_idx = match self.module.exports.get(name) {
            Some(ExportKind::Func(idx)) => *idx,
            Some(_) => {
                return Err(DriftError::WasmDecode(format!(
                    "export `{name}` is not a function"
                )))
            }
            None => {
                return Err(DriftError::WasmDecode(format!(
                    "module does not export required function `{name}`"
                )))
            }
        };

        self.call_function(func_idx, args)?;
        let ret = self.pop_val()?.as_i32()?;
        Ok(ret)
    }

    fn consume_fuel(&mut self) -> Result<(), DriftError> {
        if self.fuel_consumed >= self.max_fuel {
            return Err(DriftError::WasmTrap("fuel exhausted".to_string()));
        }
        self.fuel_consumed += 1;
        Ok(())
    }

    fn pop_val(&mut self) -> Result<WasmVal, DriftError> {
        self.value_stack
            .pop()
            .ok_or_else(|| DriftError::WasmTrap("operand stack underflow".to_string()))
    }

    fn pop_i32(&mut self) -> Result<i32, DriftError> {
        self.pop_val()?.as_i32()
    }

    fn effective_addr(&self, base: i32, offset: u32, width: usize) -> Result<usize, DriftError> {
        if !self.module.has_memory {
            return Err(DriftError::WasmTrap(
                "memory access in module without linear memory".to_string(),
            ));
        }
        let ea = (base as u32 as usize)
            .checked_add(offset as usize)
            .ok_or_else(|| DriftError::WasmTrap("out of bounds memory access".to_string()))?;
        let end = ea
            .checked_add(width)
            .ok_or_else(|| DriftError::WasmTrap("out of bounds memory access".to_string()))?;
        if end > self.memory.len() {
            return Err(DriftError::WasmTrap(
                "out of bounds memory access".to_string(),
            ));
        }
        Ok(ea)
    }

    fn call_function(&mut self, func_idx: u32, args: &[WasmVal]) -> Result<(), DriftError> {
        if self.call_depth >= MAX_WASM_CALL_DEPTH {
            return Err(DriftError::WasmTrap(format!(
                "call stack exhausted (max depth {MAX_WASM_CALL_DEPTH})"
            )));
        }

        let func = self
            .module
            .functions
            .get(func_idx as usize)
            .cloned()
            .ok_or_else(|| DriftError::WasmDecode(format!("invalid function index {func_idx}")))?;
        let sig = self
            .module
            .types
            .get(func.type_idx as usize)
            .cloned()
            .ok_or_else(|| {
                DriftError::WasmDecode(format!("invalid type index {}", func.type_idx))
            })?;

        if args.len() != sig.params.len() {
            return Err(DriftError::WasmTrap(format!(
                "argument count mismatch calling func {func_idx}: expected {}, got {}",
                sig.params.len(),
                args.len()
            )));
        }

        let mut locals = Vec::with_capacity(sig.params.len() + func.local_types.len());
        for (arg, expected_ty) in args.iter().zip(&sig.params) {
            match (arg, expected_ty) {
                (WasmVal::I32(_), ValType::I32) | (WasmVal::I64(_), ValType::I64) => {
                    locals.push(*arg);
                }
                _ => {
                    return Err(DriftError::WasmTrap(
                        "argument type mismatch on function invocation".to_string(),
                    ));
                }
            }
        }
        for &lt in &func.local_types {
            locals.push(WasmVal::default_for(lt));
        }

        let return_arity = sig.results.len();
        let stack_base = self.value_stack.len();
        let mut labels = vec![RuntimeLabel {
            target_pc: func.instrs.len(),
            branch_arity: return_arity,
            result_arity: return_arity,
            stack_height: stack_base,
        }];

        self.call_depth += 1;
        let exec_res = self.run_frame(&func.instrs, &mut locals, &mut labels);
        self.call_depth -= 1;
        exec_res
    }

    fn unwind_to_label(
        &mut self,
        labels: &mut Vec<RuntimeLabel>,
        depth: u32,
        use_branch_arity: bool,
    ) -> Result<usize, DriftError> {
        let d = depth as usize;
        if d >= labels.len() {
            return Err(DriftError::WasmTrap(format!(
                "branch depth {d} exceeds active label stack depth {}",
                labels.len()
            )));
        }
        let target_idx = labels.len() - 1 - d;
        let target = labels[target_idx].clone();
        labels.truncate(target_idx);

        let arity = if use_branch_arity {
            target.branch_arity
        } else {
            target.result_arity
        };

        let saved = if arity == 1 {
            Some(self.pop_val()?)
        } else {
            None
        };
        if self.value_stack.len() < target.stack_height {
            return Err(DriftError::WasmTrap(
                "operand stack underflow while unwinding block".to_string(),
            ));
        }
        self.value_stack.truncate(target.stack_height);
        if let Some(v) = saved {
            self.value_stack.push(v);
        }

        Ok(target.target_pc)
    }

    fn run_frame(
        &mut self,
        instrs: &[Instr],
        locals: &mut [WasmVal],
        labels: &mut Vec<RuntimeLabel>,
    ) -> Result<(), DriftError> {
        let mut pc = 0usize;

        while pc < instrs.len() && !labels.is_empty() {
            self.consume_fuel()?;

            match &instrs[pc] {
                Instr::Unreachable => {
                    return Err(DriftError::WasmTrap("unreachable executed".to_string()));
                }
                Instr::Nop => {
                    pc += 1;
                }
                Instr::Block {
                    end_after_pc,
                    arity,
                } => {
                    labels.push(RuntimeLabel {
                        target_pc: *end_after_pc,
                        branch_arity: *arity,
                        result_arity: *arity,
                        stack_height: self.value_stack.len(),
                    });
                    pc += 1;
                }
                Instr::Loop { arity } => {
                    labels.push(RuntimeLabel {
                        target_pc: pc,
                        branch_arity: 0,
                        result_arity: *arity,
                        stack_height: self.value_stack.len(),
                    });
                    pc += 1;
                }
                Instr::If {
                    else_pc,
                    end_after_pc,
                    arity,
                } => {
                    let cond = self.pop_i32()?;
                    if cond != 0 {
                        labels.push(RuntimeLabel {
                            target_pc: *end_after_pc,
                            branch_arity: *arity,
                            result_arity: *arity,
                            stack_height: self.value_stack.len(),
                        });
                        pc += 1;
                    } else if let Some(e_pc) = else_pc {
                        labels.push(RuntimeLabel {
                            target_pc: *end_after_pc,
                            branch_arity: *arity,
                            result_arity: *arity,
                            stack_height: self.value_stack.len(),
                        });
                        pc = *e_pc + 1;
                    } else {
                        pc = *end_after_pc;
                    }
                }
                Instr::Else { end_after_pc } => {
                    let _ = self.unwind_to_label(labels, 0, false)?;
                    pc = *end_after_pc;
                }
                Instr::End => {
                    let _ = self.unwind_to_label(labels, 0, false)?;
                    pc += 1;
                }
                Instr::Br(depth) => {
                    pc = self.unwind_to_label(labels, *depth, true)?;
                }
                Instr::BrIf(depth) => {
                    let cond = self.pop_i32()?;
                    if cond != 0 {
                        pc = self.unwind_to_label(labels, *depth, true)?;
                    } else {
                        pc += 1;
                    }
                }
                Instr::BrTable {
                    targets,
                    default_target,
                } => {
                    let idx = self.pop_i32()? as u32 as usize;
                    let chosen = targets.get(idx).copied().unwrap_or(*default_target);
                    pc = self.unwind_to_label(labels, chosen, true)?;
                }
                Instr::Return => {
                    let root_depth = (labels.len() - 1) as u32;
                    pc = self.unwind_to_label(labels, root_depth, true)?;
                }
                Instr::Call(callee_idx) => {
                    let callee =
                        self.module
                            .functions
                            .get(*callee_idx as usize)
                            .ok_or_else(|| {
                                DriftError::WasmDecode(format!("invalid callee index {callee_idx}"))
                            })?;
                    let param_len = self.module.types[callee.type_idx as usize].params.len();
                    let mut call_args = vec![WasmVal::I32(0); param_len];
                    for slot in call_args.iter_mut().rev() {
                        *slot = self.pop_val()?;
                    }
                    self.call_function(*callee_idx, &call_args)?;
                    pc += 1;
                }
                Instr::Drop => {
                    let _ = self.pop_val()?;
                    pc += 1;
                }
                Instr::Select => {
                    let cond = self.pop_i32()?;
                    let val2 = self.pop_val()?;
                    let val1 = self.pop_val()?;
                    self.value_stack.push(if cond != 0 { val1 } else { val2 });
                    pc += 1;
                }
                Instr::LocalGet(idx) => {
                    let val = *locals.get(*idx as usize).ok_or_else(|| {
                        DriftError::WasmTrap(format!("local.get out of bounds: {idx}"))
                    })?;
                    self.value_stack.push(val);
                    pc += 1;
                }
                Instr::LocalSet(idx) => {
                    let val = self.pop_val()?;
                    let slot = locals.get_mut(*idx as usize).ok_or_else(|| {
                        DriftError::WasmTrap(format!("local.set out of bounds: {idx}"))
                    })?;
                    *slot = val;
                    pc += 1;
                }
                Instr::LocalTee(idx) => {
                    let val = *self.value_stack.last().ok_or_else(|| {
                        DriftError::WasmTrap("operand stack underflow on local.tee".to_string())
                    })?;
                    let slot = locals.get_mut(*idx as usize).ok_or_else(|| {
                        DriftError::WasmTrap(format!("local.tee out of bounds: {idx}"))
                    })?;
                    *slot = val;
                    pc += 1;
                }
                Instr::GlobalGet(idx) => {
                    let (val, _, _) = *self.globals.get(*idx as usize).ok_or_else(|| {
                        DriftError::WasmTrap(format!("global.get out of bounds: {idx}"))
                    })?;
                    self.value_stack.push(val);
                    pc += 1;
                }
                Instr::GlobalSet(idx) => {
                    let val = self.pop_val()?;
                    let (slot, mutable, expected_ty) =
                        self.globals.get_mut(*idx as usize).ok_or_else(|| {
                            DriftError::WasmTrap(format!("global.set out of bounds: {idx}"))
                        })?;
                    if !*mutable {
                        return Err(DriftError::WasmTrap(
                            "cannot mutate immutable global".to_string(),
                        ));
                    }
                    match (val, *expected_ty) {
                        (WasmVal::I32(_), ValType::I32) | (WasmVal::I64(_), ValType::I64) => {
                            *slot = val;
                        }
                        _ => {
                            return Err(DriftError::WasmTrap(
                                "global.set value type mismatch".to_string(),
                            ));
                        }
                    }
                    pc += 1;
                }
                Instr::I32Load { offset } => {
                    let base = self.pop_i32()?;
                    let ea = self.effective_addr(base, *offset, 4)?;
                    let bytes: [u8; 4] = self.memory[ea..ea + 4]
                        .try_into()
                        .map_err(|_| DriftError::WasmTrap("i32.load slice error".to_string()))?;
                    self.value_stack
                        .push(WasmVal::I32(i32::from_le_bytes(bytes)));
                    pc += 1;
                }
                Instr::I32Load8S { offset } => {
                    let base = self.pop_i32()?;
                    let ea = self.effective_addr(base, *offset, 1)?;
                    self.value_stack
                        .push(WasmVal::I32(i32::from(self.memory[ea] as i8)));
                    pc += 1;
                }
                Instr::I32Load8U { offset } => {
                    let base = self.pop_i32()?;
                    let ea = self.effective_addr(base, *offset, 1)?;
                    self.value_stack
                        .push(WasmVal::I32(i32::from(self.memory[ea])));
                    pc += 1;
                }
                Instr::I32Load16S { offset } => {
                    let base = self.pop_i32()?;
                    let ea = self.effective_addr(base, *offset, 2)?;
                    let v = i16::from_le_bytes([self.memory[ea], self.memory[ea + 1]]);
                    self.value_stack.push(WasmVal::I32(i32::from(v)));
                    pc += 1;
                }
                Instr::I32Load16U { offset } => {
                    let base = self.pop_i32()?;
                    let ea = self.effective_addr(base, *offset, 2)?;
                    let v = u16::from_le_bytes([self.memory[ea], self.memory[ea + 1]]);
                    self.value_stack.push(WasmVal::I32(i32::from(v)));
                    pc += 1;
                }
                Instr::I32Store { offset } => {
                    let val = self.pop_i32()?;
                    let base = self.pop_i32()?;
                    let ea = self.effective_addr(base, *offset, 4)?;
                    self.memory[ea..ea + 4].copy_from_slice(&val.to_le_bytes());
                    pc += 1;
                }
                Instr::I32Store8 { offset } => {
                    let val = self.pop_i32()?;
                    let base = self.pop_i32()?;
                    let ea = self.effective_addr(base, *offset, 1)?;
                    self.memory[ea] = val as u8;
                    pc += 1;
                }
                Instr::I32Store16 { offset } => {
                    let val = self.pop_i32()?;
                    let base = self.pop_i32()?;
                    let ea = self.effective_addr(base, *offset, 2)?;
                    self.memory[ea..ea + 2].copy_from_slice(&(val as u16).to_le_bytes());
                    pc += 1;
                }
                Instr::MemorySize => {
                    let pages = (self.memory.len() / WASM_PAGE_BYTES) as i32;
                    self.value_stack.push(WasmVal::I32(pages));
                    pc += 1;
                }
                Instr::MemoryGrow => {
                    let delta = self.pop_i32()? as u32;
                    let cur_pages = (self.memory.len() / WASM_PAGE_BYTES) as u32;
                    match cur_pages.checked_add(delta) {
                        Some(new_pages) if new_pages <= self.module.max_pages => {
                            self.memory
                                .resize((new_pages as usize) * WASM_PAGE_BYTES, 0);
                            self.value_stack.push(WasmVal::I32(cur_pages as i32));
                        }
                        _ => {
                            self.value_stack.push(WasmVal::I32(-1));
                        }
                    }
                    pc += 1;
                }
                Instr::I32Const(v) => {
                    self.value_stack.push(WasmVal::I32(*v));
                    pc += 1;
                }
                Instr::I64Const(v) => {
                    self.value_stack.push(WasmVal::I64(*v));
                    pc += 1;
                }
                Instr::I32Eqz => {
                    let a = self.pop_i32()?;
                    self.value_stack.push(WasmVal::I32(i32::from(a == 0)));
                    pc += 1;
                }
                Instr::I32Eq => {
                    let rhs = self.pop_i32()?;
                    let lhs = self.pop_i32()?;
                    self.value_stack.push(WasmVal::I32(i32::from(lhs == rhs)));
                    pc += 1;
                }
                Instr::I32Ne => {
                    let rhs = self.pop_i32()?;
                    let lhs = self.pop_i32()?;
                    self.value_stack.push(WasmVal::I32(i32::from(lhs != rhs)));
                    pc += 1;
                }
                Instr::I32LtS => {
                    let rhs = self.pop_i32()?;
                    let lhs = self.pop_i32()?;
                    self.value_stack.push(WasmVal::I32(i32::from(lhs < rhs)));
                    pc += 1;
                }
                Instr::I32LtU => {
                    let rhs = self.pop_i32()? as u32;
                    let lhs = self.pop_i32()? as u32;
                    self.value_stack.push(WasmVal::I32(i32::from(lhs < rhs)));
                    pc += 1;
                }
                Instr::I32GtS => {
                    let rhs = self.pop_i32()?;
                    let lhs = self.pop_i32()?;
                    self.value_stack.push(WasmVal::I32(i32::from(lhs > rhs)));
                    pc += 1;
                }
                Instr::I32GtU => {
                    let rhs = self.pop_i32()? as u32;
                    let lhs = self.pop_i32()? as u32;
                    self.value_stack.push(WasmVal::I32(i32::from(lhs > rhs)));
                    pc += 1;
                }
                Instr::I32LeS => {
                    let rhs = self.pop_i32()?;
                    let lhs = self.pop_i32()?;
                    self.value_stack.push(WasmVal::I32(i32::from(lhs <= rhs)));
                    pc += 1;
                }
                Instr::I32LeU => {
                    let rhs = self.pop_i32()? as u32;
                    let lhs = self.pop_i32()? as u32;
                    self.value_stack.push(WasmVal::I32(i32::from(lhs <= rhs)));
                    pc += 1;
                }
                Instr::I32GeS => {
                    let rhs = self.pop_i32()?;
                    let lhs = self.pop_i32()?;
                    self.value_stack.push(WasmVal::I32(i32::from(lhs >= rhs)));
                    pc += 1;
                }
                Instr::I32GeU => {
                    let rhs = self.pop_i32()? as u32;
                    let lhs = self.pop_i32()? as u32;
                    self.value_stack.push(WasmVal::I32(i32::from(lhs >= rhs)));
                    pc += 1;
                }
                Instr::I32Clz => {
                    let a = self.pop_i32()?;
                    self.value_stack
                        .push(WasmVal::I32(a.leading_zeros() as i32));
                    pc += 1;
                }
                Instr::I32Ctz => {
                    let a = self.pop_i32()?;
                    self.value_stack
                        .push(WasmVal::I32(a.trailing_zeros() as i32));
                    pc += 1;
                }
                Instr::I32Popcnt => {
                    let a = self.pop_i32()?;
                    self.value_stack.push(WasmVal::I32(a.count_ones() as i32));
                    pc += 1;
                }
                Instr::I32Add => {
                    let rhs = self.pop_i32()?;
                    let lhs = self.pop_i32()?;
                    self.value_stack.push(WasmVal::I32(lhs.wrapping_add(rhs)));
                    pc += 1;
                }
                Instr::I32Sub => {
                    let rhs = self.pop_i32()?;
                    let lhs = self.pop_i32()?;
                    self.value_stack.push(WasmVal::I32(lhs.wrapping_sub(rhs)));
                    pc += 1;
                }
                Instr::I32Mul => {
                    let rhs = self.pop_i32()?;
                    let lhs = self.pop_i32()?;
                    self.value_stack.push(WasmVal::I32(lhs.wrapping_mul(rhs)));
                    pc += 1;
                }
                Instr::I32DivS => {
                    let rhs = self.pop_i32()?;
                    let lhs = self.pop_i32()?;
                    if rhs == 0 {
                        return Err(DriftError::WasmTrap("integer divide by zero".to_string()));
                    }
                    let q = lhs.checked_div(rhs).ok_or_else(|| {
                        DriftError::WasmTrap("integer overflow in i32.div_s".to_string())
                    })?;
                    self.value_stack.push(WasmVal::I32(q));
                    pc += 1;
                }
                Instr::I32DivU => {
                    let rhs = self.pop_i32()? as u32;
                    let lhs = self.pop_i32()? as u32;
                    if rhs == 0 {
                        return Err(DriftError::WasmTrap("integer divide by zero".to_string()));
                    }
                    self.value_stack.push(WasmVal::I32((lhs / rhs) as i32));
                    pc += 1;
                }
                Instr::I32RemS => {
                    let rhs = self.pop_i32()?;
                    let lhs = self.pop_i32()?;
                    if rhs == 0 {
                        return Err(DriftError::WasmTrap("integer divide by zero".to_string()));
                    }
                    let rem = if lhs == i32::MIN && rhs == -1 {
                        0
                    } else {
                        lhs.wrapping_rem(rhs)
                    };
                    self.value_stack.push(WasmVal::I32(rem));
                    pc += 1;
                }
                Instr::I32RemU => {
                    let rhs = self.pop_i32()? as u32;
                    let lhs = self.pop_i32()? as u32;
                    if rhs == 0 {
                        return Err(DriftError::WasmTrap("integer divide by zero".to_string()));
                    }
                    self.value_stack.push(WasmVal::I32((lhs % rhs) as i32));
                    pc += 1;
                }
                Instr::I32And => {
                    let rhs = self.pop_i32()?;
                    let lhs = self.pop_i32()?;
                    self.value_stack.push(WasmVal::I32(lhs & rhs));
                    pc += 1;
                }
                Instr::I32Or => {
                    let rhs = self.pop_i32()?;
                    let lhs = self.pop_i32()?;
                    self.value_stack.push(WasmVal::I32(lhs | rhs));
                    pc += 1;
                }
                Instr::I32Xor => {
                    let rhs = self.pop_i32()?;
                    let lhs = self.pop_i32()?;
                    self.value_stack.push(WasmVal::I32(lhs ^ rhs));
                    pc += 1;
                }
                Instr::I32Shl => {
                    let rhs = (self.pop_i32()? as u32) & 31;
                    let lhs = self.pop_i32()?;
                    self.value_stack.push(WasmVal::I32(lhs.wrapping_shl(rhs)));
                    pc += 1;
                }
                Instr::I32ShrS => {
                    let rhs = (self.pop_i32()? as u32) & 31;
                    let lhs = self.pop_i32()?;
                    self.value_stack.push(WasmVal::I32(lhs.wrapping_shr(rhs)));
                    pc += 1;
                }
                Instr::I32ShrU => {
                    let rhs = (self.pop_i32()? as u32) & 31;
                    let lhs = self.pop_i32()? as u32;
                    self.value_stack
                        .push(WasmVal::I32(lhs.wrapping_shr(rhs) as i32));
                    pc += 1;
                }
                Instr::I32Rotl => {
                    let rhs = (self.pop_i32()? as u32) & 31;
                    let lhs = self.pop_i32()? as u32;
                    self.value_stack
                        .push(WasmVal::I32(lhs.rotate_left(rhs) as i32));
                    pc += 1;
                }
                Instr::I32Rotr => {
                    let rhs = (self.pop_i32()? as u32) & 31;
                    let lhs = self.pop_i32()? as u32;
                    self.value_stack
                        .push(WasmVal::I32(lhs.rotate_right(rhs) as i32));
                    pc += 1;
                }
            }
        }

        Ok(())
    }
}

// ===========================================================================
// LEB128 & Section Encoding Helpers
// ===========================================================================

fn append_section(out: &mut Vec<u8>, section_id: u8, payload: &[u8]) {
    out.push(section_id);
    encode_u32_leb128(payload.len() as u32, out);
    out.extend_from_slice(payload);
}

fn encode_u32_leb128(mut val: u32, out: &mut Vec<u8>) {
    loop {
        let mut byte = (val & 0x7F) as u8;
        val >>= 7;
        if val != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if val == 0 {
            break;
        }
    }
}

fn encode_i32_leb128(mut val: i32, out: &mut Vec<u8>) {
    loop {
        let byte = (val as u8) & 0x7F;
        val >>= 7;
        let done = (val == 0 && (byte & 0x40) == 0) || (val == -1 && (byte & 0x40) != 0);
        if done {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}
