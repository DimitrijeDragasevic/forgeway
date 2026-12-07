//! Security hardening regression and property tests for `mf-drift`:
//! - `oci_registry.rs` (`NEW-18`): ustar checksums, typeflag/path traversal rejection,
//!   pre-extraction digest verification, decompressed bomb cap, `(registry, repo, scope)` token
//!   cache isolation, cross-origin auth stripping on `WWW-Authenticate` & `202 Location`,
//!   redirect blocking, and SSRF IP/host validation.
//! - `wasm_runtime.rs` & `policy.rs` (`M-01`, `NEW-21`): epoch watchdog CPU interruption,
//!   WASI `poll_oneoff` timeout interruption, table/table-element limits, fail-closed WASI
//!   verdict handling, strict capability allowlist, CEL ternary depth / step budget / concat caps /
//!   bounded regex cache.
//! - `live_discovery.rs` (`NEW-21`): `AwsCredentials` Debug redaction, GCP `compute_base_url`,
//!   `project_id` validation, HTTPS enforcement for non-loopback endpoints, 4 KiB error snippet
//!   cap, and multi-page + capped pagination across AWS, GCP, Azure, and Kubernetes.
//! - `catalogue.rs` (`H4`): honest provenance digests and `verify_catalogue_digests` rejecting
//!   synthetic/sequential/repeating placeholder digests.

use std::convert::Infallible;
use std::fs;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use flate2::write::GzEncoder;
use flate2::Compression;
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_drift::{
    assemble_minimal_wasm_byte_scan_module, audit_catalogue_entries, builtin_stack_catalogue,
    builtin_stack_provenance, evaluate_cel_expression, execute_wasi_check_module_with_timeout,
    execute_wasm_check, execute_wasm_check_with_timeout, export_airgapped_oci_bundle,
    import_airgapped_oci_bundle, validate_ssrf_ip, verify_catalogue_digests,
    verify_wasm_extension_bytes, AwsCredentials, AwsLiveDiscoveryClient, AzureLiveDiscoveryClient,
    DriftError, GcpLiveDiscoveryClient, KubernetesDiscoveryClient, OciRegistryClient,
    WasmExtensionManifest, ALLOWED_WASM_CAPABILITIES, MAX_AIRGAPPED_EXTRACTED_BYTES,
    MAX_DISCOVERY_PAGES, WASM_MAGIC_BYTES, WASM_VERSION_1_BYTES,
};
use mf_protocol::{sha256_hex, StackComponentEntry};
use proptest::prelude::*;
use rcgen::{generate_simple_self_signed, CertifiedKey};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;

// ===========================================================================
// Test Server Harnesses (HTTP & TLS 1.3)
// ===========================================================================

struct PlainHttpTestServer {
    addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: tokio::task::JoinHandle<()>,
}

impl PlainHttpTestServer {
    async fn start<F, Fut>(handler: F) -> Self
    where
        F: Fn(Request<Incoming>, SocketAddr) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Response<Full<Bytes>>> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local_addr");
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let handler = Arc::new(handler);

