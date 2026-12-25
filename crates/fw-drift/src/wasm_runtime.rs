#![forbid(unsafe_code)]
//! Fuel-metered, memory-capped `wasmtime` 49 + `wasmtime-wasi` Preview 1 check runtime
//! and OCI Image Layout v1.0 extension packager/loader (`product-plan.md §3.7`).
//!
//! Guarantees 100% hermetic execution:
//! - `#![forbid(unsafe_code)]` across the entire runtime and binary section verifier,
//! - Enforces `verify_wasm_extension_bytes(manifest, wasm_bytes)` SHA-256 + capability policy before compilation,
//! - Rejects any raw check module containing an Import Section (`section_id == 2`) or Start Section (`section_id == 8`),
//! - Caps linear memory via `MemoryType` inspection + [`wasmtime::StoreLimitsBuilder`] (`MAX_WASM_MEMORY_PAGES` = `16` pages = `1 MiB`),
//! - Caps Wasm execution stack at `256 KiB` (`Config::max_wasm_stack`),
//! - Meters Cranelift-executed instructions via `Config::consume_fuel(true)` against `max_fuel`,
//! - Provides `execute_wasi_check_module` for `wasm32-wasip1` modules over in-memory stdio pipes with zero host mounts, sockets, or env vars.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use fw_protocol::sha256_hex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use wasmtime::{
    Config, Engine, ExternType, Linker, Module, Store, StoreLimits, StoreLimitsBuilder, Trap,
};
use wasmtime_wasi::p1::{self, WasiP1Ctx};
use wasmtime_wasi::p2::pipe::{MemoryInputPipe, MemoryOutputPipe};
use wasmtime_wasi::{I32Exit, WasiCtxBuilder};

use crate::policy::{verify_wasm_extension_bytes, WasmExtensionManifest, WASM_MAGIC_BYTES};
use crate::DriftError;

/// WebAssembly 1.0 binary format version bytes (`[0x01, 0x00, 0x00, 0x00]`).
pub const WASM_VERSION_1_BYTES: [u8; 4] = [0x01, 0x00, 0x00, 0x00];

/// WebAssembly page size in bytes (`64 KiB`).
pub const WASM_PAGE_BYTES: usize = 65_536;

/// Maximum permitted linear memory pages per hermetic zero-import check instance (`16` pages = `1 MiB`).
pub const MAX_WASM_MEMORY_PAGES: u32 = 16;

/// Maximum permitted linear memory pages per WASI Preview 1 check instance (`64` pages = `4 MiB`).
pub const MAX_WASI_MEMORY_PAGES: u32 = 64;

/// Maximum permitted Wasm call-stack depth constant retained for compatibility.
pub const MAX_WASM_CALL_DEPTH: usize = 64;

/// Maximum Wasm execution stack size in bytes (`256 KiB`).
pub const MAX_WASM_STACK_BYTES: usize = 256 * 1024;

/// Default byte offset in linear memory where `json_input` is placed when `alloc` is not exported.
pub const DEFAULT_WASM_INPUT_OFFSET: usize = 1024;

/// Recommended default fuel budget for policy check invocations (`250_000` instructions).
pub const DEFAULT_WASM_MAX_FUEL: u64 = 250_000;

/// Interval at which the Wasm epoch interruption watchdog increments engine epochs (`25 ms`).
pub const DEFAULT_WASM_EPOCH_TICK_MS: u64 = 25;

/// Default wall-clock execution deadline for Wasm / WASI policy checks (`5_000 ms`).
pub const DEFAULT_WASM_TIMEOUT_MS: u64 = 5_000;

/// Maximum tables permitted per Wasm / WASI store instance.
pub const MAX_WASM_TABLES: usize = 4;

/// Maximum table elements permitted per Wasm / WASI store instance.
pub const MAX_WASM_TABLE_ELEMENTS: usize = 4096;

/// Maximum bytes captured from WASI `stdout` / `stderr` memory pipes (`256 KiB`).
const MAX_WASI_STDIO_BYTES: usize = 256 * 1024;

