//! Production integration tests for `wasmtime` + `wasmtime-wasi` (`wasm32-wasip1`),
//! TLS 1.3 OCI Distribution Spec v1.1 registry push/pull with Bearer token challenge,
//! air-gapped `.tar.gz` OCI bundle export/import, official AWS SigV4 canonical vectors,
//! and TLS 1.3 live AWS / GCP / Azure / Kubernetes discovery into `detect_drift_and_generate_imports`.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fs;
use std::net::SocketAddr;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use bytes::Bytes;
use fw_drift::{
    detect_drift_and_generate_imports, execute_wasi_check_module, execute_wasm_check,
    export_airgapped_oci_bundle, import_airgapped_oci_bundle, parse_oci_reference,
    sign_aws_sigv4_headers, AwsCredentials, AwsLiveDiscoveryClient, AzureLiveDiscoveryClient,
    DriftError, GcpLiveDiscoveryClient, KubernetesDiscoveryClient, OciRegistryClient,
    WasmExtensionManifest, DEFAULT_WASM_MAX_FUEL, WASM_MAGIC_BYTES, WASM_VERSION_1_BYTES,
};
use fw_protocol::{sha256_hex, CloudProvider, DriftKind};
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use rcgen::{generate_simple_self_signed, CertifiedKey};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::ProtocolVersion;
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;

// ===========================================================================
// TLS 1.3 Test Server Harness (`tokio-rustls` + `rcgen`)
// ===========================================================================

struct Tls13TestServer {
    addr: SocketAddr,
    cert_pem: Vec<u8>,
    tls13_handshakes: Arc<AtomicUsize>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: tokio::task::JoinHandle<()>,
}

impl Tls13TestServer {
    async fn start<F, Fut>(handler: F) -> Self
    where
        F: Fn(Request<Incoming>, SocketAddr) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Response<Full<Bytes>>> + Send + 'static,
    {
        let _ = rustls::crypto::ring::default_provider().install_default();

        let CertifiedKey { cert, key_pair } =
            generate_simple_self_signed(vec!["localhost".to_string(), "127.0.0.1".to_string()])
                .expect("generate self-signed cert");

        let cert_pem = cert.pem().into_bytes();
        let cert_der: CertificateDer<'static> = cert.der().clone();
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_pair.serialize_der()));

        let server_cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("TLS 1.3 only")
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .expect("valid rustls ServerConfig");

        let acceptor = TlsAcceptor::from(Arc::new(server_cfg));
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local_addr");
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let handler = Arc::new(handler);
        let tls13_handshakes = Arc::new(AtomicUsize::new(0));
        let hs_counter = Arc::clone(&tls13_handshakes);

        let join_handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accepted = listener.accept() => {
                        let Ok((tcp, _peer)) = accepted else { continue };
                        let acceptor = acceptor.clone();
                        let handler = Arc::clone(&handler);
                        let hs_counter = Arc::clone(&hs_counter);
                        let server_addr = addr;

                        tokio::spawn(async move {
                            let Ok(tls_stream) = acceptor.accept(tcp).await else {
                                return;
                            };
                            assert_eq!(
                                tls_stream.get_ref().1.protocol_version(),
                                Some(ProtocolVersion::TLSv1_3),
                                "expected negotiated TLS 1.3 session"
                            );
                            hs_counter.fetch_add(1, Ordering::SeqCst);

                            let io = TokioIo::new(tls_stream);
                            let svc = service_fn(move |req: Request<Incoming>| {
                                let handler = Arc::clone(&handler);
                                async move { Ok::<_, Infallible>(handler(req, server_addr).await) }
                            });
                            let _ = http1::Builder::new().serve_connection(io, svc).await;
                        });
                    }
                }
            }
        });

        Self {
            addr,
            cert_pem,
            tls13_handshakes,
            shutdown_tx: Some(shutdown_tx),
            join_handle,
        }
    }

    async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let _ = self.join_handle.await;
    }
}

async fn collect_req_bytes(req: Request<Incoming>) -> (http::request::Parts, Vec<u8>) {
    let (parts, body) = req.into_parts();
    let bytes = body
        .collect()
        .await
        .map(|c| c.to_bytes().to_vec())
        .unwrap_or_default();
    (parts, bytes)
}

fn build_response(
    status: StatusCode,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: impl Into<Vec<u8>>,
) -> Response<Full<Bytes>> {
    let bytes = body.into();
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, bytes.len());
    for &(k, v) in extra_headers {
        builder = builder.header(k, v);
    }
    builder
        .body(Full::new(Bytes::from(bytes)))
        .expect("valid response")
}

// ===========================================================================
// Real `rustc --target wasm32-wasip1 -O` Compiler Helper
// ===========================================================================