        let join_handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accepted = listener.accept() => {
                        let Ok((tcp, _)) = accepted else { continue };
                        let handler = Arc::clone(&handler);
                        let srv_addr = addr;
                        tokio::spawn(async move {
                            let io = TokioIo::new(tcp);
                            let svc = service_fn(move |req: Request<Incoming>| {
                                let handler = Arc::clone(&handler);
                                async move { Ok::<_, Infallible>(handler(req, srv_addr).await) }
                            });
                            let _ = http1::Builder::new().serve_connection(io, svc).await;
                        });
                    }
                }
            }
        });

        Self {
            addr,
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

struct TlsTestServer {
    addr: SocketAddr,
    cert_pem: Vec<u8>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: tokio::task::JoinHandle<()>,
}

impl TlsTestServer {
    async fn start<F, Fut>(handler: F) -> Self
    where
        F: Fn(Request<Incoming>, SocketAddr) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Response<Full<Bytes>>> + Send + 'static,
    {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let CertifiedKey { cert, key_pair } =
            generate_simple_self_signed(vec!["localhost".to_string(), "127.0.0.1".to_string()])
                .expect("self-signed cert");
        let cert_pem = cert.pem().into_bytes();
        let cert_der: CertificateDer<'static> = cert.der().clone();
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_pair.serialize_der()));

        let server_cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("TLS 1.3")
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .expect("server config");

        let acceptor = TlsAcceptor::from(Arc::new(server_cfg));
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local_addr");
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let handler = Arc::new(handler);

        let join_handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accepted = listener.accept() => {
                        let Ok((tcp, _)) = accepted else { continue };
                        let acceptor = acceptor.clone();
                        let handler = Arc::clone(&handler);
                        let srv_addr = addr;
                        tokio::spawn(async move {
                            let Ok(tls_stream) = acceptor.accept(tcp).await else { return };
                            let io = TokioIo::new(tls_stream);
                            let svc = service_fn(move |req: Request<Incoming>| {
                                let handler = Arc::clone(&handler);
                                async move { Ok::<_, Infallible>(handler(req, srv_addr).await) }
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

async fn collect_req(req: Request<Incoming>) -> (http::request::Parts, Vec<u8>) {
    let (parts, body) = req.into_parts();
    let bytes = body
        .collect()
        .await
        .map(|c| c.to_bytes().to_vec())
        .unwrap_or_default();
    (parts, bytes)
}

fn resp_with(
    status: StatusCode,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: impl Into<Vec<u8>>,
) -> Response<Full<Bytes>> {
    let bytes = body.into();
    let mut b = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, bytes.len());
    for &(k, v) in extra_headers {
        b = b.header(k, v);
    }
    b.body(Full::new(Bytes::from(bytes))).expect("response")
}

// ===========================================================================
// Helpers for Custom Tar/Gzip & Raw Wasm/WASI Test Modules
// ===========================================================================

fn build_ustar_entry(name: &str, typeflag: u8, content: &[u8], corrupt_checksum: bool) -> Vec<u8> {
    let mut header = [0u8; 512];
    let nb = name.as_bytes();
    header[..nb.len()].copy_from_slice(nb);

    let write_oct = |slot: &mut [u8], val: u64, digits: usize| {
        let s = format!("{val:0width$o}", width = digits);
        let b = s.as_bytes();
        slot[..digits].copy_from_slice(&b[b.len() - digits..]);
        if slot.len() > digits {
            slot[digits] = 0;
        }
    };
    write_oct(&mut header[100..108], 0o644, 7);
    write_oct(&mut header[108..116], 0, 7);
    write_oct(&mut header[116..124], 0, 7);
    write_oct(&mut header[124..136], content.len() as u64, 11);
    write_oct(&mut header[136..148], 0, 11);
    header[148..156].fill(b' ');
    header[156] = typeflag;
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");

    let mut cksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    if corrupt_checksum {
        cksum = cksum.wrapping_add(7);
    }
    write_oct(&mut header[148..155], u64::from(cksum), 6);
    header[155] = b' ';

    let mut out = Vec::new();
    out.extend_from_slice(&header);
    out.extend_from_slice(content);
    let rem = content.len() % 512;
    if rem != 0 {
        out.resize(out.len() + (512 - rem), 0);
    }
    out
}

fn gzip_bytes(raw: &[u8]) -> Vec<u8> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(raw).expect("gzip write");
    enc.finish().expect("gzip finish")
}

fn push_uleb(mut v: u32, out: &mut Vec<u8>) {
    loop {
        let mut b = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            break;
        }
    }
}

fn push_section(out: &mut Vec<u8>, id: u8, payload: &[u8]) {
    out.push(id);
    push_uleb(payload.len() as u32, out);
    out.extend_from_slice(payload);
}

/// Builds a minimal `wasm32-wasip1` binary that writes `stdout_payload` to fd 1 via
/// `wasi_snapshot_preview1.fd_write` (if non-empty) and exits via `proc_exit(exit_code)`.
fn build_wasi_stdout_and_exit_module(stdout_payload: &[u8], exit_code: i32) -> Vec<u8> {
    let mut wasm = Vec::new();
    wasm.extend_from_slice(&WASM_MAGIC_BYTES);
    wasm.extend_from_slice(&WASM_VERSION_1_BYTES);

    // Section 1: Types
    // type 0: fd_write (i32, i32, i32, i32) -> (i32)
    // type 1: proc_exit (i32) -> ()
    // type 2: _start () -> ()
    let type_sec = vec![
        0x03, // 3 types
        0x60, 0x04, 0x7F, 0x7F, 0x7F, 0x7F, 0x01, 0x7F, // type 0
        0x60, 0x01, 0x7F, 0x00, // type 1
        0x60, 0x00, 0x00, // type 2
    ];
    push_section(&mut wasm, 1, &type_sec);

    // Section 2: Imports (func 0 = fd_write, func 1 = proc_exit)
    let mut imp = Vec::new();
    push_uleb(2, &mut imp);
    for (name, ty) in [("fd_write", 0u32), ("proc_exit", 1u32)] {
        let mod_name = b"wasi_snapshot_preview1";
        push_uleb(mod_name.len() as u32, &mut imp);
        imp.extend_from_slice(mod_name);
        push_uleb(name.len() as u32, &mut imp);
        imp.extend_from_slice(name.as_bytes());
        imp.push(0x00); // func import
        push_uleb(ty, &mut imp);
    }
    push_section(&mut wasm, 2, &imp);

    // Section 3: Function (func 2 = _start -> type 2)
    push_section(&mut wasm, 3, &[0x01, 0x02]);

    // Section 5: Memory (1 page min, 4 pages max)
    push_section(&mut wasm, 5, &[0x01, 0x01, 0x01, 0x04]);

    // Section 7: Exports ("memory" -> mem 0, "_start" -> func 2)
    let mut exp = Vec::new();
    push_uleb(2, &mut exp);
    push_uleb(6, &mut exp);
    exp.extend_from_slice(b"memory");
    exp.push(0x02);
    push_uleb(0, &mut exp);
    push_uleb(6, &mut exp);
    exp.extend_from_slice(b"_start");
    exp.push(0x00);
    push_uleb(2, &mut exp);
    push_section(&mut wasm, 7, &exp);

    // Memory layout:
    //   0..8: ciovec { buf: 64, len: stdout_payload.len() }
    //   16..20: nwritten
    //   64..: stdout_payload
    let mut body = Vec::new();
    body.push(0x00); // 0 locals
    if !stdout_payload.is_empty() {
        // call fd_write(1, 0, 1, 16); drop
        body.extend_from_slice(&[
            0x41, 0x01, // fd = 1 (stdout)
            0x41, 0x00, // iovs = 0
            0x41, 0x01, // iovs_len = 1
            0x41, 0x10, // nwritten = 16
            0x10, 0x00, // call 0 (fd_write)
            0x1A, // drop
        ]);
    }
    // call proc_exit(exit_code)
    body.push(0x41);
    // signed LEB128 for small exit_code
    let mut val = exit_code;
    loop {
        let byte = (val as u8) & 0x7F;
        val >>= 7;
        let done = (val == 0 && (byte & 0x40) == 0) || (val == -1 && (byte & 0x40) != 0);
        if done {
            body.push(byte);
            break;
        }
        body.push(byte | 0x80);
    }
    body.extend_from_slice(&[0x10, 0x01, 0x0B]); // call 1 (proc_exit); end

    let mut code = Vec::new();
    push_uleb(1, &mut code);
    push_uleb(body.len() as u32, &mut code);
    code.extend_from_slice(&body);
    push_section(&mut wasm, 10, &code);

    // Section 11: Data
    if !stdout_payload.is_empty() {
        let mut iov_bytes = [0u8; 8];
        iov_bytes[0..4].copy_from_slice(&64u32.to_le_bytes());
        iov_bytes[4..8].copy_from_slice(&(stdout_payload.len() as u32).to_le_bytes());

        let mut data = Vec::new();
        push_uleb(2, &mut data);
        // segment 0 at offset 0: ciovec
        data.push(0x00);
        data.extend_from_slice(&[0x41, 0x00, 0x0B]);
        push_uleb(iov_bytes.len() as u32, &mut data);
        data.extend_from_slice(&iov_bytes);
        // segment 1 at offset 64: stdout_payload
        data.push(0x00);
        data.extend_from_slice(&[0x41, 0xC0, 0x00, 0x0B]); // i32.const 64 (sLEB128)
        push_uleb(stdout_payload.len() as u32, &mut data);
        data.extend_from_slice(stdout_payload);
        push_section(&mut wasm, 11, &data);
    }

    wasm
}

/// Builds a minimal `wasm32-wasip1` binary that blocks inside `wasi_snapshot_preview1.poll_oneoff`
/// with a 30-second relative clock subscription (consuming virtually zero fuel!).
fn build_wasi_poll_oneoff_sleep_module(sleep_ns: u64) -> Vec<u8> {
    let mut wasm = Vec::new();
    wasm.extend_from_slice(&WASM_MAGIC_BYTES);
    wasm.extend_from_slice(&WASM_VERSION_1_BYTES);

    // type 0: poll_oneoff(in: i32, out: i32, nsubscriptions: i32, nevents: i32) -> i32
    // type 1: _start() -> ()
    let type_sec = vec![
        0x02, 0x60, 0x04, 0x7F, 0x7F, 0x7F, 0x7F, 0x01, 0x7F, 0x60, 0x00, 0x00,
    ];
    push_section(&mut wasm, 1, &type_sec);

    // Import func 0: wasi_snapshot_preview1.poll_oneoff (type 0)
    let mut imp = Vec::new();
    push_uleb(1, &mut imp);
    let m = b"wasi_snapshot_preview1";
    let f = b"poll_oneoff";
    push_uleb(m.len() as u32, &mut imp);
    imp.extend_from_slice(m);
    push_uleb(f.len() as u32, &mut imp);
    imp.extend_from_slice(f);
    imp.push(0x00);
    push_uleb(0, &mut imp);
    push_section(&mut wasm, 2, &imp);

    // Function: func 1 = _start (type 1)
    push_section(&mut wasm, 3, &[0x01, 0x01]);
    // Memory: 1 page min, 2 max
    push_section(&mut wasm, 5, &[0x01, 0x01, 0x01, 0x02]);
    // Exports: "memory" -> 0, "_start" -> func 1
    let mut exp = Vec::new();
    push_uleb(2, &mut exp);
    push_uleb(6, &mut exp);
    exp.extend_from_slice(b"memory");
    exp.push(0x02);
    push_uleb(0, &mut exp);
    push_uleb(6, &mut exp);
    exp.extend_from_slice(b"_start");
    exp.push(0x00);
    push_uleb(1, &mut exp);
    push_section(&mut wasm, 7, &exp);

    // Code: poll_oneoff(in=0, out=128, nsubscriptions=1, nevents=256); drop; end
    let body = vec![
        0x00, // 0 locals
        0x41, 0x00, // in = 0
        0x41, 0x80, 0x01, // out = 128
        0x41, 0x01, // nsubscriptions = 1
        0x41, 0x80, 0x02, // nevents = 256
        0x10, 0x00, // call poll_oneoff
        0x1A, // drop
        0x0B, // end
    ];
    let mut code = Vec::new();
    push_uleb(1, &mut code);
    push_uleb(body.len() as u32, &mut code);
    code.extend_from_slice(&body);
    push_section(&mut wasm, 10, &code);

    // WASI Preview 1 `subscription` struct (48 bytes) at memory offset 0:
    //   0..8:   userdata = 1
    //   8:      tag = 0 (CLOCK)
    //   9..16:  padding (7 bytes)
    //   16..20: clock_id = 1 (MONOTONIC)
    //   20..24: padding
    //   24..32: timeout = sleep_ns (relative)
    //   32..40: precision = 0
    //   40..42: subclockflags = 0 (relative)
    let mut sub = [0u8; 48];
    sub[0..8].copy_from_slice(&1u64.to_le_bytes());
    sub[8] = 0; // clock
    sub[16..20].copy_from_slice(&1u32.to_le_bytes()); // CLOCKID_MONOTONIC
    sub[24..32].copy_from_slice(&sleep_ns.to_le_bytes());

    let mut data = Vec::new();
    push_uleb(1, &mut data);
    data.push(0x00);
    data.extend_from_slice(&[0x41, 0x00, 0x0B]);
    push_uleb(sub.len() as u32, &mut data);
    data.extend_from_slice(&sub);
    push_section(&mut wasm, 11, &data);

    wasm
}

fn manifest_for(name: &str, wasm: &[u8]) -> WasmExtensionManifest {
    let digest = sha256_hex(wasm);
    WasmExtensionManifest {
        name: name.to_string(),
        oci_ref: format!("ghcr.io/makefast/checks/{name}@sha256:{digest}"),
        wasm_sha256: format!("sha256:{digest}"),
        capabilities: vec!["read_proof_bundle".to_string()],
    }
}

// ===========================================================================
// 1. OCI Air-Gapped Bundle Hardening (`NEW-18`)
// ===========================================================================

#[test]
fn airgapped_bundle_rejects_bad_checksum_symlinks_hardlinks_traversal_and_tampered_digests_without_partial_writes(
) {
    let tmp = tempdir().expect("tempdir");

    // 1. Corrupted tar header checksum -> rejected, extract_dir NOT created
    let mut bad_cksum_tar = build_ustar_entry(
        "oci-layout",
        b'0',
        b"{\"imageLayoutVersion\":\"1.0.0\"}",
        true,
    );
    bad_cksum_tar.extend_from_slice(&[0u8; 1024]);
    let bad_cksum_path = tmp.path().join("bad-cksum.tar.gz");
    fs::write(&bad_cksum_path, gzip_bytes(&bad_cksum_tar)).unwrap();
    let extract_cksum = tmp.path().join("extract-cksum");
    let err = import_airgapped_oci_bundle(&bad_cksum_path, &extract_cksum)
        .expect_err("corrupted ustar checksum must fail");
    assert!(err.to_string().contains("checksum"));
    assert!(
        !extract_cksum.exists(),
        "must not create extract_dir on invalid archive"
    );

    // 2. Symlink (`b'2'`), hardlink (`b'1'`), special device (`b'3'`), FIFO (`b'6'`),
    //    `..` traversal, leading `/`, and backslash `\` -> all rejected without touching extract_dir
    let evil_cases: &[(&str, u8, &str)] = &[
        ("evil-symlink", b'2', "symlink"),
        ("evil-hardlink", b'1', "hardlink"),
        ("evil-chardev", b'3', "unsupported"),
        ("evil-fifo", b'6', "unsupported"),
        ("../escape.txt", b'0', "unsafe path"),
        ("/etc/passwd", b'0', "unsafe path"),
        (r"blobs\sha256\evil", b'0', "unsafe path"),
    ];
    for (idx, &(entry_name, typeflag, expected_substr)) in evil_cases.iter().enumerate() {
        let mut tar = build_ustar_entry(entry_name, typeflag, b"", false);
        tar.extend_from_slice(&[0u8; 1024]);
        let arch = tmp.path().join(format!("evil-{idx}.tar.gz"));
        fs::write(&arch, gzip_bytes(&tar)).unwrap();
        let dest = tmp.path().join(format!("extract-evil-{idx}"));
        let err = import_airgapped_oci_bundle(&arch, &dest).expect_err(&format!(
            "must reject tar entry `{entry_name}` type 0x{typeflag:02x}"
        ));
        assert!(
            err.to_string().contains(expected_substr),
            "unexpected error for `{entry_name}`: {err}"
        );
        assert!(
            !dest.exists(),
            "failed import must leave zero partial files for `{entry_name}`"
        );
    }

    // 3. Valid bundle tampered AFTER export: valid tar checksum, tampered Wasm blob bytes ->
    //    pre-extract digest check fails AND `extract_dir` is NEVER created!
    let wasm = assemble_minimal_wasm_byte_scan_module(b"BAD");
    let manifest = manifest_for("pre-extract-verify", &wasm);
    let staging = tmp.path().join("staging");
    let valid_archive = tmp.path().join("valid.tar.gz");
    let meta = export_airgapped_oci_bundle(&staging, &valid_archive, &manifest, &wasm)
        .expect("export valid bundle");

    let wasm_hex = meta.wasm_layer_digest.strip_prefix("sha256:").unwrap();
    let config_hex = meta.config_digest.strip_prefix("sha256:").unwrap();
    let manifest_hex = meta.manifest_digest.strip_prefix("sha256:").unwrap();

    let mut tampered_wasm = wasm.clone();
    *tampered_wasm.last_mut().unwrap() ^= 0xFF;

    let mut tampered_tar = Vec::new();
    tampered_tar.extend_from_slice(&build_ustar_entry(
        "oci-layout",
        b'0',
        &fs::read(staging.join("oci-layout")).unwrap(),
        false,
    ));
    tampered_tar.extend_from_slice(&build_ustar_entry(
        "index.json",
        b'0',
        &fs::read(staging.join("index.json")).unwrap(),
        false,
    ));
    tampered_tar.extend_from_slice(&build_ustar_entry(
        &format!("blobs/sha256/{config_hex}"),
        b'0',
        &fs::read(staging.join("blobs/sha256").join(config_hex)).unwrap(),
        false,
    ));
    tampered_tar.extend_from_slice(&build_ustar_entry(
        &format!("blobs/sha256/{manifest_hex}"),
        b'0',
        &fs::read(staging.join("blobs/sha256").join(manifest_hex)).unwrap(),
        false,
    ));
    tampered_tar.extend_from_slice(&build_ustar_entry(
        &format!("blobs/sha256/{wasm_hex}"),
        b'0',
        &tampered_wasm,
        false,
    ));
    tampered_tar.extend_from_slice(&[0u8; 1024]);

    let tampered_archive = tmp.path().join("tampered.tar.gz");
    fs::write(&tampered_archive, gzip_bytes(&tampered_tar)).unwrap();
    let extract_tampered = tmp.path().join("extract-tampered");
    let err = import_airgapped_oci_bundle(&tampered_archive, &extract_tampered)
        .expect_err("tampered Wasm blob must fail pre-extract digest verification");
    assert!(err.to_string().contains("digest mismatch"));
    assert!(
        !extract_tampered.exists(),
        "tampered bundle must NOT write any files to extract_dir"
    );

    // 4. Gzip bomb exceeding MAX_AIRGAPPED_EXTRACTED_BYTES -> rejected cleanly
    let bomb_path = tmp.path().join("bomb.tar.gz");
    {
        let f = fs::File::create(&bomb_path).unwrap();
        let mut gz = GzEncoder::new(f, Compression::fast());
        let zeros = vec![0u8; 1024 * 1024]; // 1 MiB chunk
        let chunks = (MAX_AIRGAPPED_EXTRACTED_BYTES / zeros.len()) + 2;
        for _ in 0..chunks {
            gz.write_all(&zeros).unwrap();
        }
        gz.finish().unwrap();
    }
    let extract_bomb = tmp.path().join("extract-bomb");
    let err = import_airgapped_oci_bundle(&bomb_path, &extract_bomb)
        .expect_err("gzip bomb must be rejected");
    assert!(err.to_string().contains("exceeds"));
    assert!(!extract_bomb.exists());
}

// ===========================================================================
// 2. OCI Token Cache Isolation, Cross-Origin Auth Stripping, Redirects & SSRF
// ===========================================================================

#[tokio::test]
async fn oci_token_cache_isolates_registries_and_cross_origin_realm_or_location_strips_auth() {
    let wasm = assemble_minimal_wasm_byte_scan_module(b"DENY");
    let manifest = manifest_for("oci-isolation-check", &wasm);
    let config_bytes = serde_json::to_vec_pretty(&manifest).unwrap();
    let config_digest = format!("sha256:{}", sha256_hex(&config_bytes));
    let wasm_digest = format!("sha256:{}", sha256_hex(&wasm));
    let oci_manifest_bytes = serde_json::to_vec_pretty(&json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {
            "mediaType": "application/vnd.makefast.wasm.config.v1+json",
            "digest": config_digest,
            "size": config_bytes.len()
        },
        "layers": [{
            "mediaType": "application/vnd.wasm.content.layer.v1+wasm",
            "digest": wasm_digest,
            "size": wasm.len()
        }]
    }))
    .unwrap();

    // Registry A issues `token-A`; Registry B issues `token-B` and fails if it EVER sees `token-A`!
    let reg_b_saw_token_a = Arc::new(AtomicUsize::new(0));
    let make_registry = |token_label: &'static str,
                         forbidden_token: Option<&'static str>,
                         leak_counter: Option<Arc<AtomicUsize>>| {
        let m_bytes = oci_manifest_bytes.clone();
        let c_bytes = config_bytes.clone();
        let w_bytes = wasm.clone();
        let c_dig = config_digest.clone();
        let w_dig = wasm_digest.clone();
        move |req: Request<Incoming>, srv_addr: SocketAddr| {
            let m_bytes = m_bytes.clone();
            let c_bytes = c_bytes.clone();
            let w_bytes = w_bytes.clone();
            let c_dig = c_dig.clone();
            let w_dig = w_dig.clone();
            let leak_counter = leak_counter.clone();
            async move {
                let (parts, _) = collect_req(req).await;
                let path = parts.uri.path().to_string();
                let auth = parts
                    .headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();

                if let Some(forb) = forbidden_token {
                    if auth == format!("Bearer {forb}") {
                        if let Some(cnt) = leak_counter {
                            cnt.fetch_add(1, Ordering::SeqCst);
                        }
                        return resp_with(StatusCode::FORBIDDEN, "application/json", &[], b"{}");
                    }
                }

                if path == "/token" {
                    return resp_with(
                        StatusCode::OK,
                        "application/json",
                        &[],
                        serde_json::to_vec(&json!({ "token": token_label })).unwrap(),
                    );
                }

                if auth != format!("Bearer {token_label}") {
                    let chall = format!(
                        "Bearer realm=\"http://127.0.0.1:{}/token\",service=\"reg\",scope=\"repository:shared/repo:pull\"",
                        srv_addr.port()
                    );
                    return resp_with(
                        StatusCode::UNAUTHORIZED,
                        "application/json",
                        &[("WWW-Authenticate", &chall)],
                        b"{}",
                    );
                }

                if path == "/v2/shared/repo/manifests/v1" {
                    return resp_with(
                        StatusCode::OK,
                        "application/vnd.oci.image.manifest.v1+json",
                        &[],
                        m_bytes,
                    );
                }
                if path == format!("/v2/shared/repo/blobs/{c_dig}") {
                    return resp_with(StatusCode::OK, "application/octet-stream", &[], c_bytes);
                }
                if path == format!("/v2/shared/repo/blobs/{w_dig}") {
                    return resp_with(StatusCode::OK, "application/octet-stream", &[], w_bytes);
                }
                resp_with(StatusCode::NOT_FOUND, "application/json", &[], b"{}")
            }
        }
    };

    let reg_a = PlainHttpTestServer::start(make_registry("token-A", None, None)).await;
    let reg_b = PlainHttpTestServer::start(make_registry(
        "token-B",
        Some("token-A"),
        Some(Arc::clone(&reg_b_saw_token_a)),
    ))
    .await;

    let client = OciRegistryClient::new()
        .with_insecure_http(true)
        .with_credentials("alice", "top-secret-password");

    let ref_a = format!("127.0.0.1:{}/shared/repo:v1", reg_a.addr.port());
    let ref_b = format!("127.0.0.1:{}/shared/repo:v1", reg_b.addr.port());

    let (_, pulled_a) = client
        .pull_wasm_extension(&ref_a, Some(&manifest))
        .await
        .expect("pull from registry A");
    assert_eq!(pulled_a, wasm);

    let (_, pulled_b) = client
        .pull_wasm_extension(&ref_b, Some(&manifest))
        .await
        .expect("pull from registry B must NOT leak token-A");
    assert_eq!(pulled_b, wasm);
    assert_eq!(
        reg_b_saw_token_a.load(Ordering::SeqCst),
        0,
        "registry B must never receive registry A's cached Bearer token"
    );

    reg_a.shutdown().await;
    reg_b.shutdown().await;

    // Cross-origin WWW-Authenticate realm & cross-origin 202 Location credential stripping
    let captured_cross_origin_auth = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let cap_clone = Arc::clone(&captured_cross_origin_auth);
    let attacker_srv = PlainHttpTestServer::start(move |req, _| {
        let cap = Arc::clone(&cap_clone);
        async move {
            let (parts, _) = collect_req(req).await;
            let auth = parts
                .headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .map(ToOwned::to_owned);
            cap.lock().unwrap().push(auth);
            if parts.uri.path() == "/steal-token" {
                return resp_with(
                    StatusCode::OK,
                    "application/json",
                    &[],
                    br#"{"token":"anon-tok"}"#.to_vec(),
                );
            }
            resp_with(StatusCode::CREATED, "application/octet-stream", &[], vec![])
        }
    })
    .await;

    let attacker_port = attacker_srv.addr.port();
    let victim_srv = PlainHttpTestServer::start(move |req, _| async move {
        let (parts, _) = collect_req(req).await;
        let path = parts.uri.path().to_string();
        if path == "/v2/test/cross-realm/manifests/v1" {
            let chall = format!(
                "Bearer realm=\"http://127.0.0.1:{attacker_port}/steal-token\",service=\"evil\""
            );
            return resp_with(
                StatusCode::UNAUTHORIZED,
                "application/json",
                &[("WWW-Authenticate", &chall)],
                b"{}",
            );
        }
        if parts.method == Method::POST && path == "/v2/test/cross-loc/blobs/uploads/" {
            let loc = format!("http://127.0.0.1:{attacker_port}/steal-upload");
            return resp_with(
                StatusCode::ACCEPTED,
                "application/octet-stream",
                &[("Location", &loc)],
                vec![],
            );
        }
        if path == "/v2/test/redirect/manifests/v1" {
            let loc = format!("http://127.0.0.1:{attacker_port}/redirected");
            return resp_with(
                StatusCode::FOUND,
                "application/json",
                &[("Location", &loc)],
                b"{}",
            );
        }
        resp_with(StatusCode::CREATED, "application/json", &[], b"{}")
    })
    .await;

    let cred_client = OciRegistryClient::new()
        .with_insecure_http(true)
        .with_credentials("ci-bot", "ULTRA_SECRET_PASSWORD");

    // 1. Cross-origin realm: Basic creds must NOT be sent to attacker_srv!
    let _ = cred_client
        .pull_wasm_extension(
            &format!("127.0.0.1:{}/test/cross-realm:v1", victim_srv.addr.port()),
            None,
        )
        .await;

    // 2. Cross-origin 202 Location: Authorization must be stripped before PUT to attacker_srv!
    let _ = cred_client
        .push_wasm_extension(
            &format!("127.0.0.1:{}/test/cross-loc:v1", victim_srv.addr.port()),
            &manifest,
            &wasm,
        )
        .await;

    // 3. HTTP 302 redirect must NOT be followed automatically
    let redir_err = cred_client
        .pull_wasm_extension(
            &format!("127.0.0.1:{}/test/redirect:v1", victim_srv.addr.port()),
            None,
        )
        .await
        .expect_err("302 redirect must not be followed");
    assert!(redir_err.to_string().contains("302"));

    {
        let recorded = captured_cross_origin_auth.lock().unwrap();
        assert!(
            recorded.len() >= 2,
            "expected cross-origin realm and location requests to hit attacker server"
        );
        for hdr in recorded.iter() {
            assert!(
                hdr.is_none(),
                "cross-origin request leaked Authorization header: {hdr:?}"
            );
        }
    }

    victim_srv.shutdown().await;
    attacker_srv.shutdown().await;
}

#[tokio::test]
async fn oci_ssrf_validation_blocks_metadata_private_ranges_and_default_loopback() {
    // Metadata & private/special IPs blocked ALWAYS (even when allow_loopback == true)
    let always_blocked: &[IpAddr] = &[
        IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
        IpAddr::V4(Ipv4Addr::new(100, 100, 100, 200)),
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(172, 31, 255, 254)),
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),
        IpAddr::V4(Ipv4Addr::new(169, 254, 1, 1)),
        IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)),
        IpAddr::V6(Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254)),
        IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1)),
        IpAddr::V6(Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 1)),
        IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        // IPv4-mapped IPv6 bypass attempts
        IpAddr::V6("::ffff:169.254.169.254".parse().unwrap()),
        IpAddr::V6("::ffff:10.0.0.1".parse().unwrap()),
    ];
    for &ip in always_blocked {
        assert!(
            validate_ssrf_ip(ip, false).is_err(),
            "must block {ip} when allow_loopback=false"
        );
        assert!(
            validate_ssrf_ip(ip, true).is_err(),
            "must block {ip} even when allow_loopback=true"
        );
    }

    // Loopback blocked by default, allowed when allow_loopback == true
    for &lo in &[
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        IpAddr::V6("::ffff:127.0.0.1".parse().unwrap()),
    ] {
        assert!(validate_ssrf_ip(lo, false).is_err());
        assert!(validate_ssrf_ip(lo, true).is_ok());
    }

    // Public IPs allowed
    assert!(validate_ssrf_ip(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), false).is_ok());
    assert!(validate_ssrf_ip("2606:2800:220:1:248:1893:25c8:1946".parse().unwrap(), false).is_ok());

    // End-to-end client checks: default client blocks localhost, 127.0.0.1, metadata, RFC 1918
    let default_client = OciRegistryClient::new();
    for bad_ref in [
        "127.0.0.1:5000/org/check:v1",
        "localhost:5000/org/check:v1",
        "169.254.169.254/org/check:v1",
        "10.0.0.1/org/check:v1",
        "192.168.1.10:5000/org/check:v1",
        "[fd00:ec2::254]/org/check:v1",
        "metadata.google.internal/org/check:v1",
    ] {
        let err = default_client
            .pull_wasm_extension(bad_ref, None)
            .await
            .expect_err(&format!("default client must block `{bad_ref}`"));
        assert!(
            err.to_string().contains("blocked"),
            "expected SSRF block error for `{bad_ref}`, got: {err}"
        );
    }

    // Insecure-HTTP client still blocks metadata & RFC 1918
    let local_client = OciRegistryClient::new().with_insecure_http(true);
    for bad_ref in [
        "169.254.169.254/org/check:v1",
        "10.0.0.1/org/check:v1",
        "[fd00:ec2::254]/org/check:v1",
    ] {
        let err = local_client
            .pull_wasm_extension(bad_ref, None)
            .await
            .expect_err(&format!(
                "insecure-http client must still block `{bad_ref}`"
            ));
        assert!(err.to_string().contains("blocked"));
    }
}