/// Internal synthetic export name injected after digest verification only when a module
/// declares a linear memory in Section 5 without exporting it in Section 7.
const INTERNAL_MEMORY_EXPORT_NAME: &str = "__forgeway_internal_memory";

pub(crate) const OCI_IMAGE_LAYOUT_VERSION: &str = "1.0.0";
pub(crate) const OCI_INDEX_MEDIA_TYPE: &str = "application/vnd.oci.image.index.v1+json";
pub(crate) const OCI_MANIFEST_MEDIA_TYPE: &str = "application/vnd.oci.image.manifest.v1+json";
pub(crate) const OCI_WASM_CONFIG_MEDIA_TYPE: &str = "application/vnd.forgeway.wasm.config.v1+json";
pub(crate) const OCI_WASM_LAYER_MEDIA_TYPE: &str = "application/vnd.wasm.content.layer.v1+wasm";
pub(crate) const OCI_WASM_ARTIFACT_TYPE: &str = "application/vnd.forgeway.wasm.check.v1";

/// Deterministic execution result returned by [`execute_wasm_check`] and [`execute_wasi_check_module`].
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

// ===========================================================================
// Public Entrypoint 1: Hermetic Zero-Import Wasm Check Execution (wasmtime)
// ===========================================================================

/// Validates `manifest` + `wasm_bytes`, compiles and instantiates the module via [`wasmtime`]
/// in a zero-import sandbox, writes `json_input` into linear memory, and invokes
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
    execute_wasm_check_with_timeout(
        manifest,
        wasm_bytes,
        json_input,
        max_fuel,
        Duration::from_millis(DEFAULT_WASM_TIMEOUT_MS),
    )
}