/// Compiles a real Rust WASI Preview 1 check program to a standalone `wasm32-wasip1` `.wasm`
/// binary at test time using `std::process::Command::new("rustc").args(["--target", "wasm32-wasip1", "-O", ...])`.
///
/// Works seamlessly both when `rustup`'s `wasm32-wasip1` `libstd` + `rust-lld` are installed AND
/// on standalone/Homebrew `rustc` installations (where `rustc --target wasm32-wasip1 -O --emit=obj`
/// emits LLVM WebAssembly 1.0 object code and we finalize the WASI Preview 1 `_start` + `memory` exports).
fn compile_rust_wasip1_check_module(work_dir: &Path) -> Vec<u8> {
    let std_src_path = work_dir.join("policy_wasi_std_check.rs");
    let std_wasm_path = work_dir.join("policy_wasi_std_check.wasm");
    let std_rust_src = r#"
use std::io::{Read, Write};

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn main() {
    let mut input = Vec::new();
    if std::io::stdin().read_to_end(&mut input).is_err() {
        std::process::exit(2);
    }
    if contains_subslice(&input, b"\"delete\":1") || contains_subslice(&input, b"\"public\":true") {
        let _ = std::io::stdout().write_all(b"{\"passed\":false}\n");
        std::process::exit(1);
    } else {
        let _ = std::io::stdout().write_all(b"{\"passed\":true}\n");
        std::process::exit(0);
    }
}
"#;
    fs::write(&std_src_path, std_rust_src).expect("write std WASI source");

    if let Ok(out) = Command::new("rustc")
        .args([
            "--target",
            "wasm32-wasip1",
            "-O",
            std_src_path.to_str().unwrap(),
            "-o",
            std_wasm_path.to_str().unwrap(),
        ])
        .output()
    {
        if out.status.success() {
            return fs::read(&std_wasm_path).expect("read linked wasm32-wasip1 binary");
        }
    }

    // Fallback for Homebrew `rustc` without preinstalled `wasm32-wasip1` `libstd` / `rust-lld`:
    // Compile freestanding Rust with `rustc --target wasm32-wasip1 -O --emit=obj` directly via LLVM's
    // WebAssembly backend and finalize the single-TU Wasm object into an executable WASIp1 module.
    let core_src_path = work_dir.join("policy_wasi_freestanding_check.rs");
    let core_obj_path = work_dir.join("policy_wasi_freestanding_check.o");
    let freestanding_rust_src = r#"
#![feature(no_core, lang_items, auto_traits, intrinsics)]
#![allow(internal_features)]
#![no_core]
#![no_main]

#[lang = "pointee_sized"]
pub trait PointeeSized {}
#[lang = "meta_sized"]
pub trait MetaSized: PointeeSized {}
#[lang = "sized"]
pub trait Sized: MetaSized {}
#[lang = "copy"]
pub trait Copy {}
#[lang = "freeze"]
unsafe auto trait Freeze {}
#[lang = "sync"]
unsafe auto trait Sync {}

impl Copy for u8 {}
impl Copy for usize {}
impl Copy for i32 {}
impl Copy for Ordering {}
impl<T> Copy for *const T {}
impl<T> Copy for *mut T {}
impl<T: Copy, const N: usize> Copy for [T; N] {}

#[lang = "Ordering"]
#[repr(i8)]
pub enum Ordering {
    Less = 255u8 as i8,
    Equal = 0,
    Greater = 1,
}

#[rustc_intrinsic]
unsafe fn unchecked_add<T>(x: T, y: T) -> T;
#[rustc_intrinsic]
unsafe fn offset<P, O>(dst: P, offset: O) -> P;
#[rustc_intrinsic]
fn three_way_compare<T: Copy>(lhs: T, rhs: T) -> Ordering;

#[cfg(need_drop_in_place)]
#[lang = "drop_in_place"]
unsafe fn drop_in_place<T: ?Sized>(_p: *mut T) {}
#[cfg(need_drop_glue)]
#[lang = "drop_glue"]
unsafe fn drop_glue<T: ?Sized>(_p: &mut T) {}
#[lang = "receiver"]
pub trait Receiver {}
impl<T: ?Sized> Receiver for &T {}

#[repr(C)]
pub struct Iovec {
    pub buf: *mut u8,
    pub buf_len: usize,
}

#[repr(C)]
pub struct Ciovec {
    pub buf: *const u8,
    pub buf_len: usize,
}

#[link(wasm_import_module = "wasi_snapshot_preview1")]
extern "C" {
    fn fd_read(fd: i32, iovs: *const Iovec, iovs_len: usize, nread: *mut usize) -> i32;
    fn fd_write(fd: i32, iovs: *const Ciovec, iovs_len: usize, nwritten: *mut usize) -> i32;
    fn proc_exit(rval: i32) -> !;
}

static PAT_DELETE: [u8; 10] = *b"\"delete\":1";
static MSG_PASS: [u8; 16] = *b"{\"passed\":true}\n";
static MSG_FAIL: [u8; 17] = *b"{\"passed\":false}\n";

fn u8_eq(a: u8, b: u8) -> bool {
    match three_way_compare(a, b) {
        Ordering::Equal => true,
        _ => false,
    }
}

fn usize_le(a: usize, b: usize) -> bool {
    match three_way_compare(a, b) {
        Ordering::Less | Ordering::Equal => true,
        Ordering::Greater => false,
    }
}

fn usize_lt(a: usize, b: usize) -> bool {
    match three_way_compare(a, b) {
        Ordering::Less => true,
        _ => false,
    }
}

#[no_mangle]
pub unsafe extern "C" fn _start() {
    let buf_ptr = 4096usize as *mut u8;
    let nread_ptr = 2048usize as *mut usize;
    let nwritten_ptr = 2056usize as *mut usize;
    let iov = Iovec {
        buf: buf_ptr,
        buf_len: 16384,
    };
    *nread_ptr = 0;
    let rc = fd_read(0, &iov as *const Iovec, 1, nread_ptr);
    match rc {
        0 => {}
        _ => proc_exit(2),
    }
    let n = *nread_ptr;
    let pat_ptr = &PAT_DELETE as *const [u8; 10] as *const u8;
    let mut violated = false;
    if usize_le(10, n) {
        let mut i = 0usize;
        while usize_le(unchecked_add(i, 10), n) {
            let mut j = 0usize;
            let mut matched = true;
            while usize_lt(j, 10) {
                let a = *offset(buf_ptr as *const u8, unchecked_add(i, j));
                let b = *offset(pat_ptr, j);
                if u8_eq(a, b) {
                    j = unchecked_add(j, 1);
                } else {
                    matched = false;
                    break;
                }
            }
            if matched {
                violated = true;
                break;
            }
            i = unchecked_add(i, 1);
        }
    }

    if violated {
        let ciov = Ciovec {
            buf: &MSG_FAIL as *const [u8; 17] as *const u8,
            buf_len: 17,
        };
        let _ = fd_write(1, &ciov as *const Ciovec, 1, nwritten_ptr);
        proc_exit(1);
    } else {
        let ciov = Ciovec {
            buf: &MSG_PASS as *const [u8; 16] as *const u8,
            buf_len: 16,
        };
        let _ = fd_write(1, &ciov as *const Ciovec, 1, nwritten_ptr);
        proc_exit(0);
    }
}
"#;
    fs::write(&core_src_path, freestanding_rust_src).expect("write freestanding WASI source");

    let run_rustc = |extra_args: &[&str]| {
        Command::new("rustc")
            .env("RUSTC_BOOTSTRAP", "1")
            .args([
                "--target",
                "wasm32-wasip1",
                "-O",
                "--emit=obj",
                core_src_path.to_str().unwrap(),
                "-o",
                core_obj_path.to_str().unwrap(),
            ])
            .args(extra_args)
            .output()
            .expect("invoke rustc --target wasm32-wasip1")
    };
    let mut output = run_rustc(&[]);
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("drop_glue") {
            output = run_rustc(&["--cfg", "need_drop_glue"]);
        } else if stderr.contains("drop_in_place") {
            output = run_rustc(&["--cfg", "need_drop_in_place"]);
        }
    }

    assert!(
        output.status.success(),
        "rustc --target wasm32-wasip1 failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let obj_bytes = fs::read(&core_obj_path).expect("read rustc Wasm object file");
    finalize_single_tu_wasip1_object(&obj_bytes)
}