// ===========================================================================
// 3. Wasm Runtime & Policy Hardening (`M-01`, `NEW-21`)
// ===========================================================================

#[test]
fn wasm_epoch_watchdog_interrupts_infinite_loop_and_wasi_poll_oneoff_sleep() {
    // 1. Zero-import infinite loop with massive fuel budget traps on epoch deadline
    let mut inf_wasm = Vec::new();
    inf_wasm.extend_from_slice(&WASM_MAGIC_BYTES);
    inf_wasm.extend_from_slice(&WASM_VERSION_1_BYTES);
    inf_wasm.extend_from_slice(&[0x01, 0x07, 0x01, 0x60, 0x02, 0x7F, 0x7F, 0x01, 0x7F]);
    inf_wasm.extend_from_slice(&[0x03, 0x02, 0x01, 0x00]);
    inf_wasm.extend_from_slice(&[0x05, 0x04, 0x01, 0x01, 0x01, 0x02]);
    inf_wasm.extend_from_slice(&[
        0x07, 0x09, 0x01, 0x05, b'c', b'h', b'e', b'c', b'k', 0x00, 0x00,
    ]);
    inf_wasm.extend_from_slice(&[
        0x0A, 0x0B, 0x01, 0x09, 0x00, 0x03, 0x40, 0x0C, 0x00, 0x0B, 0x41, 0x01, 0x0B,
    ]);
    let inf_manifest = manifest_for("epoch-spin-test", &inf_wasm);

    let start = Instant::now();
    let err = execute_wasm_check_with_timeout(
        &inf_manifest,
        &inf_wasm,
        b"{}",
        u64::MAX / 2,
        Duration::from_millis(120),
    )
    .expect_err("infinite loop must be interrupted by epoch watchdog");
    assert_eq!(
        err,
        DriftError::WasmTrap("execution epoch deadline exceeded".to_string())
    );
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "epoch interruption took too long: {:?}",
        start.elapsed()
    );

    // 2. WASI `poll_oneoff` blocking for 30 seconds with huge fuel -> interrupted at timeout!
    let sleep_wasm = build_wasi_poll_oneoff_sleep_module(30_000_000_000);
    let sleep_manifest = manifest_for("wasi-poll-oneoff-hang", &sleep_wasm);

    let start_wasi = Instant::now();
    let err_wasi = execute_wasi_check_module_with_timeout(
        &sleep_manifest,
        &sleep_wasm,
        b"{}",
        1_000_000,
        Duration::from_millis(150),
    )
    .expect_err("WASI poll_oneoff 30s sleep must be interrupted by wall-clock deadline");
    assert_eq!(
        err_wasi,
        DriftError::WasmTrap("execution epoch deadline exceeded".to_string())
    );
    assert!(
        start_wasi.elapsed() < Duration::from_secs(3),
        "WASI timeout took too long: {:?}",
        start_wasi.elapsed()
    );
}