/// Same as [`execute_wasm_check`], with an explicit wall-clock epoch interruption deadline.
pub fn execute_wasm_check_with_timeout(
    manifest: &WasmExtensionManifest,
    wasm_bytes: &[u8],
    json_input: &[u8],
    max_fuel: u64,
    timeout: Duration,
) -> Result<WasmCheckOutcome, DriftError> {
    verify_wasm_extension_bytes(manifest, wasm_bytes)?;

    let scan = inspect_wasm_sections(&manifest.name, wasm_bytes, false)?;

    let instrumented_storage: Option<Vec<u8>> =
        if scan.has_declared_memory && scan.exported_memory_name.is_none() {
            Some(inject_internal_memory_export(wasm_bytes)?)
        } else {
            None
        };
    let module_bytes = instrumented_storage.as_deref().unwrap_or(wasm_bytes);

    let engine = build_sandboxed_engine()?;
    let module =
        Module::new(&engine, module_bytes).map_err(|e| DriftError::WasmDecode(e.to_string()))?;

    if module.imports().len() != 0 {
        return Err(DriftError::WasmDecode(
            "hermetic Wasm check module must not declare any imports".to_string(),
        ));
    }

    for export in module.exports() {
        if let ExternType::Memory(mem_ty) = export.ty() {
            if mem_ty.minimum() > u64::from(MAX_WASM_MEMORY_PAGES) {
                return Err(DriftError::WasmTrap(format!(
                    "initial memory {} pages exceeds sandbox cap of {MAX_WASM_MEMORY_PAGES} pages",
                    mem_ty.minimum()
                )));
            }
            if let Some(max_p) = mem_ty.maximum() {
                if max_p > u64::from(MAX_WASM_MEMORY_PAGES) {
                    return Err(DriftError::WasmTrap(format!(
                        "declared max memory {max_p} pages exceeds sandbox cap of {MAX_WASM_MEMORY_PAGES} pages"
                    )));
                }
            }
        }
    }

    let limits = StoreLimitsBuilder::new()
        .memory_size((MAX_WASM_MEMORY_PAGES as usize) * WASM_PAGE_BYTES)
        .memories(1)
        .tables(MAX_WASM_TABLES)
        .table_elements(MAX_WASM_TABLE_ELEMENTS)
        .instances(1)
        .build();

    let mut store = Store::new(&engine, limits);
    store.limiter(|lim| lim);
    store
        .set_fuel(max_fuel)
        .map_err(|e| DriftError::WasmTrap(format!("failed to configure Wasm fuel budget: {e}")))?;

    let (tick_interval, deadline_ticks) = epoch_budget_for_timeout(timeout);
    store.set_epoch_deadline(deadline_ticks);
    store.epoch_deadline_trap();
    let _watchdog = EpochWatchdog::start(engine.clone(), tick_interval)?;

    let linker: Linker<StoreLimits> = Linker::new(&engine);
    let instance = linker
        .instantiate(&mut store, &module)
        .map_err(map_wasmtime_error)?;

    let input_len = i32::try_from(json_input.len())
        .map_err(|_| DriftError::WasmTrap("json_input exceeds i32 length".to_string()))?;

    let input_ptr: usize = if instance.get_func(&mut store, "alloc").is_some() {
        let alloc_fn = instance
            .get_typed_func::<i32, i32>(&mut store, "alloc")
            .map_err(|e| {
                DriftError::WasmDecode(format!(
                    "exported `alloc` must have signature `(i32) -> i32`: {e}"
                ))
            })?;
        let raw_ptr = alloc_fn
            .call(&mut store, input_len)
            .map_err(map_wasmtime_error)?;
        if raw_ptr < 0 {
            return Err(DriftError::WasmTrap(format!(
                "exported `alloc` returned negative pointer {raw_ptr}"
            )));
        }
        raw_ptr as usize
    } else {
        DEFAULT_WASM_INPUT_OFFSET
    };

    let mem_export_name = scan
        .exported_memory_name
        .as_deref()
        .unwrap_or(INTERNAL_MEMORY_EXPORT_NAME);
    let memory = instance
        .get_memory(&mut store, mem_export_name)
        .ok_or_else(|| DriftError::WasmTrap("module does not declare linear memory".to_string()))?;

    let end = input_ptr
        .checked_add(json_input.len())
        .ok_or_else(|| DriftError::WasmTrap("input slice offset overflow".to_string()))?;
    let current_bytes = memory.data_size(&store);
    if end > current_bytes {
        let needed_pages = end.div_ceil(WASM_PAGE_BYTES) as u64;
        if needed_pages > u64::from(MAX_WASM_MEMORY_PAGES) {
            return Err(DriftError::WasmTrap(format!(
                "input requires {needed_pages} memory pages, exceeding cap of {MAX_WASM_MEMORY_PAGES} pages"
            )));
        }
        let current_pages = memory.size(&store);
        let delta_pages = needed_pages.saturating_sub(current_pages);
        memory.grow(&mut store, delta_pages).map_err(|_| {
            DriftError::WasmTrap(format!(
                "failed to grow linear memory to {needed_pages} pages for json_input"
            ))
        })?;
    }

    memory
        .write(&mut store, input_ptr, json_input)
        .map_err(|_| DriftError::WasmTrap("out of bounds memory access".to_string()))?;

    let ptr_i32 = i32::try_from(input_ptr)
        .map_err(|_| DriftError::WasmTrap("input pointer overflows i32".to_string()))?;
    let check_fn = instance
        .get_typed_func::<(i32, i32), i32>(&mut store, "check")
        .map_err(|e| {
            DriftError::WasmDecode(format!(
                "module missing valid exported `check(i32, i32) -> i32`: {e}"
            ))
        })?;

    let return_code = check_fn
        .call(&mut store, (ptr_i32, input_len))
        .map_err(map_wasmtime_error)?;

    let remaining_fuel = store.get_fuel().unwrap_or(0);
    let fuel_consumed = max_fuel.saturating_sub(remaining_fuel);

    Ok(WasmCheckOutcome {
        extension_name: manifest.name.clone(),
        passed: return_code == 1,
        return_code,
        fuel_consumed,
    })
}

// ===========================================================================
// Public Entrypoint 2: WASI Preview 1 Sandboxed Check Runner (wasmtime-wasi)
// ===========================================================================

struct WasiCheckStoreState {
    wasi: WasiP1Ctx,
    limits: StoreLimits,
}