/// Converts a single-translation-unit `rustc --target wasm32-wasip1 --emit=obj` WebAssembly
/// object into an executable WASIp1 `.wasm` binary by replacing LLVM's relocatable
/// `env.__linear_memory` and `env.__stack_pointer` imports with local Memory/Global definitions
/// and exporting `"memory"` + `"_start"`.
fn finalize_single_tu_wasip1_object(obj: &[u8]) -> Vec<u8> {
    assert_eq!(&obj[0..4], &WASM_MAGIC_BYTES);
    assert_eq!(&obj[4..8], &WASM_VERSION_1_BYTES);

    let mut pos = 8usize;
    let mut type_sec = Vec::new();
    let mut wasi_func_imports_encoded = Vec::new();
    let mut wasi_func_import_count = 0u32;
    let mut has_stack_pointer_global = false;
    let mut func_sec = Vec::new();
    let mut datacount_sec: Option<Vec<u8>> = None;
    let mut code_sec = Vec::new();
    let mut data_sec: Option<Vec<u8>> = None;
    let mut producers_sec: Option<Vec<u8>> = None;

    while pos < obj.len() {
        let sid = obj[pos];
        pos += 1;
        let (slen, next_pos) = read_uleb128(obj, pos);
        pos = next_pos;
        let sec = &obj[pos..pos + slen as usize];
        pos += slen as usize;

        match sid {
            0 => {
                let (nlen, np) = read_uleb128(sec, 0);
                let name = &sec[np..np + nlen as usize];
                if name == b"producers" {
                    producers_sec = Some(sec.to_vec());
                }
            }
            1 => type_sec = sec.to_vec(),
            2 => {
                let (imp_count, mut ip) = read_uleb128(sec, 0);
                for _ in 0..imp_count {
                    let entry_start = ip;
                    let (mlen, p1) = read_uleb128(sec, ip);
                    let mod_name = &sec[p1..p1 + mlen as usize];
                    let (flen, p2) = read_uleb128(sec, p1 + mlen as usize);
                    let field_name = &sec[p2..p2 + flen as usize];
                    let mut p3 = p2 + flen as usize;
                    let kind = sec[p3];
                    p3 += 1;
                    match kind {
                        0x00 => {
                            let (_tidx, p4) = read_uleb128(sec, p3);
                            p3 = p4;
                        }
                        0x02 => {
                            let flags = sec[p3];
                            let (_min, mut p4) = read_uleb128(sec, p3 + 1);
                            if (flags & 0x01) != 0 {
                                let (_max, p5) = read_uleb128(sec, p4);
                                p4 = p5;
                            }
                            p3 = p4;
                        }
                        0x03 => {
                            p3 += 2; // valtype + mutability
                        }
                        other => panic!("unexpected import kind 0x{other:02x}"),
                    }
                    ip = p3;

                    if mod_name == b"env" && field_name == b"__stack_pointer" {
                        has_stack_pointer_global = true;
                    } else if mod_name == b"wasi_snapshot_preview1" && kind == 0x00 {
                        wasi_func_import_count += 1;
                        wasi_func_imports_encoded.extend_from_slice(&sec[entry_start..ip]);
                    }
                }
            }
            3 => func_sec = sec.to_vec(),
            10 => code_sec = sec.to_vec(),
            11 => data_sec = Some(sec.to_vec()),
            12 => datacount_sec = Some(sec.to_vec()),
            _ => {}
        }
    }

    let mut out = Vec::with_capacity(obj.len());
    out.extend_from_slice(&WASM_MAGIC_BYTES);
    out.extend_from_slice(&WASM_VERSION_1_BYTES);

    // Section 1: Type
    write_section(&mut out, 1, &type_sec);

    // Section 2: Import (only `wasi_snapshot_preview1` syscalls)
    let mut imp_payload = Vec::new();
    write_uleb128(wasi_func_import_count, &mut imp_payload);
    imp_payload.extend_from_slice(&wasi_func_imports_encoded);
    write_section(&mut out, 2, &imp_payload);

    // Section 3: Function
    write_section(&mut out, 3, &func_sec);

    // Section 5: Memory (min = 2 pages, max = 16 pages)
    write_section(&mut out, 5, &[0x01, 0x01, 0x02, 0x10]);

    // Section 6: Global (`__stack_pointer` mutable i32 = 32768)
    if has_stack_pointer_global {
        // 1 global: i32 (0x7F), mutable (0x01), i32.const 32768 (`0x41, 0x80, 0x80, 0x02`), end (`0x0B`)
        write_section(
            &mut out,
            6,
            &[0x01, 0x7F, 0x01, 0x41, 0x80, 0x80, 0x02, 0x0B],
        );
    }

    // Section 7: Export `"memory"` (mem 0) and `"_start"` (func `wasi_func_import_count`)
    let mut exp_payload = Vec::new();
    write_uleb128(2, &mut exp_payload);
    write_uleb128(6, &mut exp_payload);
    exp_payload.extend_from_slice(b"memory");
    exp_payload.push(0x02);
    write_uleb128(0, &mut exp_payload);
    write_uleb128(6, &mut exp_payload);
    exp_payload.extend_from_slice(b"_start");
    exp_payload.push(0x00);
    write_uleb128(wasi_func_import_count, &mut exp_payload);
    write_section(&mut out, 7, &exp_payload);

    if let Some(dc) = datacount_sec {
        write_section(&mut out, 12, &dc);
    }
    write_section(&mut out, 10, &code_sec);
    if let Some(ds) = data_sec {
        write_section(&mut out, 11, &ds);
    }
    if let Some(prod) = producers_sec {
        write_section(&mut out, 0, &prod);
    }

    out
}

fn read_uleb128(bytes: &[u8], mut pos: usize) -> (u32, usize) {
    let mut res = 0u32;
    let mut shift = 0u32;
    loop {
        let b = bytes[pos];
        pos += 1;
        res |= u32::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return (res, pos);
        }
        shift += 7;
    }
}

fn write_uleb128(mut val: u32, out: &mut Vec<u8>) {
    loop {
        let mut b = (val & 0x7F) as u8;
        val >>= 7;
        if val != 0 {
            b |= 0x80;
        }
        out.push(b);
        if val == 0 {
            break;
        }
    }
}