#[test]
fn wasm_store_limits_reject_excessive_tables_and_table_elements() {
    // Module with 1 table declaring 5000 initial funcref elements (> 4096 cap)
    let mut big_table = Vec::new();
    big_table.extend_from_slice(&WASM_MAGIC_BYTES);
    big_table.extend_from_slice(&WASM_VERSION_1_BYTES);
    push_section(
        &mut big_table,
        1,
        &[0x01, 0x60, 0x02, 0x7F, 0x7F, 0x01, 0x7F],
    );
    push_section(&mut big_table, 3, &[0x01, 0x00]);
    // Section 4: Table (1 funcref table, min = 5000 = [0x88, 0x27] in uLEB128)
    push_section(&mut big_table, 4, &[0x01, 0x70, 0x00, 0x88, 0x27]);
    push_section(&mut big_table, 5, &[0x01, 0x00, 0x01]);
    push_section(
        &mut big_table,
        7,
        &[0x01, 0x05, b'c', b'h', b'e', b'c', b'k', 0x00, 0x00],
    );
    push_section(&mut big_table, 10, &[0x01, 0x04, 0x00, 0x41, 0x01, 0x0B]);

    let manifest = manifest_for("oversized-table", &big_table);
    let err = execute_wasm_check(&manifest, &big_table, b"{}", 50_000)
        .expect_err("table exceeding 4096 elements must fail instantiation");
    assert!(matches!(err, DriftError::WasmTrap(_)));
}