/// Validates `manifest` + `wasm_bytes` and executes a `wasm32-wasip1` check module
/// inside `wasmtime` + `wasmtime_wasi::p1` with:
/// - `MemoryInputPipe` feeding `json_input` to `stdin`,
/// - `MemoryOutputPipe` capturing `stdout` and `stderr`,
/// - ZERO preopened host directories, ZERO network sockets, and ZERO inherited host env vars,
/// - `consume_fuel(true)` instruction metering and bounded linear memory (`MAX_WASI_MEMORY_PAGES`).
///
/// Verdict rules (fail-closed):
/// - Requires BOTH `exit_code == 0` AND explicit valid JSON object on `stdout`
///   containing boolean `"passed": true`.
/// - Non-zero exit codes, empty stdout, non-JSON stdout, or truncated stdout ALWAYS
///   yield `passed == false`.
pub fn execute_wasi_check_module(
    manifest: &WasmExtensionManifest,
    wasm_bytes: &[u8],
    json_input: &[u8],
    max_fuel: u64,
) -> Result<WasmCheckOutcome, DriftError> {
    execute_wasi_check_module_with_timeout(
        manifest,
        wasm_bytes,
        json_input,
        max_fuel,
        Duration::from_millis(DEFAULT_WASM_TIMEOUT_MS),
    )
}

/// Same as [`execute_wasi_check_module`], with an explicit wall-clock deadline that
/// interrupts both CPU loops (via Wasmtime epoch interruption) and host-blocking WASI calls
/// such as `poll_oneoff` (via Tokio timeout cancellation).
pub fn execute_wasi_check_module_with_timeout(
    manifest: &WasmExtensionManifest,
    wasm_bytes: &[u8],
    json_input: &[u8],
    max_fuel: u64,
    timeout: Duration,
) -> Result<WasmCheckOutcome, DriftError> {
    verify_wasm_extension_bytes(manifest, wasm_bytes)?;
    let _ = inspect_wasm_sections(&manifest.name, wasm_bytes, true)?;

    // Run on a clean scoped OS thread when called from inside an active Tokio runtime so
    // our isolated single-threaded WASI runtime never collides with a caller runtime.
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    execute_wasi_check_module_sync(
                        manifest, wasm_bytes, json_input, max_fuel, timeout,
                    )
                })
                .join()
                .map_err(|_| {
                    DriftError::WasmTrap(
                        "WASI check worker thread panicked unexpectedly".to_string(),
                    )
                })?
        })
    } else {
        execute_wasi_check_module_sync(manifest, wasm_bytes, json_input, max_fuel, timeout)
    }
}

fn execute_wasi_check_module_sync(
    manifest: &WasmExtensionManifest,
    wasm_bytes: &[u8],
    json_input: &[u8],
    max_fuel: u64,
    timeout: Duration,
) -> Result<WasmCheckOutcome, DriftError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .map_err(|e| DriftError::WasmTrap(format!("failed to initialize WASI runtime: {e}")))?;

    rt.block_on(execute_wasi_check_module_async(
        manifest, wasm_bytes, json_input, max_fuel, timeout,
    ))
}

