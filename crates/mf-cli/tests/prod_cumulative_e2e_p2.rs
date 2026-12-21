//! Production Cumulative E2E Test #2 (`P1 + P2` Together):
//! - `P2`: Real `rustc --target wasm32-wasip1 -O` compiled WASI policy check -> pushed/pulled via
//!   TLS 1.3 OCI Distribution Spec v1.1 Registry (`401 WWW-Authenticate: Bearer` token realm) +
//!   air-gapped `.tar.gz` bundle export/import + executed in `wasmtime` 49 + `wasmtime-wasi` 49;
//!   live TLS 1.3 AWS SigV4 (`EC2` + `S3`), Azure Resource Graph, and Kubernetes discovery ->
//!   `0-diff` OpenTofu `import` HCL; and live `flagd` OFREP (`sem_ver` + `fractional`) server.
//! - `P1`: Live TLS 1.3 OIDC Discovery + `ES256` JWKS auth on `/api/v1/audit`, `GitHubAppCredentials`
//!   `RS256` installation exchange, and TLS 1.3 GitHub PR proof comment + squash merge.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use bytes::Bytes;
use chrono::Utc;
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_cli::MakefastEngine;
use mf_control::{
    mint_es256_oidc_jwt, AuditListResponse, ControlPlaneConfig, ControlPlaneServer, JwkKey, JwkSet,
    OidcJwksVerifier, OidcTokenClaims,
};
use mf_drift::{
    AzureLiveDiscoveryClient, KubernetesDiscoveryClient, WasmCheckOutcome, WasmExtensionManifest,
    WASM_MAGIC_BYTES, WASM_VERSION_1_BYTES,
};
use mf_forge_mcp::{GitHubAppCredentials, PrApprovalRecord, PROOF_COMMENT_MARKER};
use mf_protocol::{sha256_hex, GateAction, ProofBundleInput, RiskLevel, SqlMigrationLintReport};
use mf_rollout::{
    start_flagd_ofrep_server, FlagEvaluationResult, FlagEvaluator, OfrepBulkEvaluationResponse,
};
use p256::ecdsa::SigningKey as P256SigningKey;
use p256::elliptic_curve::rand_core::OsRng;
use rsa::pkcs8::EncodePrivateKey;
use rsa::RsaPrivateKey;
use serde_json::{json, Value};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

async fn http_req(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, String) {
    let stream = TcpStream::connect(addr).await.expect("connect");
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header("host", format!("127.0.0.1:{}", addr.port()));
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let req = b
        .body(Full::new(Bytes::copy_from_slice(body)))
        .expect("req");
    let resp = sender.send_request(req).await.expect("send");
    let code = resp.status().as_u16();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    (code, String::from_utf8_lossy(&bytes).into_owned())
}

#[derive(Default)]
struct OciStore {
    blobs: HashMap<String, Vec<u8>>,
    manifests: HashMap<String, Vec<u8>>,
    uploads: HashMap<String, Vec<u8>>,
    next_upload: usize,
}