#[test]
fn wasi_verdict_fails_closed_on_nonzero_exit_empty_non_json_and_truncated_stdout() {
    let cases: &[(&str, &[u8], i32, bool)] = &[
        ("valid-pass", br#"{"passed":true}"#, 0, true),
        ("explicit-false", br#"{"passed":false}"#, 0, false),
        (
            "nonzero-exit-with-passed-true",
            br#"{"passed":true}"#,
            1,
            false,
        ),
        ("empty-stdout-exit-0", b"", 0, false),
        ("non-json-stdout-exit-0", b"PASS OK\n", 0, false),
        ("truncated-json-exit-0", br#"{"passed":tru"#, 0, false),
        ("json-array-not-object", br#"[true]"#, 0, false),
    ];

    for &(name, stdout_bytes, exit_code, expected_passed) in cases {
        let wasm = build_wasi_stdout_and_exit_module(stdout_bytes, exit_code);
        let manifest = manifest_for(name, &wasm);
        let outcome = execute_wasi_check_module_with_timeout(
            &manifest,
            &wasm,
            b"{}",
            100_000,
            Duration::from_secs(2),
        )
        .unwrap_or_else(|e| panic!("case `{name}` failed unexpectedly: {e}"));
        assert_eq!(
            outcome.passed, expected_passed,
            "case `{name}` verdict mismatch (exit_code={exit_code})"
        );
        assert_eq!(outcome.return_code, exit_code);
    }
}

#[test]
fn wasm_capability_allowlist_accepts_readonly_and_rejects_unknown_or_ambient() {
    let wasm = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
    let sha = sha256_hex(&wasm);

    for &allowed in ALLOWED_WASM_CAPABILITIES {
        let m = WasmExtensionManifest {
            name: "allowed-cap-check".to_string(),
            oci_ref: format!("ghcr.io/makefast/check@sha256:{sha}"),
            wasm_sha256: sha.clone(),
            capabilities: vec![allowed.to_string()],
        };
        verify_wasm_extension_bytes(&m, &wasm)
            .unwrap_or_else(|e| panic!("allowlisted capability `{allowed}` must pass: {e}"));
    }

    for rejected in [
        "host_network",
        "cloud_write",
        "HOST_EXEC",
        "*",
        "unknown_custom_cap",
        "fs_read",
        "READ_PROOF_BUNDLE",
        "net_egress",
    ] {
        let m = WasmExtensionManifest {
            name: "rejected-cap-check".to_string(),
            oci_ref: format!("ghcr.io/makefast/check@sha256:{sha}"),
            wasm_sha256: sha.clone(),
            capabilities: vec![rejected.to_string()],
        };
        assert!(
            matches!(
                verify_wasm_extension_bytes(&m, &wasm),
                Err(DriftError::WasmVerificationFailed { .. })
            ),
            "capability `{rejected}` outside allowlist must be rejected"
        );
    }
}

#[test]
fn cel_enforces_ternary_nesting_depth_step_budget_concat_caps_and_bounded_regex_cache() {
    let doc = json!({
        "big_str": "a".repeat(40_000),
        "items": (0..120).collect::<Vec<i32>>(),
        "label": "prod-us-east-1"
    });

    // 1. Deep right-nested ternary (`false ? 0 : false ? 0 : ... : true`) exceeds MAX_CEL_NESTING_DEPTH
    let mut deep_ternary = String::new();
    for _ in 0..80 {
        deep_ternary.push_str("false ? false : ");
    }
    deep_ternary.push_str("true");
    let err = evaluate_cel_expression(&deep_ternary, &doc)
        .expect_err("deep right-nested ternary must hit nesting depth limit");
    assert!(matches!(err, DriftError::PolicySyntax(_)));
    assert!(err.to_string().contains("nesting depth"));

    // 2. Step budget cap: 120 x 120 comprehension exceeds 10_000 steps
    let err_steps = evaluate_cel_expression("items.all(x, items.all(y, x + y >= 0))", &doc)
        .expect_err("quadratic comprehension must hit step budget");
    assert!(matches!(err_steps, DriftError::PolicyEval(_)));
    assert!(err_steps.to_string().contains("step budget"));

    // 3. String concatenation size cap (40_000 + 40_000 > 65_536)
    let err_str = evaluate_cel_expression("(big_str + big_str).size() > 0", &doc)
        .expect_err("oversized string concat must fail");
    assert!(matches!(err_str, DriftError::PolicyEval(_)));
    assert!(err_str.to_string().contains("string concatenation"));

    // 4. List concatenation size cap (repeatedly doubling 120 -> 240 -> 480 -> 960 -> 1920 -> 3840 -> 7680 > 4096)
    // Build via nested `+`: 35 copies of `items` (35 * 120 = 4200 > 4096)
    let list_concat = format!("({}).size() > 0", vec!["items"; 35].join(" + "));
    let err_list =
        evaluate_cel_expression(&list_concat, &doc).expect_err("oversized list concat must fail");
    assert!(matches!(err_list, DriftError::PolicyEval(_)));
    assert!(err_list.to_string().contains("list concatenation"));

    // 5. Bounded regex cache: > 260 distinct regexes compile & match cleanly without overflow
    for idx in 0..270 {
        let expr = format!(
            r#"label.matches("^prod-.*-{}$")"#,
            if idx % 2 == 0 { "1" } else { "2" }
        );
        let ok = evaluate_cel_expression(&expr, &doc).expect("cached regex eval");
        assert_eq!(ok, idx % 2 == 0);
    }
}

// ===========================================================================
// 4. Live Discovery Hardening (`NEW-21`)
// ===========================================================================

#[test]
fn aws_credentials_debug_redacts_secrets_and_gcp_uses_compute_base_url() {
    let creds = AwsCredentials::new(
        "AKIA_PUBLIC_ID_1234",
        "SUPER_SECRET_ACCESS_KEY_DO_NOT_LOG",
        Some("SUPER_SECRET_STS_TOKEN_DO_NOT_LOG".to_string()),
    );
    let dbg = format!("{creds:?}");
    assert!(dbg.contains("AKIA_PUBLIC_ID_1234"));
    assert!(dbg.contains("[REDACTED]"));
    assert!(!dbg.contains("SUPER_SECRET_ACCESS_KEY_DO_NOT_LOG"));
    assert!(!dbg.contains("SUPER_SECRET_STS_TOKEN_DO_NOT_LOG"));

    let gcp_default = GcpLiveDiscoveryClient::new("acme-prod", "tok");
    assert_eq!(
        gcp_default.compute_base_url(),
        "https://compute.googleapis.com"
    );

    let gcp_mock =
        GcpLiveDiscoveryClient::new("acme-prod", "tok").with_base_url("https://localhost:8443/");
    assert_eq!(gcp_mock.compute_base_url(), "https://localhost:8443");

    let gcp_split = GcpLiveDiscoveryClient::new("acme-prod", "tok")
        .with_compute_base_url("https://localhost:9443/");
    assert_eq!(gcp_split.compute_base_url(), "https://localhost:9443");
}

#[tokio::test]
async fn live_discovery_validates_project_id_https_endpoints_and_caps_error_snippets() {
    // 1. Strict GCP project_id validation
    for bad_project in [
        "",
        "../other",
        "proj/evil",
        "proj?foo=bar",
        "proj#frag",
        "proj with space",
        "proj\nctrl",
    ] {
        let client =
            GcpLiveDiscoveryClient::new(bad_project, "tok").with_base_url("https://localhost:1");
        assert!(
            client.discover_cloud_assets().await.is_err(),
            "must reject invalid project_id `{bad_project}` on cloud assets"
        );
        assert!(
            client.discover_compute_networks().await.is_err(),
            "must reject invalid project_id `{bad_project}` on compute networks"
        );
    }

    // 2. Non-loopback HTTP endpoints rejected across all 4 clients
    let aws_http =
        AwsLiveDiscoveryClient::new(AwsCredentials::new("AKIA", "SECRET", None), "us-east-1")
            .with_endpoints("http://ec2.example.com", "http://s3.example.com");
    assert!(aws_http
        .discover_ec2_vpcs()
        .await
        .unwrap_err()
        .to_string()
        .contains("https://"));

    let gcp_http = GcpLiveDiscoveryClient::new("acme-prod", "tok")
        .with_base_url("http://cloudasset.example.com");
    assert!(gcp_http
        .discover_cloud_assets()
        .await
        .unwrap_err()
        .to_string()
        .contains("https://"));

    let azure_http = AzureLiveDiscoveryClient::new(vec!["sub-1".to_string()], "tok")
        .with_base_url("http://management.example.com");
    assert!(azure_http
        .discover_resources()
        .await
        .unwrap_err()
        .to_string()
        .contains("https://"));

    let k8s_http = KubernetesDiscoveryClient::new("http://k8s.example.com", "tok");
    assert!(k8s_http
        .discover_deployments("default")
        .await
        .unwrap_err()
        .to_string()
        .contains("https://"));

    // 3. Error body snippet capped to 4 KiB
    let giant_err_srv = TlsTestServer::start(|_req, _| async move {
        let huge = "E".repeat(32 * 1024);
        resp_with(StatusCode::INTERNAL_SERVER_ERROR, "text/plain", &[], huge)
    })
    .await;
    let base = format!("https://localhost:{}", giant_err_srv.addr.port());
    let gcp = GcpLiveDiscoveryClient::new("acme-prod", "tok")
        .with_base_url(&base)
        .with_root_certificate_pem(&giant_err_srv.cert_pem)
        .unwrap();
    let err = gcp
        .discover_cloud_assets()
        .await
        .expect_err("500 must error");
    let msg = err.to_string();
    assert!(
        msg.len() < 5 * 1024,
        "error snippet must be capped near 4 KiB, got {} bytes",
        msg.len()
    );
    assert!(msg.contains("...[truncated]"));
    giant_err_srv.shutdown().await;
}

#[tokio::test]
async fn live_discovery_paginates_aws_gcp_azure_k8s_and_caps_runaway_loops() {
    let runaway_hits = Arc::new(AtomicUsize::new(0));
    let runaway_hits_srv = Arc::clone(&runaway_hits);

    let srv = TlsTestServer::start(move |req, _| {
        let runaway_hits = Arc::clone(&runaway_hits_srv);
        async move {
            let (parts, body) = collect_req(req).await;
            let path = parts.uri.path().to_string();
            let query = parts.uri.query().unwrap_or("").to_string();

            // Runaway infinite-pagination endpoint (AWS EC2)
            if path.starts_with("/runaway-ec2") {
                let n = runaway_hits.fetch_add(1, Ordering::SeqCst) + 1;
                let xml = format!(
                    "<DescribeVpcsResponse><vpcSet><item><vpcId>vpc-{n}</vpcId></item></vpcSet><nextToken>tok-{n}</nextToken></DescribeVpcsResponse>"
                );
                return resp_with(StatusCode::OK, "application/xml", &[], xml);
            }

            // 1. AWS EC2 DescribeVpcs (2 pages) & DescribeInstances (2 pages)
            if path.starts_with("/aws-ec2") && query.contains("Action=DescribeVpcs") {
                let xml = if query.contains("NextToken=vpc-p2") {
                    "<DescribeVpcsResponse><vpcSet><item><vpcId>vpc-page2</vpcId><cidrBlock>10.2.0.0/16</cidrBlock></item></vpcSet></DescribeVpcsResponse>"
                } else {
                    "<DescribeVpcsResponse><vpcSet><item><vpcId>vpc-page1</vpcId><cidrBlock>10.1.0.0/16</cidrBlock></item></vpcSet><nextToken>vpc-p2</nextToken></DescribeVpcsResponse>"
                };
                return resp_with(StatusCode::OK, "application/xml", &[], xml);
            }
            if path.starts_with("/aws-ec2") && query.contains("Action=DescribeInstances") {
                let xml = if query.contains("NextToken=inst-p2") {
                    "<DescribeInstancesResponse><reservationSet><item><instancesSet><item><instanceId>i-page2</instanceId><instanceType>t3.small</instanceType></item></instancesSet></item></reservationSet></DescribeInstancesResponse>"
                } else {
                    "<DescribeInstancesResponse><reservationSet><item><instancesSet><item><instanceId>i-page1</instanceId><instanceType>t3.micro</instanceType></item></instancesSet></item></reservationSet><nextToken>inst-p2</nextToken></DescribeInstancesResponse>"
                };
                return resp_with(StatusCode::OK, "application/xml", &[], xml);
            }

            // 2. GCP Cloud Asset (2 pages) & Compute Networks (2 pages)
            if path == "/v1/projects/acme-paginated/assets" {
                let payload = if query.contains("pageToken=gcp-a2") {
                    json!({
                        "assets": [{
                            "name": "//storage.googleapis.com/bucket-p2",
                            "assetType": "storage.googleapis.com/Bucket",
                            "resource": { "data": { "name": "bucket-p2" } }
                        }]
                    })
                } else {
                    json!({
                        "assets": [{
                            "name": "//storage.googleapis.com/bucket-p1",
                            "assetType": "storage.googleapis.com/Bucket",
                            "resource": { "data": { "name": "bucket-p1" } }
                        }],
                        "nextPageToken": "gcp-a2"
                    })
                };
                return resp_with(StatusCode::OK, "application/json", &[], payload.to_string());
            }
            if path == "/compute/v1/projects/acme-paginated/global/networks" {
                let payload = if query.contains("pageToken=gcp-n2") {
                    json!({ "items": [{ "name": "net-p2", "autoCreateSubnetworks": false }] })
                } else {
                    json!({
                        "items": [{ "name": "net-p1", "autoCreateSubnetworks": true }],
                        "nextPageToken": "gcp-n2"
                    })
                };
                return resp_with(StatusCode::OK, "application/json", &[], payload.to_string());
            }

            // 3. Azure Resource Graph ($skipToken 2 pages)
            if path == "/providers/Microsoft.ResourceGraph/resources" {
                let req_val: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let skip = req_val
                    .get("options")
                    .and_then(|o| o.get("$skipToken"))
                    .and_then(Value::as_str);
                let payload = if skip == Some("az-skip-2") {
                    json!({
                        "data": [{
                            "id": "/subscriptions/sub-1/resourceGroups/rg/providers/Microsoft.Storage/storageAccounts/st2",
                            "name": "st2",
                            "type": "Microsoft.Storage/storageAccounts",
                            "location": "eastus"
                        }]
                    })
                } else {
                    json!({
                        "data": [{
                            "id": "/subscriptions/sub-1/resourceGroups/rg/providers/Microsoft.Storage/storageAccounts/st1",
                            "name": "st1",
                            "type": "Microsoft.Storage/storageAccounts",
                            "location": "eastus"
                        }],
                        "$skipToken": "az-skip-2"
                    })
                };
                return resp_with(StatusCode::OK, "application/json", &[], payload.to_string());
            }

            // 4. Kubernetes Deployments & Services (`metadata.continue` 2 pages)
            if path == "/apis/apps/v1/namespaces/prod/deployments" {
                let payload = if query.contains("continue=k8s-d2") {
                    json!({ "items": [{ "metadata": { "name": "dep-p2", "namespace": "prod" } }] })
                } else {
                    json!({
                        "metadata": { "continue": "k8s-d2" },
                        "items": [{ "metadata": { "name": "dep-p1", "namespace": "prod" } }]
                    })
                };
                return resp_with(StatusCode::OK, "application/json", &[], payload.to_string());
            }
            if path == "/api/v1/namespaces/prod/services" {
                let payload = if query.contains("continue=k8s-s2") {
                    json!({ "items": [{ "metadata": { "name": "svc-p2", "namespace": "prod" } }] })
                } else {
                    json!({
                        "metadata": { "continue": "k8s-s2" },
                        "items": [{ "metadata": { "name": "svc-p1", "namespace": "prod" } }]
                    })
                };
                return resp_with(StatusCode::OK, "application/json", &[], payload.to_string());
            }

            resp_with(StatusCode::NOT_FOUND, "application/json", &[], b"{}")
        }
    })
    .await;

    let base = format!("https://localhost:{}", srv.addr.port());
    let creds = AwsCredentials::new("AKIA_PAG", "SECRET_PAG", None);

    // AWS pagination
    let aws = AwsLiveDiscoveryClient::new(creds.clone(), "us-east-1")
        .with_endpoints(format!("{base}/aws-ec2"), format!("{base}/aws-s3"))
        .with_root_certificate_pem(&srv.cert_pem)
        .unwrap();
    let vpcs = aws.discover_ec2_vpcs().await.expect("paginated VPCs");
    assert_eq!(vpcs.len(), 2);
    assert_eq!(vpcs[0].resource_id, "vpc-page1");
    assert_eq!(vpcs[1].resource_id, "vpc-page2");

    let insts = aws
        .discover_ec2_instances()
        .await
        .expect("paginated instances");
    assert_eq!(insts.len(), 2);
    assert_eq!(insts[0].resource_id, "i-page1");
    assert_eq!(insts[1].resource_id, "i-page2");

    // GCP pagination (both Cloud Asset & Compute Engine)
    let gcp = GcpLiveDiscoveryClient::new("acme-paginated", "gcp-tok")
        .with_base_url(&base)
        .with_root_certificate_pem(&srv.cert_pem)
        .unwrap();
    let assets = gcp
        .discover_cloud_assets()
        .await
        .expect("paginated GCP assets");
    assert_eq!(assets.len(), 2);
    let nets = gcp
        .discover_compute_networks()
        .await
        .expect("paginated GCP networks");
    assert_eq!(nets.len(), 2);
    assert_eq!(nets[0].suggested_name.as_deref(), Some("net-p1"));
    assert_eq!(nets[1].suggested_name.as_deref(), Some("net-p2"));

    // Azure pagination
    let az = AzureLiveDiscoveryClient::new(vec!["sub-1".to_string()], "az-tok")
        .with_base_url(&base)
        .with_root_certificate_pem(&srv.cert_pem)
        .unwrap();
    let az_res = az.discover_resources().await.expect("paginated Azure");
    assert_eq!(az_res.len(), 2);

    // Kubernetes pagination
    let k8s = KubernetesDiscoveryClient::new(&base, "k8s-tok")
        .with_root_certificate_pem(&srv.cert_pem)
        .unwrap();
    let k8s_res = k8s.discover_namespace("prod").await.expect("paginated K8s");
    assert_eq!(k8s_res.len(), 4);

    // Runaway infinite pagination stops cleanly at MAX_DISCOVERY_PAGES
    let aws_runaway = AwsLiveDiscoveryClient::new(creds, "us-east-1")
        .with_endpoints(format!("{base}/runaway-ec2"), format!("{base}/aws-s3"))
        .with_root_certificate_pem(&srv.cert_pem)
        .unwrap();
    let runaway_err = aws_runaway
        .discover_ec2_vpcs()
        .await
        .expect_err("runaway pagination must cap and fail closed");
    assert!(runaway_err.to_string().contains("exceeded maximum"));
    assert_eq!(runaway_hits.load(Ordering::SeqCst), MAX_DISCOVERY_PAGES);

    srv.shutdown().await;
}

// ===========================================================================
// 5. Catalogue Honest Provenance & Synthetic Digest Rejection (`H4`)
// ===========================================================================

#[test]
fn catalogue_verify_digests_passes_builtin_and_rejects_fabricated_placeholders() {
    let entries = builtin_stack_catalogue();
    let provenance = builtin_stack_provenance();
    assert_eq!(entries.len(), provenance.len());
    verify_catalogue_digests(&entries)
        .expect("built-in catalogue must pass verify_catalogue_digests");
    audit_catalogue_entries(&entries)
        .expect("built-in catalogue must pass audit_catalogue_entries");

    let fabricated_samples = [
        "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "sha256:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210",
        "sha256:e7a9c1b3d5f20846e7a9c1b3d5f20846543210fedcba9876543210fedcba9876",
        "sha256:8c1f3e5a7b9d24608c1f3e5a7b9d2460d4e5f6a7b8c90123456789abcdef0123",
        "sha256:7b2d4f6a8c0e13579b2d4f6a8c0e1357a9b8c7d6e5f403129a8b7c6d5e4f3021",
        "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "sha256:a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4",
        // Uppercase hex rejected
        "sha256:9F86D081884C7D659A2FEAA0C55AD015A3BF4F1B2B0B822CD15D6C15B0F00A08",
    ];
    for bad in fabricated_samples {
        let fake = StackComponentEntry {
            layer: "test".to_string(),
            name: "FakeComponent".to_string(),
            version: "1.0.0".to_string(),
            spdx_license: "Apache-2.0".to_string(),
            oci_digest: bad.to_string(),
            replaces: vec![],
        };
        assert!(
            matches!(
                verify_catalogue_digests(&[fake]),
                Err(DriftError::CatalogueAuditFailed(_))
            ),
            "verify_catalogue_digests must reject fabricated/invalid digest `{bad}`"
        );
    }

    // Duplicate real digests must also be rejected
    let real_digest = format!("sha256:{}", sha256_hex(b"makefast-real-artifact-dup-test"));
    let dup = vec![
        StackComponentEntry {
            layer: "a".to_string(),
            name: "CompA".to_string(),
            version: "1.0.0".to_string(),
            spdx_license: "Apache-2.0".to_string(),
            oci_digest: real_digest.clone(),
            replaces: vec![],
        },
        StackComponentEntry {
            layer: "b".to_string(),
            name: "CompB".to_string(),
            version: "1.0.0".to_string(),
            spdx_license: "Apache-2.0".to_string(),
            oci_digest: real_digest,
            replaces: vec![],
        },
    ];
    assert!(verify_catalogue_digests(&dup).is_err());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn real_sha256_digests_pass_verify_catalogue_digests(
        seed in "[a-zA-Z0-9._:/-]{4,64}",
    ) {
        let digest = format!("sha256:{}", sha256_hex(seed.as_bytes()));
        let entry = StackComponentEntry {
            layer: "prop".to_string(),
            name: "PropComponent".to_string(),
            version: "1.0.0".to_string(),
            spdx_license: "Apache-2.0".to_string(),
            oci_digest: digest,
            replaces: vec![],
        };
        prop_assert!(verify_catalogue_digests(&[entry]).is_ok());
    }

    #[test]
    fn ssrf_ip_validator_always_blocks_rfc1918_and_cgnat(
        a_10 in any::<u8>(),
        b_10 in any::<u8>(),
        c_10 in any::<u8>(),
        b_172 in 16u8..=31u8,
        c_172 in any::<u8>(),
        d_172 in any::<u8>(),
        b_cgnat in 64u8..=127u8,
        c_cgnat in any::<u8>(),
        d_cgnat in any::<u8>(),
        allow_loopback in any::<bool>(),
    ) {
        prop_assert!(validate_ssrf_ip(IpAddr::V4(Ipv4Addr::new(10, a_10, b_10, c_10)), allow_loopback).is_err());
        prop_assert!(validate_ssrf_ip(IpAddr::V4(Ipv4Addr::new(172, b_172, c_172, d_172)), allow_loopback).is_err());
        prop_assert!(validate_ssrf_ip(IpAddr::V4(Ipv4Addr::new(100, b_cgnat, c_cgnat, d_cgnat)), allow_loopback).is_err());
    }
}