async fn execute_wasi_check_module_async(
    manifest: &WasmExtensionManifest,
    wasm_bytes: &[u8],
    json_input: &[u8],
    max_fuel: u64,
    timeout: Duration,
) -> Result<WasmCheckOutcome, DriftError> {
    let engine = build_sandboxed_engine()?;
    let module =
        Module::new(&engine, wasm_bytes).map_err(|e| DriftError::WasmDecode(e.to_string()))?;

    for imp in module.imports() {
        if imp.module() != "wasi_snapshot_preview1" {
            return Err(DriftError::WasmVerificationFailed {
                extension: manifest.name.clone(),
                reason: format!(
                    "hermetic WASI sandbox violation: import `{}.{}` is outside `wasi_snapshot_preview1`",
                    imp.module(),
                    imp.name()
                ),
            });
        }
    }

    for export in module.exports() {
        if let ExternType::Memory(mem_ty) = export.ty() {
            if mem_ty.minimum() > u64::from(MAX_WASI_MEMORY_PAGES) {
                return Err(DriftError::WasmTrap(format!(
                    "WASI module initial memory {} pages exceeds sandbox cap of {MAX_WASI_MEMORY_PAGES} pages",
                    mem_ty.minimum()
                )));
            }
        }
    }

    let stdin_pipe = MemoryInputPipe::new(json_input.to_vec());
    let stdout_pipe = MemoryOutputPipe::new(MAX_WASI_STDIO_BYTES);
    let stderr_pipe = MemoryOutputPipe::new(MAX_WASI_STDIO_BYTES);

    // Hermetic WASI context: in-memory pipes ONLY; zero preopened dirs, zero env vars,
    // zero inherited args, and all socket addresses denied by default.
    let mut wasi_builder = WasiCtxBuilder::new();
    wasi_builder
        .stdin(stdin_pipe)
        .stdout(stdout_pipe.clone())
        .stderr(stderr_pipe);
    let wasi_p1 = wasi_builder.build_p1();

    let limits = StoreLimitsBuilder::new()
        .memory_size((MAX_WASI_MEMORY_PAGES as usize) * WASM_PAGE_BYTES)
        .memories(1)
        .tables(MAX_WASM_TABLES)
        .table_elements(MAX_WASM_TABLE_ELEMENTS)
        .instances(1)
        .build();

    let mut store = Store::new(
        &engine,
        WasiCheckStoreState {
            wasi: wasi_p1,
            limits,
        },
    );
    store.limiter(|state| &mut state.limits);
    store
        .set_fuel(max_fuel)
        .map_err(|e| DriftError::WasmTrap(format!("failed to set WASI fuel budget: {e}")))?;

    let (tick_interval, deadline_ticks) = epoch_budget_for_timeout(timeout);
    store.set_epoch_deadline(deadline_ticks);
    store.epoch_deadline_trap();
    let _watchdog = EpochWatchdog::start(engine.clone(), tick_interval)?;

    let mut linker: Linker<WasiCheckStoreState> = Linker::new(&engine);
    p1::add_to_linker_async(&mut linker, |state| &mut state.wasi).map_err(|e| {
        DriftError::WasmDecode(format!("failed to bind WASI Preview 1 linker: {e}"))
    })?;

    let instance = tokio::time::timeout(timeout, linker.instantiate_async(&mut store, &module))
        .await
        .map_err(|_| DriftError::WasmTrap("execution epoch deadline exceeded".to_string()))?
        .map_err(map_wasmtime_error)?;

    let start_fn = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .map_err(|e| {
            DriftError::WasmDecode(format!(
                "WASI module missing valid exported `_start() -> ()` entrypoint: {e}"
            ))
        })?;

    let call_outcome = tokio::time::timeout(timeout, start_fn.call_async(&mut store, ()))
        .await
        .map_err(|_| DriftError::WasmTrap("execution epoch deadline exceeded".to_string()))?;

    let exit_code: i32 = match call_outcome {
        Ok(()) => 0,
        Err(err) => {
            if let Some(exit) = err.downcast_ref::<I32Exit>() {
                exit.0
            } else {
                return Err(map_wasmtime_error(err));
            }
        }
    };

    let remaining_fuel = store.get_fuel().unwrap_or(0);
    let fuel_consumed = max_fuel.saturating_sub(remaining_fuel);

    // Fail-closed verdict evaluation: require BOTH `exit_code == 0` AND an explicit valid
    // JSON object on stdout containing boolean `"passed": true`.
    let stdout_bytes = stdout_pipe.contents();
    let stdout_trimmed = trim_ascii_whitespace(stdout_bytes.as_ref());
    let stdout_verdict: Option<bool> = if stdout_trimmed.is_empty() {
        None
    } else {
        serde_json::from_slice::<Value>(stdout_trimmed)
            .ok()
            .and_then(|val| val.as_object()?.get("passed")?.as_bool())
    };

    let passed = exit_code == 0 && matches!(stdout_verdict, Some(true));

    Ok(WasmCheckOutcome {
        extension_name: manifest.name.clone(),
        passed,
        return_code: exit_code,
        fuel_consumed,
    })
}