fn compile_rust_wasip1_guest(work_dir: &std::path::Path) -> Vec<u8> {
    let std_src = work_dir.join("guest_std.rs");
    let std_wasm = work_dir.join("guest_std.wasm");
    std::fs::write(
        &std_src,
        r#"
use std::io::Read;
fn main() {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).unwrap();
    if input.contains("zero_diff_ready") {
        println!("{{\"passed\":true}}");
        std::process::exit(0);
    }
    println!("{{\"passed\":false}}");
    std::process::exit(2);
}
"#,
    )
    .unwrap();
    if let Ok(out) = Command::new("rustc")
        .args([
            "--target",
            "wasm32-wasip1",
            "-O",
            std_src.to_str().unwrap(),
            "-o",
            std_wasm.to_str().unwrap(),
        ])
        .output()
    {
        if out.status.success() {
            return std::fs::read(&std_wasm).unwrap();
        }
    }

    let core_src = work_dir.join("guest_core.rs");
    let core_obj = work_dir.join("guest_core.o");
    std::fs::write(
        &core_src,
        r#"
#![feature(no_core, lang_items, auto_traits, intrinsics)]
#![allow(internal_features)]
#![no_core]
#![no_main]

#[lang = "pointee_sized"] pub trait PointeeSized {}
#[lang = "meta_sized"] pub trait MetaSized: PointeeSized {}
#[lang = "sized"] pub trait Sized: MetaSized {}
#[lang = "copy"] pub trait Copy {}
#[lang = "freeze"] unsafe auto trait Freeze {}
#[lang = "sync"] unsafe auto trait Sync {}
impl Copy for u8 {}
impl Copy for usize {}
impl Copy for i32 {}
impl Copy for Ordering {}
impl<T> Copy for *const T {}
impl<T> Copy for *mut T {}
impl<T: Copy, const N: usize> Copy for [T; N] {}
#[lang = "Ordering"]
#[repr(i8)]
pub enum Ordering { Less = 255u8 as i8, Equal = 0, Greater = 1 }
#[rustc_intrinsic] unsafe fn unchecked_add<T>(x: T, y: T) -> T;
#[rustc_intrinsic] unsafe fn offset<P, O>(dst: P, offset: O) -> P;
#[rustc_intrinsic] fn three_way_compare<T: Copy>(lhs: T, rhs: T) -> Ordering;
#[cfg(need_drop_in_place)] #[lang = "drop_in_place"] unsafe fn drop_in_place<T: ?Sized>(_p: *mut T) {}
#[cfg(need_drop_glue)] #[lang = "drop_glue"] unsafe fn drop_glue<T: ?Sized>(_p: &mut T) {}
#[lang = "receiver"] pub trait Receiver {}
impl<T: ?Sized> Receiver for &T {}

#[repr(C)] pub struct Iovec { pub buf: *mut u8, pub buf_len: usize }
#[repr(C)] pub struct Ciovec { pub buf: *const u8, pub buf_len: usize }

#[link(wasm_import_module = "wasi_snapshot_preview1")]
extern "C" {
    fn fd_read(fd: i32, iovs: *const Iovec, iovs_len: usize, nread: *mut usize) -> i32;
    fn fd_write(fd: i32, iovs: *const Ciovec, iovs_len: usize, nwritten: *mut usize) -> i32;
    fn proc_exit(rval: i32) -> !;
}

static PAT: [u8; 15] = *b"zero_diff_ready";
static MSG_PASS: [u8; 16] = *b"{\"passed\":true}\n";
static MSG_FAIL: [u8; 17] = *b"{\"passed\":false}\n";

#[no_mangle]
pub unsafe extern "C" fn _start() {
    let buf_ptr = 4096usize as *mut u8;
    let nread_ptr = 2048usize as *mut usize;
    let nwritten_ptr = 2056usize as *mut usize;
    let iov = Iovec { buf: buf_ptr, buf_len: 16384 };
    *nread_ptr = 0;
    let rc = fd_read(0, &iov as *const Iovec, 1, nread_ptr);
    match rc { 0 => {} _ => proc_exit(2) }
    let n = *nread_ptr;
    let pat_ptr = &PAT as *const [u8; 15] as *const u8;
    let mut found = false;
    let mut i = 0usize;
    while match three_way_compare(unchecked_add(i, 15), n) {
        Ordering::Less | Ordering::Equal => true,
        Ordering::Greater => false,
    } {
        let mut j = 0usize;
        let mut ok = true;
        while match three_way_compare(j, 15) {
            Ordering::Less => true,
            _ => false,
        } {
            let a = *offset(buf_ptr as *const u8, unchecked_add(i, j));
            let b = *offset(pat_ptr, j);
            match three_way_compare(a, b) {
                Ordering::Equal => {
                    j = unchecked_add(j, 1);
                }
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            found = true;
            break;
        }
        i = unchecked_add(i, 1);
    }
    if found {
        let ciov = Ciovec { buf: &MSG_PASS as *const [u8; 16] as *const u8, buf_len: 16 };
        let _ = fd_write(1, &ciov as *const Ciovec, 1, nwritten_ptr);
        proc_exit(0);
    } else {
        let ciov = Ciovec { buf: &MSG_FAIL as *const [u8; 17] as *const u8, buf_len: 17 };
        let _ = fd_write(1, &ciov as *const Ciovec, 1, nwritten_ptr);
        proc_exit(2);
    }
}
"#,
    )
    .unwrap();
    let run_rustc = |extra_args: &[&str]| {
        Command::new("rustc")
            .env("RUSTC_BOOTSTRAP", "1")
            .args([
                "--target",
                "wasm32-wasip1",
                "-O",
                "--emit=obj",
                core_src.to_str().unwrap(),
                "-o",
                core_obj.to_str().unwrap(),
            ])
            .args(extra_args)
            .output()
            .expect("rustc --target wasm32-wasip1 --emit=obj")
    };
    let mut out = run_rustc(&[]);
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.contains("drop_glue") {
            out = run_rustc(&["--cfg", "need_drop_glue"]);
        } else if stderr.contains("drop_in_place") {
            out = run_rustc(&["--cfg", "need_drop_in_place"]);
        }
    }
    assert!(
        out.status.success(),
        "rustc wasm32-wasip1 failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    finalize_wasip1_obj(&std::fs::read(&core_obj).unwrap())
}