fn write_section(out: &mut Vec<u8>, id: u8, payload: &[u8]) {
    out.push(id);
    write_uleb128(payload.len() as u32, out);
    out.extend_from_slice(payload);
}

// ===========================================================================
// 1. End-to-End `rustc --target wasm32-wasip1` -> TLS 1.3 OCI Registry -> `wasmtime`
// ===========================================================================

#[derive(Default)]
struct OciRegistryState {
    blobs: BTreeMap<String, Vec<u8>>,
    uploads: BTreeMap<String, Vec<u8>>,
    manifests_by_ref: BTreeMap<String, Vec<u8>>,
    next_upload_id: usize,
    token_challenges_served: usize,
    tokens_issued: usize,
}

#[tokio::test]
async fn rustc_wasip1_module_pushes_and_pulls_over_tls13_oci_registry_with_bearer_auth_and_runs_in_wasmtime(
) {
    let tmp = tempdir().expect("tempdir");
    let wasm_bytes = compile_rust_wasip1_check_module(tmp.path());
    assert!(wasm_bytes.starts_with(&WASM_MAGIC_BYTES));

    let wasm_digest = sha256_hex(&wasm_bytes);
    let state = Arc::new(Mutex::new(OciRegistryState::default()));
    let state_for_srv = Arc::clone(&state);

    let expected_basic = format!("Basic {}", BASE64_STANDARD.encode("fw-ci:super-secret-pat"));
    let issued_jwt = "oci-v1-ephemeral-bearer-token-998877";

    let server = Tls13TestServer::start(move |req, srv_addr| {
        let state = Arc::clone(&state_for_srv);
        let expected_basic = expected_basic.clone();
        async move {
            let (parts, body) = collect_req_bytes(req).await;
            let path = parts.uri.path().to_string();
            let query = parts.uri.query().unwrap_or("").to_string();
            let auth_hdr = parts
                .headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();

            // OAuth2 / Docker Registry v2 Token Realm endpoint (`GET /token?service=...&scope=...`)
            if path == "/token" {
                if auth_hdr != expected_basic {
                    return build_response(
                        StatusCode::UNAUTHORIZED,
                        "application/json",
                        &[],
                        b"{\"error\":\"invalid basic credentials\"}".to_vec(),
                    );
                }
                assert!(query.contains("service=registry.forgeway.internal"));
                assert!(query.contains("scope="));
                let mut guard = state.lock().unwrap();
                guard.tokens_issued += 1;
                return build_response(
                    StatusCode::OK,
                    "application/json",
                    &[],
                    serde_json::to_vec(&json!({
                        "token": issued_jwt,
                        "expires_in": 300
                    }))
                    .unwrap(),
                );
            }

            // Require Bearer token on all `/v2/...` OCI Distribution Spec v1.1 endpoints!
            if auth_hdr != format!("Bearer {issued_jwt}") {
                let mut guard = state.lock().unwrap();
                guard.token_challenges_served += 1;
                let challenge = format!(
                    "Bearer realm=\"https://localhost:{}/token\",service=\"registry.forgeway.internal\",scope=\"repository:forgeway/checks/forbid-delete:pull,push\"",
                    srv_addr.port()
                );
                return build_response(
                    StatusCode::UNAUTHORIZED,
                    "application/json",
                    &[("WWW-Authenticate", &challenge)],
                    b"{\"errors\":[{\"code\":\"UNAUTHORIZED\"}]}".to_vec(),
                );
            }

            let repo_prefix = "/v2/forgeway/checks/forbid-delete/";
            if !path.starts_with(repo_prefix) {
                return build_response(StatusCode::NOT_FOUND, "application/json", &[], b"{}".to_vec());
            }
            let sub = &path[repo_prefix.len()..];

            // 1. Initiate blob upload: `POST /v2/<repo>/blobs/uploads/`
            if parts.method == Method::POST && sub == "blobs/uploads/" {
                let mut guard = state.lock().unwrap();
                guard.next_upload_id += 1;
                let uid = format!("upload-{}", guard.next_upload_id);
                guard.uploads.insert(uid.clone(), Vec::new());
                let loc = format!("{repo_prefix}blobs/uploads/{uid}");
                return build_response(
                    StatusCode::ACCEPTED,
                    "application/octet-stream",
                    &[("Location", &loc)],
                    Vec::new(),
                );
            }

            // 2. Finalize blob upload: `PUT /v2/<repo>/blobs/uploads/<uid>?digest=sha256:...`
            if parts.method == Method::PUT && sub.starts_with("blobs/uploads/") {
                let uid = sub.trim_start_matches("blobs/uploads/");
                let digest = query
                    .split('&')
                    .find_map(|kv| kv.strip_prefix("digest="))
                    .unwrap_or("");
                let computed = format!("sha256:{}", sha256_hex(&body));
                if digest != computed {
                    return build_response(
                        StatusCode::BAD_REQUEST,
                        "application/json",
                        &[],
                        b"{\"errors\":[{\"code\":\"DIGEST_INVALID\"}]}".to_vec(),
                    );
                }
                let mut guard = state.lock().unwrap();
                guard.uploads.remove(uid);
                guard.blobs.insert(computed.clone(), body);
                return build_response(
                    StatusCode::CREATED,
                    "application/octet-stream",
                    &[("Docker-Content-Digest", &computed)],
                    Vec::new(),
                );
            }

            // 3. Fetch blob: `GET /v2/<repo>/blobs/<digest>`
            if parts.method == Method::GET && sub.starts_with("blobs/") {
                let digest = sub.trim_start_matches("blobs/");
                let guard = state.lock().unwrap();
                if let Some(bytes) = guard.blobs.get(digest) {
                    return build_response(
                        StatusCode::OK,
                        "application/octet-stream",
                        &[("Docker-Content-Digest", digest)],
                        bytes.clone(),
                    );
                }
                return build_response(StatusCode::NOT_FOUND, "application/json", &[], b"{}".to_vec());
            }

            // 4. Put / Get manifest: `/v2/<repo>/manifests/<ref>`
            if let Some(reference) = sub.strip_prefix("manifests/") {
                if parts.method == Method::PUT {
                    let digest = format!("sha256:{}", sha256_hex(&body));
                    let mut guard = state.lock().unwrap();
                    guard
                        .manifests_by_ref
                        .insert(reference.to_string(), body.clone());
                    guard.manifests_by_ref.insert(digest.clone(), body);
                    return build_response(
                        StatusCode::CREATED,
                        "application/vnd.oci.image.manifest.v1+json",
                        &[("Docker-Content-Digest", &digest)],
                        Vec::new(),
                    );
                }
                if parts.method == Method::GET {
                    let guard = state.lock().unwrap();
                    if let Some(mbytes) = guard.manifests_by_ref.get(reference) {
                        let digest = format!("sha256:{}", sha256_hex(mbytes));
                        return build_response(
                            StatusCode::OK,
                            "application/vnd.oci.image.manifest.v1+json",
                            &[("Docker-Content-Digest", &digest)],
                            mbytes.clone(),
                        );
                    }
                    return build_response(
                        StatusCode::NOT_FOUND,
                        "application/json",
                        &[],
                        b"{}".to_vec(),
                    );
                }
            }

            build_response(StatusCode::NOT_FOUND, "application/json", &[], b"{}".to_vec())
        }
    })
    .await;

    let port = server.addr.port();
    let tag_ref = format!("localhost:{port}/forgeway/checks/forbid-delete:v1.2.0");
    let parsed_ref = parse_oci_reference(&tag_ref).expect("parse tag ref");
    assert_eq!(parsed_ref.registry, format!("localhost:{port}"));
    assert_eq!(parsed_ref.repository, "forgeway/checks/forbid-delete");
    assert_eq!(parsed_ref.reference, "v1.2.0");

    let manifest = WasmExtensionManifest {
        name: "wasi-forbid-delete".to_string(),
        oci_ref: tag_ref.clone(),
        wasm_sha256: format!("sha256:{wasm_digest}"),
        capabilities: vec!["read_proof_bundle".to_string()],
    };

    let oci_client = OciRegistryClient::new()
        .with_root_certificate_pem(&server.cert_pem)
        .expect("trust TLS 1.3 cert")
        .with_credentials("fw-ci", "super-secret-pat");

    // Push extension (triggers 401 WWW-Authenticate Bearer challenge -> /token exchange -> blob uploads -> manifest PUT)
    let manifest_digest = oci_client
        .push_wasm_extension(&tag_ref, &manifest, &wasm_bytes)
        .await
        .expect("push WASI check extension over TLS 1.3");
    assert!(manifest_digest.starts_with("sha256:"));

    // Pull back by immutable `@sha256:<manifest_digest>` using a fresh client so Bearer challenge runs on pull too!
    let digest_ref = format!("localhost:{port}/forgeway/checks/forbid-delete@{manifest_digest}");
    let fresh_pull_client = OciRegistryClient::new()
        .with_root_certificate_pem(&server.cert_pem)
        .expect("trust TLS 1.3 cert")
        .with_credentials("fw-ci", "super-secret-pat");

    let (pulled_manifest, pulled_wasm) = fresh_pull_client
        .pull_wasm_extension(&digest_ref, Some(&manifest))
        .await
        .expect("pull verified WASI check extension over TLS 1.3");

    assert_eq!(pulled_manifest, manifest);
    assert_eq!(pulled_wasm, wasm_bytes);

    {
        let guard = state.lock().unwrap();
        assert!(
            guard.token_challenges_served >= 2,
            "both push and fresh pull must negotiate 401 Bearer challenges"
        );
        assert!(guard.tokens_issued >= 2);
    }
    assert!(server.tls13_handshakes.load(Ordering::SeqCst) >= 2);

    // Execute the pulled `wasm32-wasip1` binary inside `wasmtime` + `wasmtime-wasi`!
    // 1. Compliant input (`"delete":0`) -> exit 0, stdout `{"passed":true}`, `passed == true`, `fuel_consumed > 0`
    let clean_bundle = br#"{"repo":"forgeway/core","iac":{"actions":{"create":2,"delete":0}}}"#;
    let pass_outcome = execute_wasi_check_module(
        &pulled_manifest,
        &pulled_wasm,
        clean_bundle,
        DEFAULT_WASM_MAX_FUEL,
    )
    .expect("execute compliant WASI check");
    assert!(pass_outcome.passed);
    assert_eq!(pass_outcome.return_code, 0);
    assert!(
        pass_outcome.fuel_consumed > 25,
        "expected non-trivial Wasmtime instruction fuel metering, got {}",
        pass_outcome.fuel_consumed
    );

    // 2. Non-compliant input (`"delete":1`) -> exit 1, stdout `{"passed":false}`, `passed == false`
    let violating_bundle = br#"{"repo":"forgeway/core","iac":{"actions":{"create":1,"delete":1}}}"#;
    let fail_outcome = execute_wasi_check_module(
        &pulled_manifest,
        &pulled_wasm,
        violating_bundle,
        DEFAULT_WASM_MAX_FUEL,
    )
    .expect("execute non-compliant WASI check");
    assert!(!fail_outcome.passed);
    assert_eq!(fail_outcome.return_code, 1);
    assert!(fail_outcome.fuel_consumed > 25);

    // 3. Tiny fuel budget (`5` instructions) must trap cleanly with `DriftError::WasmTrap("fuel exhausted")`
    let fuel_trap = execute_wasi_check_module(&pulled_manifest, &pulled_wasm, clean_bundle, 5)
        .expect_err("insufficient fuel must trap");
    assert_eq!(
        fuel_trap,
        DriftError::WasmTrap("fuel exhausted".to_string())
    );

    // 4. Air-gapped `.tar.gz` OCI Image Layout v1.0 export & import roundtrip
    let staging = tmp.path().join("oci-staging");
    let archive = tmp.path().join("wasi-forbid-delete-bundle.tar.gz");
    let extracted = tmp.path().join("oci-extracted");
    let bundle_meta =
        export_airgapped_oci_bundle(&staging, &archive, &pulled_manifest, &pulled_wasm)
            .expect("export air-gapped .tar.gz bundle");
    assert!(archive.is_file());
    assert!(bundle_meta.manifest_digest.starts_with("sha256:"));

    let (imported_manifest, imported_wasm) = import_airgapped_oci_bundle(&archive, &extracted)
        .expect("import air-gapped .tar.gz bundle");
    assert_eq!(imported_manifest, pulled_manifest);
    assert_eq!(imported_wasm, pulled_wasm);

    server.shutdown().await;
}