fn build_sandboxed_engine() -> Result<Engine, DriftError> {
    let mut config = Config::new();
    config.consume_fuel(true);
    config.epoch_interruption(true);
    config.max_wasm_stack(MAX_WASM_STACK_BYTES);
    Engine::new(&config)
        .map_err(|e| DriftError::WasmDecode(format!("wasmtime engine init error: {e}")))
}

fn epoch_budget_for_timeout(timeout: Duration) -> (Duration, u64) {
    let base_tick = Duration::from_millis(DEFAULT_WASM_EPOCH_TICK_MS);
    let tick = if timeout < base_tick {
        timeout.max(Duration::from_millis(1))
    } else {
        base_tick
    };
    let timeout_ms = timeout.as_millis().max(1);
    let tick_ms = tick.as_millis().max(1);
    let ticks = timeout_ms.div_ceil(tick_ms).clamp(1, u64::MAX as u128) as u64;
    (tick, ticks)
}

struct EpochWatchdog {
    stop_tx: Option<mpsc::Sender<()>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl EpochWatchdog {
    fn start(engine: Engine, tick_interval: Duration) -> Result<Self, DriftError> {
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let handle = thread::Builder::new()
            .name("fw-wasm-epoch-watchdog".to_string())
            .spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) = stop_rx.recv_timeout(tick_interval)
                {
                    engine.increment_epoch();
                }
            })
            .map_err(|e| {
                DriftError::WasmTrap(format!("failed to spawn Wasm epoch watchdog: {e}"))
            })?;
        Ok(Self {
            stop_tx: Some(stop_tx),
            handle: Some(handle),
        })
    }
}