fn finalize_wasip1_obj(obj: &[u8]) -> Vec<u8> {
    let mut pos = 8usize;
    let mut type_sec = Vec::new();
    let mut wasi_imports = Vec::new();
    let mut wasi_count = 0u32;
    let mut has_sp = false;
    let mut func_sec = Vec::new();
    let mut datacount_sec = None;
    let mut code_sec = Vec::new();
    let mut data_sec = None;

    while pos < obj.len() {
        let sid = obj[pos];
        pos += 1;
        let (slen, np) = uleb_read(obj, pos);
        pos = np;
        let sec = &obj[pos..pos + slen as usize];
        pos += slen as usize;
        match sid {
            1 => type_sec = sec.to_vec(),
            2 => {
                let (cnt, mut ip) = uleb_read(sec, 0);
                for _ in 0..cnt {
                    let st = ip;
                    let (ml, p1) = uleb_read(sec, ip);
                    let mname = &sec[p1..p1 + ml as usize];
                    let (fl, p2) = uleb_read(sec, p1 + ml as usize);
                    let fname = &sec[p2..p2 + fl as usize];
                    let mut p3 = p2 + fl as usize;
                    let kind = sec[p3];
                    p3 += 1;
                    match kind {
                        0x00 => {
                            let (_, p4) = uleb_read(sec, p3);
                            p3 = p4;
                        }
                        0x02 => {
                            let flags = sec[p3];
                            let (_, mut p4) = uleb_read(sec, p3 + 1);
                            if (flags & 0x01) != 0 {
                                let (_, p5) = uleb_read(sec, p4);
                                p4 = p5;
                            }
                            p3 = p4;
                        }
                        0x03 => p3 += 2,
                        _ => panic!("unexpected import kind"),
                    }
                    ip = p3;
                    if mname == b"env" && fname == b"__stack_pointer" {
                        has_sp = true;
                    } else if mname == b"wasi_snapshot_preview1" && kind == 0x00 {
                        wasi_count += 1;
                        wasi_imports.extend_from_slice(&sec[st..ip]);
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

    let mut out = Vec::new();
    out.extend_from_slice(&WASM_MAGIC_BYTES);
    out.extend_from_slice(&WASM_VERSION_1_BYTES);
    sec_write(&mut out, 1, &type_sec);
    let mut imp = Vec::new();
    uleb_write(wasi_count, &mut imp);
    imp.extend_from_slice(&wasi_imports);
    sec_write(&mut out, 2, &imp);
    sec_write(&mut out, 3, &func_sec);
    sec_write(&mut out, 5, &[0x01, 0x01, 0x02, 0x10]);
    if has_sp {
        sec_write(
            &mut out,
            6,
            &[0x01, 0x7F, 0x01, 0x41, 0x80, 0x80, 0x02, 0x0B],
        );
    }
    let mut exp = Vec::new();
    uleb_write(2, &mut exp);
    uleb_write(6, &mut exp);
    exp.extend_from_slice(b"memory");
    exp.push(0x02);
    uleb_write(0, &mut exp);
    uleb_write(6, &mut exp);
    exp.extend_from_slice(b"_start");
    exp.push(0x00);
    uleb_write(wasi_count, &mut exp);
    sec_write(&mut out, 7, &exp);
    if let Some(dc) = datacount_sec {
        sec_write(&mut out, 12, &dc);
    }
    sec_write(&mut out, 10, &code_sec);
    if let Some(ds) = data_sec {
        sec_write(&mut out, 11, &ds);
    }
    out
}

fn uleb_read(bytes: &[u8], mut pos: usize) -> (u32, usize) {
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

fn uleb_write(mut val: u32, out: &mut Vec<u8>) {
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

fn sec_write(out: &mut Vec<u8>, id: u8, payload: &[u8]) {
    out.push(id);
    uleb_write(payload.len() as u32, out);
    out.extend_from_slice(payload);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prod_cumulative_p2_wasmtime_wasi_oci_tls_sigv4_cloud_flagd_and_p1_oidc_github() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let temp = tempfile::tempdir().expect("tempdir");
    let repo_root = temp.path().join("p2-service");
    std::fs::create_dir_all(&repo_root).expect("mkdir");
    let bin = env!("CARGO_BIN_EXE_makefast");

    // 1. Initialize Makefast non-interactively
    let init = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "init",
            "--name",
            "p2-platform",
            "--mode",
            "ask",
        ])
        .output()
        .expect("init");
    assert!(init.status.success());

    // 2. Compile a real Rust program to `wasm32-wasip1` via `rustc`!
    let wasm_out_path = temp.path().join("policy_guest.wasm");
    let wasm_bytes = compile_rust_wasip1_guest(temp.path());
    std::fs::write(&wasm_out_path, &wasm_bytes).expect("write wasm");
    let wasm_sha = sha256_hex(&wasm_bytes);

    // 3. Stand up unified TLS 1.3 server for OCI v1.1 Registry + AWS SigV4 + Azure + K8s + OIDC + GitHub App
    let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![
        rcgen::KeyUsagePurpose::KeyCertSign,
        rcgen::KeyUsagePurpose::CrlSign,
    ];
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let ca_pem_path = temp.path().join("p2-ca.pem");
    std::fs::write(&ca_pem_path, ca_cert.pem()).unwrap();

    let mut leaf_params =
        rcgen::CertificateParams::new(vec!["localhost".to_string(), "127.0.0.1".to_string()])
            .unwrap();
    leaf_params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    let leaf_key = rcgen::KeyPair::generate().unwrap();
    let leaf_cert = leaf_params.signed_by(&leaf_key, &ca_cert, &ca_key).unwrap();

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls_cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf_cert.der().clone(), ca_cert.der().clone()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(
                leaf_key.serialize_der(),
            )),
        )
        .unwrap();
    tls_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(tls_cfg));

    let oidc_es256_priv = P256SigningKey::random(&mut OsRng);
    let oidc_es256_pub = oidc_es256_priv.verifying_key().to_encoded_point(false);
    let es256_jwk = JwkKey {
        kty: "EC".to_string(),
        kid: Some("p2-ec-key".to_string()),
        alg: Some("ES256".to_string()),
        key_use: Some("sig".to_string()),
        crv: Some("P-256".to_string()),
        n: None,
        e: None,
        x: Some(URL_SAFE_NO_PAD.encode(oidc_es256_pub.x().unwrap().as_slice())),
        y: Some(URL_SAFE_NO_PAD.encode(oidc_es256_pub.y().unwrap().as_slice())),
    };

    let mut rng = rand::thread_rng();
    let gh_app_priv = RsaPrivateKey::new(&mut rng, 2048).unwrap();
    let gh_app_pem = gh_app_priv
        .to_pkcs8_pem(rsa::pkcs8::LineEnding::LF)
        .unwrap()
        .to_string();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tls_port = listener.local_addr().unwrap().port();
    let https_origin = format!("https://localhost:{tls_port}");
    let oci_store = Arc::new(Mutex::new(OciStore::default()));
    let sigv4_hits = Arc::new(AtomicUsize::new(0));
    let gh_merges = Arc::new(AtomicUsize::new(0));

    let oci_ref_store = Arc::clone(&oci_store);
    let sigv4_ref = Arc::clone(&sigv4_hits);
    let merge_ref = Arc::clone(&gh_merges);
    let orig_ref = https_origin.clone();

    let tls_task = tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acc = acceptor.clone();
            let store = Arc::clone(&oci_ref_store);
            let sv4 = Arc::clone(&sigv4_ref);
            let mg = Arc::clone(&merge_ref);
            let orig = orig_ref.clone();
            let jwk = es256_jwk.clone();
            tokio::spawn(async move {
                let Ok(tls_stream) = acc.accept(tcp).await else {
                    return;
                };
                assert_eq!(
                    tls_stream.get_ref().1.protocol_version(),
                    Some(rustls::ProtocolVersion::TLSv1_3)
                );
                let io = TokioIo::new(tls_stream);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let store = Arc::clone(&store);
                    let sv4 = Arc::clone(&sv4);
                    let mg = Arc::clone(&mg);
                    let orig = orig.clone();
                    let jwk = jwk.clone();
                    async move {
                        let method = req.method().clone();
                        let path = req.uri().path().to_string();
                        let query = req.uri().query().unwrap_or("").to_string();
                        let auth = req
                            .headers()
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        let body_bytes = req
                            .into_body()
                            .collect()
                            .await
                            .map(|c| c.to_bytes())
                            .unwrap_or_default();

                        // 1) OCI Registry v2 endpoints with Bearer token realm challenge
                        if path == "/token" {
                            return Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "application/json")
                                    .body(Full::new(Bytes::from(
                                        json!({"token": "oci-registry-live-jwt"}).to_string(),
                                    )))
                                    .unwrap(),
                            );
                        }
                        if path.starts_with("/v2/") {
                            if auth != "Bearer oci-registry-live-jwt" {
                                let challenge = format!(
                                    "Bearer realm=\"{orig}/token\",service=\"registry.acme.io\",scope=\"repository:makefast/wasi-check:pull,push\""
                                );
                                return Ok(Response::builder()
                                    .status(StatusCode::UNAUTHORIZED)
                                    .header("WWW-Authenticate", challenge)
                                    .body(Full::new(Bytes::from_static(b"{}")))
                                    .unwrap());
                            }
                            let mut st = store.lock().unwrap();
                            if method == Method::POST && path.ends_with("/blobs/uploads/") {
                                st.next_upload += 1;
                                let id = format!("up-{}", st.next_upload);
                                st.uploads.insert(id.clone(), Vec::new());
                                let loc =
                                    format!("{orig}/v2/makefast/wasi-check/blobs/uploads/{id}");
                                return Ok(Response::builder()
                                    .status(StatusCode::ACCEPTED)
                                    .header("Location", loc)
                                    .body(Full::new(Bytes::new()))
                                    .unwrap());
                            }
                            if method == Method::PUT && path.contains("/blobs/uploads/") {
                                let digest = query
                                    .split('&')
                                    .find_map(|kv| kv.strip_prefix("digest="))
                                    .unwrap_or("")
                                    .to_string();
                                st.blobs.insert(digest.clone(), body_bytes.to_vec());
                                return Ok(Response::builder()
                                    .status(StatusCode::CREATED)
                                    .header("Docker-Content-Digest", digest)
                                    .body(Full::new(Bytes::new()))
                                    .unwrap());
                            }
                            if method == Method::PUT && path.contains("/manifests/") {
                                let reference = path.rsplit('/').next().unwrap().to_string();
                                let dg = format!("sha256:{}", sha256_hex(&body_bytes));
                                st.manifests.insert(reference, body_bytes.to_vec());
                                st.manifests.insert(dg.clone(), body_bytes.to_vec());
                                return Ok(Response::builder()
                                    .status(StatusCode::CREATED)
                                    .header("Docker-Content-Digest", dg)
                                    .body(Full::new(Bytes::new()))
                                    .unwrap());
                            }
                            if method == Method::GET && path.contains("/manifests/") {
                                let reference = path.rsplit('/').next().unwrap();
                                if let Some(m) = st.manifests.get(reference) {
                                    return Ok(Response::builder()
                                        .status(StatusCode::OK)
                                        .header(
                                            "content-type",
                                            "application/vnd.oci.image.manifest.v1+json",
                                        )
                                        .body(Full::new(Bytes::copy_from_slice(m)))
                                        .unwrap());
                                }
                            }
                            if method == Method::GET && path.contains("/blobs/") {
                                let dg = path.rsplit('/').next().unwrap();
                                if let Some(b) = st.blobs.get(dg) {
                                    return Ok(Response::builder()
                                        .status(StatusCode::OK)
                                        .body(Full::new(Bytes::copy_from_slice(b)))
                                        .unwrap());
                                }
                            }
                        }

                        // 2) Live AWS SigV4 EC2 & S3 Discovery
                        if path == "/" && auth.starts_with("AWS4-HMAC-SHA256 ") {
                            sv4.fetch_add(1, Ordering::Relaxed);
                            let xml = if query.contains("Action=DescribeVpcs") {
                                r#"<DescribeVpcsResponse><vpcSet><item><vpcId>vpc-prod2</vpcId><cidrBlock>10.42.0.0/16</cidrBlock><tagSet><item><key>Name</key><value>prod-p2-vpc</value></item></tagSet></item></vpcSet></DescribeVpcsResponse>"#
                            } else if query.contains("Action=DescribeInstances") {
                                r#"<DescribeInstancesResponse><reservationSet><item><instancesSet><item><instanceId>i-prod2</instanceId><instanceType>c7g.xlarge</instanceType><imageId>ami-p2</imageId><subnetId>subnet-p2</subnetId></item></instancesSet></item></reservationSet></DescribeInstancesResponse>"#
                            } else {
                                r#"<ListAllMyBucketsResult><Buckets><Bucket><Name>acme-p2-state-bucket</Name></Bucket></Buckets></ListAllMyBucketsResult>"#
                            };
                            return Ok(Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/xml")
                                .body(Full::new(Bytes::from_static(xml.as_bytes())))
                                .unwrap());
                        }

                        // 3) Live Azure Resource Graph + Kubernetes API Discovery
                        if path.contains("Microsoft.ResourceGraph/resources") {
                            assert_eq!(auth, "Bearer azure-live-token");
                            let resp = json!({
                                "data": [
                                    {
                                        "id": "/subscriptions/sub-1/resourceGroups/rg-p2/providers/Microsoft.Network/virtualNetworks/vnet-p2",
                                        "name": "vnet-p2",
                                        "type": "microsoft.network/virtualnetworks",
                                        "location": "eastus2",
                                        "resourceGroup": "rg-p2",
                                        "properties": { "addressSpace": { "addressPrefixes": ["10.77.0.0/16"] } }
                                    }
                                ]
                            });
                            return Ok(Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(resp.to_string())))
                                .unwrap());
                        }
                        if path == "/apis/apps/v1/namespaces/prod/deployments" {
                            let resp = json!({
                                "items": [{
                                    "metadata": { "name": "checkout-api", "namespace": "prod" },
                                    "spec": {
                                        "replicas": 3,
                                        "template": { "spec": { "containers": [{ "image": "ghcr.io/acme/checkout:v2" }] } }
                                    }
                                }]
                            });
                            return Ok(Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(resp.to_string())))
                                .unwrap());
                        }
                        if path == "/api/v1/namespaces/prod/services" {
                            let resp = json!({
                                "items": [{
                                    "metadata": { "name": "checkout-svc", "namespace": "prod" },
                                    "spec": { "type": "ClusterIP" }
                                }]
                            });
                            return Ok(Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(resp.to_string())))
                                .unwrap());
                        }

                        // 4) P1 OIDC Discovery + JWKS + GitHub App + PR Merge
                        let (code, val) = match (method, path.as_str()) {
                            (Method::GET, "/.well-known/openid-configuration") => (
                                StatusCode::OK,
                                json!({ "issuer": orig, "jwks_uri": format!("{orig}/jwks.json") }),
                            ),
                            (Method::GET, "/jwks.json") => (
                                StatusCode::OK,
                                serde_json::to_value(JwkSet { keys: vec![jwk] }).unwrap(),
                            ),
                            (Method::POST, "/app/installations/77/access_tokens") => (
                                StatusCode::CREATED,
                                json!({ "token": "ghs_p2_cumulative_tok", "expires_at": "2099-01-01T00:00:00Z" }),
                            ),
                            (Method::GET, p) if p.contains("/comments") => {
                                (StatusCode::OK, json!([]))
                            }
                            (Method::POST, p) if p.contains("/comments") => (
                                StatusCode::CREATED,
                                json!({ "id": 8021, "html_url": "https://github.com/acme/p2/issues/802#issuecomment-8021" }),
                            ),
                            (Method::POST, p) if p.contains("/check-runs") => {
                                (StatusCode::CREATED, json!({ "id": 8022 }))
                            }
                            (Method::PUT, p) if p.ends_with("/merge") => {
                                mg.fetch_add(1, Ordering::Relaxed);
                                (StatusCode::OK, json!({ "merged": true }))
                            }
                            _ => (StatusCode::NOT_FOUND, json!({ "error": "not_found" })),
                        };

                        Ok(Response::builder()
                            .status(code)
                            .header("content-type", "application/json")
                            .body(Full::new(Bytes::from(val.to_string())))
                            .unwrap())
                    }
                });
                let _ = http1::Builder::new().serve_connection(io, svc).await;
            });
        }
    });

    // 4. Push `rustc`-compiled WASI `.wasm` extension to TLS 1.3 OCI Registry, export/import airgap, & pull back!
    let oci_ref = format!("localhost:{tls_port}/makefast/wasi-check:v1.0.0");
    let ext_manifest = WasmExtensionManifest {
        name: "drift-zero-diff-guard".to_string(),
        oci_ref: format!("localhost:{tls_port}/makefast/wasi-check@sha256:{wasm_sha}"),
        wasm_sha256: wasm_sha,
        capabilities: vec!["proof_bundle_read".to_string()],
    };
    let manifest_path = temp.path().join("wasi_manifest.json");
    std::fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&ext_manifest).unwrap(),
    )
    .unwrap();

    let push_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "wasm-check",
            "push-oci",
            "--oci-ref",
            &oci_ref,
            "--manifest",
            manifest_path.to_str().unwrap(),
            "--module",
            wasm_out_path.to_str().unwrap(),
            "--ca-cert",
            ca_pem_path.to_str().unwrap(),
        ])
        .output()
        .expect("push-oci");
    assert!(
        push_out.status.success(),
        "push-oci failed: {}",
        String::from_utf8_lossy(&push_out.stderr)
    );

    // Export air-gapped `.tar.gz` bundle & import it into an air-gapped directory
    let airgap_tgz = temp.path().join("wasi-airgap.tar.gz");
    let airgap_extract = temp.path().join("wasi-airgap-extracted");
    let exp_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "wasm-check",
            "export-airgap",
            "--manifest",
            manifest_path.to_str().unwrap(),
            "--module",
            wasm_out_path.to_str().unwrap(),
            "--archive",
            airgap_tgz.to_str().unwrap(),
        ])
        .output()
        .expect("export-airgap");
    assert!(exp_out.status.success());
    let imp_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "wasm-check",
            "import-airgap",
            "--archive",
            airgap_tgz.to_str().unwrap(),
            "--extract-dir",
            airgap_extract.to_str().unwrap(),
        ])
        .output()
        .expect("import-airgap");
    assert!(imp_out.status.success());

    // Pull from TLS 1.3 OCI Registry into `pulled-oci` layout dir
    let pulled_oci_dir = temp.path().join("pulled-oci");
    let pull_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "wasm-check",
            "pull-oci",
            "--oci-ref",
            &oci_ref,
            "--out-dir",
            pulled_oci_dir.to_str().unwrap(),
            "--ca-cert",
            ca_pem_path.to_str().unwrap(),
        ])
        .output()
        .expect("pull-oci");
    assert!(
        pull_out.status.success(),
        "pull-oci failed: {}",
        String::from_utf8_lossy(&pull_out.stderr)
    );

    // 5. Run live TLS 1.3 AWS SigV4 discovery via `makefast drift --cloud aws --live-endpoint ...`
    let drift_out = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "drift",
            "--cloud",
            "aws",
            "--live-endpoint",
            &https_origin,
            "--aws-region",
            "us-east-1",
            "--aws-access-key",
            "AKIAIOSFODNN7EXAMPLE",
            "--aws-secret-key",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "--ca-cert",
            ca_pem_path.to_str().unwrap(),
        ])
        .output()
        .expect("live aws drift");
    assert!(
        drift_out.status.success(),
        "live aws drift failed: {}",
        String::from_utf8_lossy(&drift_out.stderr)
    );
    assert_eq!(sigv4_hits.load(Ordering::Relaxed), 3);
    let drift_report_path = temp.path().join("aws_drift_report.json");
    std::fs::write(&drift_report_path, &drift_out.stdout).unwrap();
    let drift_json: Value = serde_json::from_slice(&drift_out.stdout).unwrap();
    assert_eq!(drift_json["scanned_resources"].as_u64(), Some(3));
    assert_eq!(drift_json["zero_diff_ready"].as_bool(), Some(true));

    // Also verify Azure Resource Graph + Kubernetes live discovery over TLS 1.3
    let ca_bytes = std::fs::read(&ca_pem_path).unwrap();
    let az_snaps = AzureLiveDiscoveryClient::new(vec!["sub-1".to_string()], "azure-live-token")
        .with_base_url(&https_origin)
        .with_root_certificate_pem(&ca_bytes)
        .unwrap()
        .discover_resources()
        .await
        .expect("Azure live discovery");
    assert_eq!(az_snaps.len(), 1);
    let k8s_snaps = KubernetesDiscoveryClient::new(&https_origin, "k8s-sa-token")
        .with_root_certificate_pem(&ca_bytes)
        .unwrap()
        .discover_namespace("prod")
        .await
        .expect("K8s live discovery");
    assert_eq!(k8s_snaps.len(), 2);

    // 6. Execute the pulled `wasm32-wasip1` policy module via `makefast wasm-check exec --wasi` (`wasmtime` 49)!
    let wasm_exec = Command::new(bin)
        .args([
            "--root",
            repo_root.to_str().unwrap(),
            "--no-prompt",
            "--json",
            "wasm-check",
            "exec",
            "--wasi",
            "--oci-dir",
            pulled_oci_dir.to_str().unwrap(),
            "--input",
            drift_report_path.to_str().unwrap(),
            "--max-fuel",
            "2000000",
        ])
        .output()
        .expect("wasm-check exec --wasi");
    assert!(
        wasm_exec.status.success(),
        "wasm-check exec --wasi failed: {}",
        String::from_utf8_lossy(&wasm_exec.stderr)
    );
    let wasm_outcome: WasmCheckOutcome = serde_json::from_slice(&wasm_exec.stdout).unwrap();
    assert!(wasm_outcome.passed);
    assert!(wasm_outcome.fuel_consumed > 0);

    // 7. Boot `flagd` OFREP server & evaluate `sem_ver` + `fractional` progressive rollout flags!
    let flagd_json = json!({
        "$evaluators": {
            "isProdEngine": {
                "sem_ver": [{ "var": "engineVersion" }, "^", "1.0.0"]
            }
        },
        "flags": {
            "enable-auto-merge": {
                "state": "ENABLED",
                "variants": { "allow": true, "hold": false },
                "defaultVariant": "hold",
                "targeting": {
                    "if": [
                        { "$ref": "isProdEngine" },
                        "allow",
                        "hold"
                    ]
                }
            },
            "canary-cohort": {
                "state": "ENABLED",
                "variants": { "v1": "baseline", "v2": "wasmtime" },
                "defaultVariant": "v1",
                "targeting": {
                    "fractional": [
                        { "var": "targetingKey" },
                        ["v1", 0],
                        ["v2", 100]
                    ]
                }
            }
        }
    })
    .to_string();
    let flag_eval = FlagEvaluator::from_json_str(&flagd_json).expect("FlagEvaluator");
    let ofrep_srv = start_flagd_ofrep_server("127.0.0.1:0".parse().unwrap(), flag_eval)
        .await
        .expect("OFREP server");
    let (ofrep_code, ofrep_body) = http_req(
        ofrep_srv.local_addr(),
        "POST",
        "/ofrep/v1/evaluate/flags/enable-auto-merge",
        &[("content-type", "application/json")],
        &serde_json::to_vec(&json!({
            "context": { "targetingKey": "pr-802", "engineVersion": "1.2.0" }
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(ofrep_code, 200);
    let flag_res: FlagEvaluationResult = serde_json::from_str(&ofrep_body).unwrap();
    assert_eq!(flag_res.value, json!(true));

    let (bulk_code, bulk_body) = http_req(
        ofrep_srv.local_addr(),
        "POST",
        "/ofrep/v1/evaluate/flags",
        &[("content-type", "application/json")],
        &serde_json::to_vec(&json!({
            "context": { "targetingKey": "pr-802", "engineVersion": "1.2.0" }
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(bulk_code, 200);
    let bulk_res: OfrepBulkEvaluationResponse = serde_json::from_str(&bulk_body).unwrap();
    assert_eq!(bulk_res.flags.len(), 2);

    // 8. Verify P1 + P2 together: OIDC JWKS (`ES256`) audit + GitHub App RS256 token + TLS 1.3 PR merge!
    let engine = Arc::new(MakefastEngine::open_or_default(&repo_root).unwrap());
    let jwks_verifier = Arc::new(
        OidcJwksVerifier::new(&https_origin, "makefast-p2-cp")
            .unwrap()
            .with_root_certificate_pem(&ca_bytes)
            .unwrap(),
    );
    let cp = Arc::new(
        ControlPlaneServer::new(
            Arc::clone(engine.job_queue()),
            engine.store_arc(),
            Arc::new(engine.cluster_job_signer()),
            ControlPlaneConfig::default(),
        )
        .with_jwks_verifier(jwks_verifier)
        .with_audit_store(Arc::clone(engine.audit_store()), engine.signer().clone()),
    );
    let cp_handle = cp
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    engine
        .record_audit(
            mf_control::AuditSurface::Cli,
            "sre@acme.io",
            "wasm.check.passed",
            "drift-zero-diff-guard",
            true,
            &json!({"fuel": wasm_outcome.fuel_consumed}),
        )
        .unwrap();
    let now = Utc::now().timestamp();
    let jwt = mint_es256_oidc_jwt(
        &oidc_es256_priv,
        Some("p2-ec-key"),
        &OidcTokenClaims {
            iss: https_origin.clone(),
            sub: "sre@acme.io".to_string(),
            aud: json!("makefast-p2-cp"),
            exp: now + 600,
            iat: Some(now),
            nbf: None,
            email: Some("sre@acme.io".to_string()),
            roles: vec!["admin".to_string()],
        },
    )
    .unwrap();
    let (aud_code, aud_raw) = http_req(
        cp_handle.local_addr(),
        "GET",
        "/api/v1/audit",
        &[("Authorization", &format!("Bearer {jwt}"))],
        &[],
    )
    .await;
    assert_eq!(aud_code, 200);
    let aud: AuditListResponse = serde_json::from_str(&aud_raw).unwrap();
    assert!(!aud.entries.is_empty());

    engine
        .store()
        .record_pr_approval(&PrApprovalRecord {
            repo: "acme/p2".to_string(),
            pr_number: 802,
            commit_sha: "802802abcdef8028".to_string(),
            actor_handle: "@sre".to_string(),
            approved: true,
            source: "github".to_string(),
            recorded_at_utc: "2026-11-29T16:15:00Z".to_string(),
        })
        .unwrap();
    let bundle = ProofBundleInput {
        repo: "acme/p2".to_string(),
        pr_number: Some(802),
        base_commit: "ba5e80200001".to_string(),
        candidate_commit: "802802abcdef8028".to_string(),
        change_category: Some("platform".to_string()),
        environment: Some("production".to_string()),
        triggering_actor: "p2-bot".to_string(),
        approving_actor: None,
        tri_fork: None,
        browser: None,
        iac: None,
        sql_lint: Some(SqlMigrationLintReport {
            files_checked: 1,
            statements_checked: 2,
            findings: Vec::new(),
            risk_floor: RiskLevel::Low,
            passed: true,
        }),
        external_signals: vec![mf_protocol::ExternalCheckSignal {
            source: "p2-policy-and-drift-checks".to_string(),
            passed: true,
            raised_risk: None,
            summary: "Wasmtime WASI policy and multi-cloud drift checks passed".to_string(),
        }],
    };
    let (dec, _, council, _, comment_md) = engine
        .prove_evaluate_with_council(
            bundle.clone(),
            None,
            "Codify brownfield AWS/Azure/K8s drift and verify via wasmtime WASI policy",
            "0-diff OpenTofu import verified by WASI check and flagd OFREP",
        )
        .unwrap();
    assert!(council.passed);
    assert_eq!(dec.action, GateAction::AutoMergeAllowed);
    assert!(comment_md.starts_with(PROOF_COMMENT_MARKER));

    let gh_adapter = GitHubAppCredentials::new("554433", &gh_app_pem, &https_origin)
        .unwrap()
        .with_root_certificate_pem(&ca_bytes)
        .unwrap()
        .exchange_installation_token(77)
        .await
        .unwrap();
    gh_adapter
        .upsert_pr_proof_comment("acme/p2", 802, &comment_md)
        .await
        .unwrap();
    gh_adapter
        .publish_check_run("acme/p2", &bundle, &dec, &comment_md)
        .await
        .unwrap();
    assert!(gh_adapter
        .merge_pull_request_if_allowed(
            "acme/p2",
            802,
            "feat(p2): wasmtime + OCI + SigV4 (#802)",
            &dec
        )
        .await
        .unwrap());
    assert_eq!(gh_merges.load(Ordering::Relaxed), 1);

    ofrep_srv.shutdown().await;
    cp_handle.shutdown().await;
    tls_task.abort();
}