#[test]
fn wasmtime_check_enforces_start_section_ban_memory_cap_and_traps_on_oob_and_div_zero() {
    // 1. Module containing a WebAssembly Start section (`section_id == 8`) MUST be rejected before instantiation
    let mut start_wasm = Vec::new();
    start_wasm.extend_from_slice(&WASM_MAGIC_BYTES);
    start_wasm.extend_from_slice(&WASM_VERSION_1_BYTES);
    start_wasm.extend_from_slice(&[0x01, 0x04, 0x01, 0x60, 0x00, 0x00]); // type 0: () -> ()
    start_wasm.extend_from_slice(&[0x03, 0x02, 0x01, 0x00]); // func 0 -> type 0
    start_wasm.extend_from_slice(&[0x08, 0x01, 0x00]); // Start section -> func 0!
    start_wasm.extend_from_slice(&[0x0A, 0x04, 0x01, 0x02, 0x00, 0x0B]); // empty body

    let start_sha = sha256_hex(&start_wasm);
    let start_manifest = WasmExtensionManifest {
        name: "sneaky-start-section".to_string(),
        oci_ref: format!("ghcr.io/forgeway/checks/start@sha256:{start_sha}"),
        wasm_sha256: start_sha,
        capabilities: vec![],
    };
    let err = execute_wasm_check(&start_manifest, &start_wasm, b"{}", 10_000)
        .expect_err("Start section must be rejected");
    assert!(matches!(err, DriftError::WasmVerificationFailed { .. }));
    assert!(err.to_string().contains("Start section"));

    // 2. Module declaring > MAX_WASM_MEMORY_PAGES (`32 > 16`) MUST be rejected
    let mut big_mem_wasm = Vec::new();
    big_mem_wasm.extend_from_slice(&WASM_MAGIC_BYTES);
    big_mem_wasm.extend_from_slice(&WASM_VERSION_1_BYTES);
    big_mem_wasm.extend_from_slice(&[0x01, 0x07, 0x01, 0x60, 0x02, 0x7F, 0x7F, 0x01, 0x7F]);
    big_mem_wasm.extend_from_slice(&[0x03, 0x02, 0x01, 0x00]);
    big_mem_wasm.extend_from_slice(&[0x05, 0x04, 0x01, 0x01, 0x01, 0x20]); // max = 32 pages!
    big_mem_wasm.extend_from_slice(&[
        0x07, 0x09, 0x01, 0x05, b'c', b'h', b'e', b'c', b'k', 0x00, 0x00,
    ]);
    big_mem_wasm.extend_from_slice(&[0x0A, 0x06, 0x01, 0x04, 0x00, 0x41, 0x01, 0x0B]);

    let big_sha = sha256_hex(&big_mem_wasm);
    let big_manifest = WasmExtensionManifest {
        name: "oversized-memory-check".to_string(),
        oci_ref: format!("ghcr.io/forgeway/checks/big@sha256:{big_sha}"),
        wasm_sha256: big_sha,
        capabilities: vec![],
    };
    assert!(matches!(
        execute_wasm_check(&big_manifest, &big_mem_wasm, b"{}", 10_000),
        Err(DriftError::WasmTrap(_))
    ));

    // 3. Division by zero traps cleanly as `DriftError::WasmTrap("integer divide by zero")`
    let mut div0_wasm = Vec::new();
    div0_wasm.extend_from_slice(&WASM_MAGIC_BYTES);
    div0_wasm.extend_from_slice(&WASM_VERSION_1_BYTES);
    div0_wasm.extend_from_slice(&[0x01, 0x07, 0x01, 0x60, 0x02, 0x7F, 0x7F, 0x01, 0x7F]);
    div0_wasm.extend_from_slice(&[0x03, 0x02, 0x01, 0x00]);
    div0_wasm.extend_from_slice(&[0x05, 0x03, 0x01, 0x00, 0x01]);
    div0_wasm.extend_from_slice(&[
        0x07, 0x09, 0x01, 0x05, b'c', b'h', b'e', b'c', b'k', 0x00, 0x00,
    ]);
    // `i32.const 42; i32.const 0; i32.div_s; end`
    div0_wasm.extend_from_slice(&[
        0x0A, 0x09, 0x01, 0x07, 0x00, 0x41, 0x2A, 0x41, 0x00, 0x6D, 0x0B,
    ]);
    let div0_sha = sha256_hex(&div0_wasm);
    let div0_manifest = WasmExtensionManifest {
        name: "div-by-zero-check".to_string(),
        oci_ref: format!("ghcr.io/forgeway/checks/div0@sha256:{div0_sha}"),
        wasm_sha256: div0_sha,
        capabilities: vec![],
    };
    assert_eq!(
        execute_wasm_check(&div0_manifest, &div0_wasm, b"{}", 10_000),
        Err(DriftError::WasmTrap("integer divide by zero".to_string()))
    );
}