impl Drop for EpochWatchdog {
    fn drop(&mut self) {
        drop(self.stop_tx.take());
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn map_wasmtime_error(err: wasmtime::Error) -> DriftError {
    if let Some(trap) = err.downcast_ref::<Trap>() {
        return match *trap {
            Trap::OutOfFuel => DriftError::WasmTrap("fuel exhausted".to_string()),
            Trap::Interrupt => {
                DriftError::WasmTrap("execution epoch deadline exceeded".to_string())
            }
            Trap::StackOverflow => DriftError::WasmTrap(format!(
                "call stack exhausted (max stack {MAX_WASM_STACK_BYTES} bytes)"
            )),
            Trap::MemoryOutOfBounds => {
                DriftError::WasmTrap("out of bounds memory access".to_string())
            }
            Trap::IntegerDivisionByZero => {
                DriftError::WasmTrap("integer divide by zero".to_string())
            }
            Trap::IntegerOverflow => DriftError::WasmTrap("integer overflow".to_string()),
            Trap::UnreachableCodeReached => {
                DriftError::WasmTrap("unreachable executed".to_string())
            }
            other => DriftError::WasmTrap(other.to_string()),
        };
    }
    DriftError::WasmTrap(err.to_string())
}

fn trim_ascii_whitespace(mut bytes: &[u8]) -> &[u8] {
    while let Some((first, rest)) = bytes.split_first() {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    while let Some((last, rest)) = bytes.split_last() {
        if last.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

// ===========================================================================
// Pre-Compilation Wasm Binary Section Scanner & Memory Export Helper
// ===========================================================================

struct SectionScanSummary {
    has_declared_memory: bool,
    exported_memory_name: Option<String>,
}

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

    fn read_s33_leb128(&mut self) -> Result<i64, DriftError> {
        let mut result = 0i64;
        let mut shift = 0u32;
        for _ in 0..5 {
            let byte = self.read_u8()?;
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
            "unterminated s33 LEB128 integer".to_string(),
        ))
    }

    fn read_name(&mut self) -> Result<String, DriftError> {
        let len = self.read_u32_leb128()? as usize;
        let raw = self.read_bytes(len)?;
        std::str::from_utf8(raw)
            .map(ToOwned::to_owned)
            .map_err(|e| DriftError::WasmDecode(format!("invalid UTF-8 name in Wasm binary: {e}")))
    }
}

fn skip_limits(sec: &mut ByteReader<'_>) -> Result<(u32, Option<u32>), DriftError> {
    let flags = sec.read_u8()?;
    let min_val = sec.read_u32_leb128()?;
    let max_val = if (flags & 0x01) != 0 {
        Some(sec.read_u32_leb128()?)
    } else {
        None
    };
    Ok((min_val, max_val))
}

fn inspect_wasm_sections(
    ext_name: &str,
    wasm_bytes: &[u8],
    allow_wasip1_imports: bool,
) -> Result<SectionScanSummary, DriftError> {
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
    let mut has_declared_memory = false;
    let mut exported_memory_name: Option<String> = None;
    let max_allowed_pages = if allow_wasip1_imports {
        MAX_WASI_MEMORY_PAGES
    } else {
        MAX_WASM_MEMORY_PAGES
    };

    while !reader.is_empty() {
        let section_id = reader.read_u8()?;
        let payload_len = reader.read_u32_leb128()? as usize;
        let payload = reader.read_bytes(payload_len)?;

        match section_id {
            2 => {
                if !allow_wasip1_imports {
                    return Err(DriftError::WasmVerificationFailed {
                        extension: ext_name.to_string(),
                        reason:
                            "hermetic sandbox violation: WebAssembly Import section (id=2) is forbidden"
                                .to_string(),
                    });
                }
                let mut sec = ByteReader::new(payload);
                let count = sec.read_u32_leb128()? as usize;
                for _ in 0..count {
                    let module_name = sec.read_name()?;
                    let field_name = sec.read_name()?;
                    if module_name != "wasi_snapshot_preview1" {
                        return Err(DriftError::WasmVerificationFailed {
                            extension: ext_name.to_string(),
                            reason: format!(
                                "hermetic WASI sandbox violation: forbidden import `{module_name}.{field_name}`"
                            ),
                        });
                    }
                    let desc_kind = sec.read_u8()?;
                    match desc_kind {
                        0x00 => {
                            let _type_idx = sec.read_u32_leb128()?;
                        }
                        0x01 => {
                            let _reftype = sec.read_u8()?;
                            let _ = skip_limits(&mut sec)?;
                        }
                        0x02 => {
                            let _ = skip_limits(&mut sec)?;
                        }
                        0x03 => {
                            let _valtype = sec.read_u8()?;
                            let _mutability = sec.read_u8()?;
                        }
                        0x04 => {
                            let _attr = sec.read_u8()?;
                            let _type_idx = sec.read_u32_leb128()?;
                        }
                        other => {
                            return Err(DriftError::WasmDecode(format!(
                                "unknown Wasm import descriptor kind 0x{other:02x}"
                            )));
                        }
                    }
                }
            }
            5 => {
                let mut sec = ByteReader::new(payload);
                let count = sec.read_u32_leb128()?;
                if count > 1 {
                    return Err(DriftError::WasmDecode(
                        "Wasm 1.0 allows at most 1 linear memory".to_string(),
                    ));
                }
                if count == 1 {
                    let (init_pages, declared_max) = skip_limits(&mut sec)?;
                    if let Some(m) = declared_max {
                        if init_pages > m {
                            return Err(DriftError::WasmDecode(
                                "memory initial pages exceed declared maximum pages".to_string(),
                            ));
                        }
                        if !allow_wasip1_imports && m > max_allowed_pages {
                            return Err(DriftError::WasmTrap(format!(
                                "declared maximum memory {m} pages exceeds sandbox cap of {max_allowed_pages} pages"
                            )));
                        }
                    }
                    if init_pages > max_allowed_pages {
                        return Err(DriftError::WasmTrap(format!(
                            "initial memory {init_pages} pages exceeds sandbox cap of {max_allowed_pages} pages"
                        )));
                    }
                    has_declared_memory = true;
                }
            }
            7 => {
                let mut sec = ByteReader::new(payload);
                let count = sec.read_u32_leb128()? as usize;
                for _ in 0..count {
                    let name = sec.read_name()?;
                    let kind = sec.read_u8()?;
                    let idx = sec.read_u32_leb128()?;
                    if kind == 0x02 && idx == 0 && exported_memory_name.is_none() {
                        exported_memory_name = Some(name);
                    }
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
            1 => {
                // Quick sanity check on Type section header so malformed types surface as WasmDecode.
                let mut sec = ByteReader::new(payload);
                let count = sec.read_u32_leb128()? as usize;
                for _ in 0..count {
                    let form = sec.read_u8()?;
                    if form == 0x60 {
                        let params = sec.read_u32_leb128()? as usize;
                        for _ in 0..params {
                            skip_valtype(&mut sec)?;
                        }
                        let results = sec.read_u32_leb128()? as usize;
                        for _ in 0..results {
                            skip_valtype(&mut sec)?;
                        }
                    } else {
                        break;
                    }
                }
            }
            _ => {}
        }
    }

    Ok(SectionScanSummary {
        has_declared_memory,
        exported_memory_name,
    })
}

fn skip_valtype(sec: &mut ByteReader<'_>) -> Result<(), DriftError> {
    let b = sec.read_u8()?;
    if matches!(b, 0x63 | 0x64) {
        let _ = sec.read_s33_leb128()?;
    }
    Ok(())
}

/// Appends `(INTERNAL_MEMORY_EXPORT_NAME, memory 0)` to Section 7 (or inserts Section 7
/// in canonical order after Section 6) so `wasmtime::Instance::get_memory` can access
/// internal linear memory 0 without `unsafe` code when a module omits a `"memory"` export.
fn inject_internal_memory_export(wasm_bytes: &[u8]) -> Result<Vec<u8>, DriftError> {
    let mut out = Vec::with_capacity(wasm_bytes.len() + 40);
    out.extend_from_slice(&wasm_bytes[..8]);

    let mut reader = ByteReader::new(&wasm_bytes[8..]);
    let mut injected = false;

    while !reader.is_empty() {
        let section_id = reader.read_u8()?;
        let payload_len = reader.read_u32_leb128()? as usize;
        let payload = reader.read_bytes(payload_len)?;

        if section_id == 7 {
            let mut sec = ByteReader::new(payload);
            let old_count = sec.read_u32_leb128()?;
            let rest = &payload[sec.pos..];

            let mut new_payload = Vec::with_capacity(payload.len() + 36);
            encode_u32_leb128(old_count + 1, &mut new_payload);
            new_payload.extend_from_slice(rest);
            encode_u32_leb128(INTERNAL_MEMORY_EXPORT_NAME.len() as u32, &mut new_payload);
            new_payload.extend_from_slice(INTERNAL_MEMORY_EXPORT_NAME.as_bytes());
            new_payload.push(0x02); // memory export
            encode_u32_leb128(0, &mut new_payload);
            append_section(&mut out, 7, &new_payload);
            injected = true;
            continue;
        }

        if !injected && section_id > 7 {
            let mut export_payload = Vec::with_capacity(36);
            encode_u32_leb128(1, &mut export_payload);
            encode_u32_leb128(
                INTERNAL_MEMORY_EXPORT_NAME.len() as u32,
                &mut export_payload,
            );
            export_payload.extend_from_slice(INTERNAL_MEMORY_EXPORT_NAME.as_bytes());
            export_payload.push(0x02);
            encode_u32_leb128(0, &mut export_payload);
            append_section(&mut out, 7, &export_payload);
            injected = true;
        }

        append_section(&mut out, section_id, payload);
    }

    if !injected {
        let mut export_payload = Vec::with_capacity(36);
        encode_u32_leb128(1, &mut export_payload);
        encode_u32_leb128(
            INTERNAL_MEMORY_EXPORT_NAME.len() as u32,
            &mut export_payload,
        );
        export_payload.extend_from_slice(INTERNAL_MEMORY_EXPORT_NAME.as_bytes());
        export_payload.push(0x02);
        encode_u32_leb128(0, &mut export_payload);
        append_section(&mut out, 7, &export_payload);
    }

    Ok(out)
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
            "io.forgeway.extension.name": manifest.name,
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
                    "io.forgeway.extension.name": manifest.name,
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