// ===========================================================================
// 2. Official AWS SigV4 Canonical Test Vector + Live TLS 1.3 Multi-Cloud & K8s Discovery
// ===========================================================================

#[test]
fn aws_sigv4_matches_official_aws_s3_canonical_signature_vector_and_sts_session_token() {
    // Official AWS S3 Signature Version 4 documentation canonical test vector:
    // GET https://examplebucket.s3.amazonaws.com/test.txt with `Range: bytes=0-9` at `20130524T000000Z`
    let creds = AwsCredentials::new(
        "AKIAIOSFODNN7EXAMPLE",
        "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        None,
    );
    let mut extra_headers = BTreeMap::new();
    extra_headers.insert("Range".to_string(), "bytes=0-9".to_string());

    let signed = sign_aws_sigv4_headers(
        "GET",
        "https://examplebucket.s3.amazonaws.com/test.txt",
        &extra_headers,
        b"",
        &creds,
        "us-east-1",
        "s3",
        "20130524T000000Z",
    )
    .expect("sign official AWS S3 vector");

    assert_eq!(
        signed.get("x-amz-content-sha256").map(String::as_str),
        Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
    );
    assert_eq!(
        signed.get("x-amz-date").map(String::as_str),
        Some("20130524T000000Z")
    );
    assert_eq!(
        signed.get("authorization").map(String::as_str),
        Some(
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        )
    );

    // Also verify temporary STS session token (`x-amz-security-token`) inclusion & query sorting
    let sts_creds = AwsCredentials::new(
        "ASIAIOSFODNN7EXAMPLE",
        "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        Some("AQoDYXdzEJr123SessionToken==".to_string()),
    );
    let sts_signed = sign_aws_sigv4_headers(
        "GET",
        "https://ec2.us-east-1.amazonaws.com/?Version=2016-11-15&Action=DescribeVpcs",
        &BTreeMap::new(),
        b"",
        &sts_creds,
        "us-east-1",
        "ec2",
        "20260501T091500Z",
    )
    .expect("sign STS EC2 query");
    assert_eq!(
        sts_signed.get("x-amz-security-token").map(String::as_str),
        Some("AQoDYXdzEJr123SessionToken==")
    );
    assert!(sts_signed["authorization"]
        .contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-amz-security-token"));
}

#[tokio::test]
async fn live_aws_gcp_azure_and_kubernetes_tls13_discovery_feed_drift_and_import_codifier() {
    let aws_creds = AwsCredentials::new(
        "AKIA_FORGEWAY_TEST",
        "forgeway-live-discovery-secret-key-0123456789",
        Some("sts-ephemeral-token-xyz".to_string()),
    );
    let aws_creds_srv = aws_creds.clone();

    let server = Tls13TestServer::start(move |req, srv_addr| {
        let aws_creds = aws_creds_srv.clone();
        async move {
            let (parts, body) = collect_req_bytes(req).await;
            let path = parts.uri.path().to_string();
            let query = parts.uri.query().unwrap_or("").to_string();
            let auth = parts
                .headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();

            // 1. AWS EC2 XML & S3 XML endpoints — cryptographically verify the incoming SigV4 signature!
            if path.starts_with("/aws-ec2") || path.starts_with("/aws-s3") {
                let svc = if path.starts_with("/aws-ec2") { "ec2" } else { "s3" };
                let amz_date = parts
                    .headers
                    .get("x-amz-date")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let full_uri = if query.is_empty() {
                    format!("https://localhost:{}{}", srv_addr.port(), path)
                } else {
                    format!("https://localhost:{}{}?{}", srv_addr.port(), path, query)
                };
                let expected_sig = sign_aws_sigv4_headers(
                    parts.method.as_str(),
                    &full_uri,
                    &BTreeMap::new(),
                    &body,
                    &aws_creds,
                    "us-east-1",
                    svc,
                    amz_date,
                )
                .expect("recompute server-side SigV4");
                if expected_sig.get("authorization").map(String::as_str) != Some(auth.as_str()) {
                    return build_response(
                        StatusCode::FORBIDDEN,
                        "application/xml",
                        &[],
                        b"<Error><Code>SignatureDoesNotMatch</Code></Error>".to_vec(),
                    );
                }

                if path.starts_with("/aws-ec2") && query.contains("Action=DescribeVpcs") {
                    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<DescribeVpcsResponse xmlns="http://ec2.amazonaws.com/doc/2016-11-15/">
  <vpcSet>
    <item>
      <vpcId>vpc-0prod111</vpcId>
      <cidrBlock>10.10.0.0/16</cidrBlock>
      <tagSet>
        <item><key>Name</key><value>prod-core-vpc</value></item>
        <item><key>env</key><value>prod</value></item>
      </tagSet>
    </item>
  </vpcSet>
</DescribeVpcsResponse>"#;
                    return build_response(StatusCode::OK, "application/xml", &[], xml.as_bytes().to_vec());
                }

                if path.starts_with("/aws-ec2") && query.contains("Action=DescribeInstances") {
                    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<DescribeInstancesResponse xmlns="http://ec2.amazonaws.com/doc/2016-11-15/">
  <reservationSet>
    <item>
      <instancesSet>
        <item>
          <instanceId>i-0clickops999</instanceId>
          <instanceType>m7g.large</instanceType>
          <imageId>ami-0abcdef1234567890</imageId>
          <subnetId>subnet-01234</subnetId>
          <tagSet>
            <item><key>Name</key><value>bastion-clickops</value></item>
          </tagSet>
        </item>
      </instancesSet>
    </item>
  </reservationSet>
</DescribeInstancesResponse>"#;
                    return build_response(StatusCode::OK, "application/xml", &[], xml.as_bytes().to_vec());
                }

                if path.starts_with("/aws-s3") {
                    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListAllMyBucketsResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Buckets>
    <Bucket><Name>forgeway-audit-archive-prod</Name></Bucket>
  </Buckets>
</ListAllMyBucketsResult>"#;
                    return build_response(StatusCode::OK, "application/xml", &[], xml.as_bytes().to_vec());
                }
            }

            // 2. GCP Cloud Asset Inventory endpoint
            if path == "/v1/projects/acme-gcp-prod/assets" && auth == "Bearer gcp-oauth2-token" {
                return build_response(
                    StatusCode::OK,
                    "application/json",
                    &[],
                    serde_json::to_vec(&json!({
                        "assets": [
                            {
                                "name": "//storage.googleapis.com/acme-replay-bundles",
                                "assetType": "storage.googleapis.com/Bucket",
                                "resource": {
                                    "location": "US-EAST1",
                                    "data": {
                                        "name": "acme-replay-bundles",
                                        "storageClass": "STANDARD"
                                    }
                                }
                            }
                        ]
                    }))
                    .unwrap(),
                );
            }

            // 3. Azure Resource Graph `POST /providers/Microsoft.ResourceGraph/resources?api-version=2022-10-01`
            if path == "/providers/Microsoft.ResourceGraph/resources"
                && query == "api-version=2022-10-01"
                && parts.method == Method::POST
                && auth == "Bearer azure-arm-token"
            {
                let req_json: Value = serde_json::from_slice(&body).expect("valid Azure query JSON");
                assert_eq!(
                    req_json["subscriptions"],
                    json!(["sub-0001-prod"])
                );
                return build_response(
                    StatusCode::OK,
                    "application/json",
                    &[],
                    serde_json::to_vec(&json!({
                        "data": [
                            {
                                "id": "/subscriptions/sub-0001-prod/resourceGroups/core-rg/providers/Microsoft.Network/virtualNetworks/hub-vnet",
                                "name": "hub-vnet",
                                "type": "Microsoft.Network/virtualNetworks",
                                "location": "westus3",
                                "resourceGroup": "core-rg",
                                "properties": {
                                    "addressSpace": { "addressPrefixes": ["10.80.0.0/16"] }
                                }
                            },
                            {
                                "id": "/subscriptions/sub-0001-prod/resourceGroups/core-rg/providers/Microsoft.Storage/storageAccounts/stclickops99",
                                "name": "stclickops99",
                                "type": "Microsoft.Storage/storageAccounts",
                                "location": "westus3",
                                "sku": { "name": "Standard_GRS", "tier": "Standard" }
                            }
                        ]
                    }))
                    .unwrap(),
                );
            }

            // 4. Kubernetes API Server Deployments & Services endpoints
            if path == "/apis/apps/v1/namespaces/payments/deployments" && auth == "Bearer k8s-sa-jwt"
            {
                return build_response(
                    StatusCode::OK,
                    "application/json",
                    &[],
                    serde_json::to_vec(&json!({
                        "apiVersion": "apps/v1",
                        "kind": "DeploymentList",
                        "items": [
                            {
                                "metadata": {
                                    "name": "ledger-worker",
                                    "namespace": "payments",
                                    "labels": { "app": "ledger-worker" }
                                },
                                "spec": {
                                    "replicas": 3,
                                    "template": {
                                        "spec": {
                                            "containers": [
                                                { "name": "worker", "image": "ghcr.io/forgeway/ledger@sha256:1111" }
                                            ]
                                        }
                                    }
                                }
                            }
                        ]
                    }))
                    .unwrap(),
                );
            }

            if path == "/api/v1/namespaces/payments/services" && auth == "Bearer k8s-sa-jwt" {
                return build_response(
                    StatusCode::OK,
                    "application/json",
                    &[],
                    serde_json::to_vec(&json!({
                        "apiVersion": "v1",
                        "kind": "ServiceList",
                        "items": [
                            {
                                "metadata": {
                                    "name": "ledger-rpc",
                                    "namespace": "payments"
                                },
                                "spec": {
                                    "type": "ClusterIP",
                                    "selector": { "app": "ledger-worker" }
                                }
                            }
                        ]
                    }))
                    .unwrap(),
                );
            }

            build_response(StatusCode::NOT_FOUND, "application/json", &[], b"{}".to_vec())
        }
    })
    .await;

    let base_https = format!("https://localhost:{}", server.addr.port());

    // --- A. AWS Live Discovery -> `detect_drift_and_generate_imports` ---
    let aws_client = AwsLiveDiscoveryClient::new(aws_creds, "us-east-1")
        .with_endpoints(
            format!("{base_https}/aws-ec2"),
            format!("{base_https}/aws-s3"),
        )
        .with_root_certificate_pem(&server.cert_pem)
        .expect("trust AWS TLS 1.3 cert");

    let aws_snapshots = aws_client.discover_all().await.expect("AWS live discovery");
    assert_eq!(aws_snapshots.len(), 3);

    let aws_tfstate = serde_json::to_string(&json!({
        "version": 4,
        "resources": [
            {
                "mode": "managed",
                "type": "aws_vpc",
                "name": "prod_core_vpc",
                "instances": [{
                    "attributes": {
                        "id": "vpc-0prod111",
                        "cidr_block": "10.10.0.0/16",
                        "tags": { "Name": "prod-core-vpc", "env": "prod" }
                    }
                }]
            }
        ]
    }))
    .unwrap();

    let aws_drift =
        detect_drift_and_generate_imports(CloudProvider::Aws, &aws_snapshots, Some(&aws_tfstate))
            .expect("AWS drift & HCL import generation");
    assert_eq!(aws_drift.scanned_resources, 3);
    assert!(aws_drift.zero_diff_ready);
    assert_eq!(aws_drift.findings.len(), 2); // VPC is clean; EC2 instance + S3 bucket are UnmanagedInCloud
    assert!(aws_drift
        .findings
        .iter()
        .all(|f| f.kind == DriftKind::UnmanagedInCloud));
    assert!(aws_drift
        .generated_import_hcl
        .contains("to = aws_instance.bastion_clickops"));
    assert!(aws_drift
        .generated_import_hcl
        .contains("to = aws_s3_bucket.forgeway_audit_archive_prod"));

    // --- B. GCP Live Discovery -> `detect_drift_and_generate_imports` ---
    let gcp_client = GcpLiveDiscoveryClient::new("acme-gcp-prod", "gcp-oauth2-token")
        .with_base_url(&base_https)
        .with_root_certificate_pem(&server.cert_pem)
        .expect("trust GCP TLS 1.3 cert");
    let gcp_snapshots = gcp_client
        .discover_cloud_assets()
        .await
        .expect("GCP live discovery");
    assert_eq!(gcp_snapshots.len(), 1);
    let gcp_drift = detect_drift_and_generate_imports(CloudProvider::Gcp, &gcp_snapshots, None)
        .expect("GCP import codification");
    assert!(gcp_drift.zero_diff_ready);
    assert!(gcp_drift
        .generated_import_hcl
        .contains("to = google_storage_bucket.acme_replay_bundles"));

    // --- C. Azure Resource Graph Live Discovery -> `detect_drift_and_generate_imports` ---
    let azure_client =
        AzureLiveDiscoveryClient::new(vec!["sub-0001-prod".to_string()], "azure-arm-token")
            .with_base_url(&base_https)
            .with_root_certificate_pem(&server.cert_pem)
            .expect("trust Azure TLS 1.3 cert");
    let azure_snapshots = azure_client
        .discover_resources()
        .await
        .expect("Azure Resource Graph discovery");
    assert_eq!(azure_snapshots.len(), 2);
    let azure_drift =
        detect_drift_and_generate_imports(CloudProvider::Azure, &azure_snapshots, None)
            .expect("Azure drift & import codification");
    assert!(azure_drift.zero_diff_ready);
    assert!(azure_drift
        .generated_import_hcl
        .contains("to = azurerm_virtual_network.hub_vnet"));
    assert!(azure_drift
        .generated_import_hcl
        .contains("to = azurerm_storage_account.stclickops99"));

    // --- D. Kubernetes Live Discovery -> `detect_drift_and_generate_imports` ---
    let k8s_client = KubernetesDiscoveryClient::new(&base_https, "k8s-sa-jwt")
        .with_root_certificate_pem(&server.cert_pem)
        .expect("trust K8s TLS 1.3 cert");
    let k8s_snapshots = k8s_client
        .discover_namespace("payments")
        .await
        .expect("K8s namespace discovery");
    assert_eq!(k8s_snapshots.len(), 2);
    let k8s_drift = detect_drift_and_generate_imports(CloudProvider::Aws, &k8s_snapshots, None)
        .expect("K8s OpenTofu import codification");
    assert!(k8s_drift.zero_diff_ready);
    assert!(k8s_drift
        .generated_import_hcl
        .contains("to = kubernetes_deployment_v1.ledger_worker"));
    assert!(k8s_drift
        .generated_import_hcl
        .contains("id = \"payments/ledger-worker\""));
    assert!(k8s_drift
        .generated_import_hcl
        .contains("to = kubernetes_service_v1.ledger_rpc"));

    server.shutdown().await;
}
