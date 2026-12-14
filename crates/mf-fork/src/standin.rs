//! Fork-scoped HTTP/HTTPS egress stand-in server and AF_UNIX <-> TCP namespace bridge.
//!
//! Answers outbound HTTP origin requests, HTTP forward-proxy requests (`GET http://...`),
//! and HTTPS `CONNECT host:443` tunnels (terminating TLS with an ephemeral fork-local CA
//! generated via `rcgen`), logging every intercepted call as JSONL.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_protocol::{now_utc_rfc3339, ForkStandinRule};
use rcgen::{BasicConstraints, Certificate, CertificateParams, DistinguishedName, IsCa, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde::{Deserialize, Serialize};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;

use crate::ForkError;

/// Maximum HTTP request body size accepted by the stand-in server (16 MiB).
pub const MAX_STANDIN_REQUEST_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_CACHED_LEAF_CERTS: usize = 256;

/// Extracts the bare hostname or IP literal (without brackets or `:port`) from an
/// HTTP authority or `Host` header, properly handling IPv6 literals such as `[::1]:443`.
pub fn extract_authority_host(authority: &str) -> String {
    let trimmed = authority.trim();
    if trimmed.is_empty() {
        return "unknown.invalid".to_string();
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            let inner = &rest[..end];
            if !inner.is_empty() {
                return inner.to_string();
            }
        }
        return "unknown.invalid".to_string();
    }
    // Single colon -> `host:port`; multiple colons -> bare IPv6 address without port.
    if trimmed.matches(':').count() == 1 {
        let host = trimmed.split(':').next().unwrap_or("").trim();
        if !host.is_empty() {
            return host.to_string();
        }
        return "unknown.invalid".to_string();
    }
    trimmed.to_string()
}

/// Matches `host` against a stand-in `host_pattern` using exact match or `.suffix`
/// domain boundary matching (never substring `.contains()`).
pub fn host_matches_pattern(host: &str, pattern: &str) -> bool {
    let norm_host = extract_authority_host(host)
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let norm_pat = pattern.trim().trim_end_matches('.').to_ascii_lowercase();
    if norm_pat.is_empty() {
        return false;
    }
    if norm_pat == "*" {
        return true;
    }
    if let Some(suffix) = norm_pat.strip_prefix("*.") {
        let dotted = format!(".{suffix}");
        return norm_host.ends_with(&dotted) && norm_host.len() > dotted.len();
    }
    if norm_pat.starts_with('.') {
        return norm_host.ends_with(&norm_pat) && norm_host.len() > norm_pat.len();
    }
    norm_host == norm_pat || norm_host.ends_with(&format!(".{norm_pat}"))
}

/// Configuration for the fork-scoped HTTP/HTTPS stand-in server.
#[derive(Debug, Clone)]
pub struct StandinServerConfig {
    pub bind_addr: SocketAddr,
    pub log_path: Option<PathBuf>,
    pub ca_cert_out: Option<PathBuf>,
    pub rules: Vec<ForkStandinRule>,
    /// When `true`, unmatched requests return HTTP `599` instead of default `200` stand-in JSON.
    pub strict_599: bool,
}

/// One intercepted outbound call persisted to `<fork_dir>/.makefast/egress-log.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StandinCallLogEntry {
    pub timestamp_utc: String,
    pub method: String,
    pub host: String,
    pub path: String,
    pub status: u16,
    pub standin: bool,
    pub matched_rule: Option<String>,
}

struct ForkCaMaterial {
    ca_cert: Certificate,
    ca_key: KeyPair,
    ca_cert_pem: String,
    ca_cert_der: Vec<u8>,
}

struct StandinState {
    rules: Vec<ForkStandinRule>,
    strict_599: bool,
    log_path: Option<PathBuf>,
    log_lock: Mutex<()>,
    ca: ForkCaMaterial,
    leaf_tls_cache: Mutex<HashMap<String, TlsAcceptor>>,
}

/// Running in-process handle for a stand-in server.
pub struct StandinServerHandle {
    local_addr: SocketAddr,
    ca_cert_pem: String,
    shutdown_tx: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl StandinServerHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.local_addr)
    }

    pub fn ca_cert_pem(&self) -> &str {
        &self.ca_cert_pem
    }

    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for StandinServerHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Starts the HTTP/HTTPS stand-in server asynchronously on `config.bind_addr`.
pub async fn start_standin_server(
    config: StandinServerConfig,
) -> Result<StandinServerHandle, ForkError> {
    let ca = generate_fork_ca()?;
    if let Some(ca_out) = &config.ca_cert_out {
        if let Some(parent) = ca_out.parent() {
            fs::create_dir_all(parent).map_err(|e| ForkError::io_at(parent, e))?;
        }
        fs::write(ca_out, &ca.ca_cert_pem).map_err(|e| ForkError::io_at(ca_out, e))?;
    }
    if let Some(log_path) = &config.log_path {
        if let Some(parent) = log_path.parent() {
            fs::create_dir_all(parent).map_err(|e| ForkError::io_at(parent, e))?;
        }
        if !log_path.exists() {
            fs::write(log_path, b"").map_err(|e| ForkError::io_at(log_path, e))?;
        }
    }

    let listener = TcpListener::bind(config.bind_addr)
        .await
        .map_err(|e| ForkError::StandinServer(format!("bind {}: {e}", config.bind_addr)))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| ForkError::StandinServer(format!("local_addr: {e}")))?;

    let ca_cert_pem = ca.ca_cert_pem.clone();
    let state = Arc::new(StandinState {
        rules: config.rules,
        strict_599: config.strict_599,
        log_path: config.log_path,
        log_lock: Mutex::new(()),
        ca,
        leaf_tls_cache: Mutex::new(HashMap::new()),
    });

    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                accepted = listener.accept() => {
                    let Ok((stream, _peer)) = accepted else { continue; };
                    let st = Arc::clone(&state);
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let st = Arc::clone(&st);
                            async move { handle_proxy_or_origin_request(req, st).await }
                        });
                        let _ = http1::Builder::new()
                            .preserve_header_case(true)
                            .serve_connection(io, svc)
                            .with_upgrades()
                            .await;
                    });
                }
            }
        }
    });

    Ok(StandinServerHandle {
        local_addr,
        ca_cert_pem,
        shutdown_tx: Some(shutdown_tx),
        task: Some(task),
    })
}

async fn handle_proxy_or_origin_request(
    req: Request<Incoming>,
    state: Arc<StandinState>,
) -> Result<Response<Full<Bytes>>, hyper::Error> {
    if req.method() == Method::CONNECT {
        let authority = req
            .uri()
            .authority()
            .map(|a| a.as_str().to_string())
            .unwrap_or_else(|| "unknown.invalid:443".to_string());
        let host_only = extract_authority_host(&authority);
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            if let Ok(upgraded) = hyper::upgrade::on(req).await {
                if let Ok(acceptor) = get_or_build_leaf_tls_acceptor(&st, &host_only) {
                    let io = TokioIo::new(upgraded);
                    if let Ok(tls_stream) = acceptor.accept(io).await {
                        let tls_io = TokioIo::new(tls_stream);
                        let inner_st = Arc::clone(&st);
                        let host_clone = host_only.clone();
                        let inner_svc = service_fn(move |inner_req: Request<Incoming>| {
                            let inner_st = Arc::clone(&inner_st);
                            let host_clone = host_clone.clone();
                            async move {
                                Ok::<_, hyper::Error>(
                                    respond_standin(inner_req, &inner_st, Some(&host_clone)).await,
                                )
                            }
                        });
                        let _ = http1::Builder::new()
                            .serve_connection(tls_io, inner_svc)
                            .await;
                    }
                }
            }
        });
        return Ok(Response::builder()
            .status(StatusCode::OK)
            .body(Full::new(Bytes::new()))
            .expect("valid CONNECT response"));
    }

    Ok(respond_standin(req, &state, None).await)
}

async fn respond_standin(
    req: Request<Incoming>,
    state: &StandinState,
    tunnel_host: Option<&str>,
) -> Response<Full<Bytes>> {
    let method = req.method().as_str().to_string();
    let uri = req.uri().clone();

    // Support stand-in liveness probe without polluting the outbound call log.
    if uri.path() == "/_makefast/healthz" && tunnel_host.is_none() && uri.authority().is_none() {
        return Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/json")
            .header("x-makefast-standin", "true")
            .body(Full::new(Bytes::from_static(
                br#"{"ok":true,"standin":true}"#,
            )))
            .expect("valid health response");
    }

    let host = tunnel_host
        .map(str::to_string)
        .or_else(|| uri.host().map(str::to_string))
        .or_else(|| {
            req.headers()
                .get(http::header::HOST)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "unknown".to_string());

    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());

    // Drain request body with a strict 16 MiB cap so oversized payloads cannot OOM the stand-in.
    if let Err(err) = Limited::new(req.into_body(), MAX_STANDIN_REQUEST_BODY_BYTES)
        .collect()
        .await
    {
        if err.downcast_ref::<LengthLimitError>().is_some() {
            return Response::builder()
                .status(StatusCode::PAYLOAD_TOO_LARGE)
                .header("content-type", "application/json")
                .header("x-makefast-standin", "true")
                .body(Full::new(Bytes::from(
                    serde_json::json!({
                        "error": "makefast_standin_payload_too_large",
                        "max_bytes": MAX_STANDIN_REQUEST_BODY_BYTES,
                    })
                    .to_string(),
                )))
                .expect("valid 413 response");
        }
    }

    let matched = state.rules.iter().find(|r| {
        let host_ok = host_matches_pattern(&host, &r.host_pattern);
        let path_ok = path.starts_with(&r.path_prefix);
        host_ok && path_ok
    });

    let (status_code, content_type, body_str, matched_label) = if let Some(rule) = matched {
        (
            rule.status,
            rule.content_type.clone(),
            rule.body.clone(),
            Some(format!("{}{}", rule.host_pattern, rule.path_prefix)),
        )
    } else if state.strict_599 {
        (
            599,
            "application/json".to_string(),
            serde_json::json!({
                "error": "makefast_network_sealed_unrecorded_egress",
                "host": host,
                "method": method,
                "path": path,
            })
            .to_string(),
            None,
        )
    } else {
        (
            200,
            "application/json".to_string(),
            serde_json::json!({
                "standin": true,
                "host": host,
                "method": method,
                "path": path,
            })
            .to_string(),
            Some("default-slice2-standin".to_string()),
        )
    };

    append_log_entry(
        state,
        &StandinCallLogEntry {
            timestamp_utc: now_utc_rfc3339(),
            method,
            host,
            path,
            status: status_code,
            standin: true,
            matched_rule: matched_label,
        },
    );

    let status = StatusCode::from_u16(status_code).unwrap_or(StatusCode::OK);
    let mut builder = Response::builder().status(status);
    if let Ok(hv) = HeaderValue::from_str(&content_type) {
        builder = builder.header("content-type", hv);
    }
    builder = builder.header("x-makefast-standin", "true");
    builder
        .body(Full::new(Bytes::from(body_str)))
        .expect("valid stand-in response")
}

fn append_log_entry(state: &StandinState, entry: &StandinCallLogEntry) {
    let Some(path) = &state.log_path else {
        return;
    };
    let Ok(_guard) = state.log_lock.lock() else {
        return;
    };
    if let Ok(line) = serde_json::to_string(entry) {
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{line}");
            let _ = f.flush();
        }
    }
}

fn generate_fork_ca() -> Result<ForkCaMaterial, ForkError> {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let mut dn = DistinguishedName::new();
    dn.push(rcgen::DnType::CommonName, "Makefast Fork Stand-In CA");
    params.distinguished_name = dn;
    let ca_key = KeyPair::generate()
        .map_err(|e| ForkError::StandinServer(format!("generate CA key: {e}")))?;
    let ca_cert = params
        .self_signed(&ca_key)
        .map_err(|e| ForkError::StandinServer(format!("self-sign CA cert: {e}")))?;
    let ca_cert_pem = ca_cert.pem();
    let ca_cert_der = ca_cert.der().to_vec();
    Ok(ForkCaMaterial {
        ca_cert,
        ca_key,
        ca_cert_pem,
        ca_cert_der,
    })
}

fn get_or_build_leaf_tls_acceptor(
    state: &StandinState,
    host: &str,
) -> Result<TlsAcceptor, ForkError> {
    let cache_key = host.to_ascii_lowercase();
    if let Ok(cache) = state.leaf_tls_cache.lock() {
        if let Some(acceptor) = cache.get(&cache_key) {
            return Ok(acceptor.clone());
        }
    }

    let acceptor = build_leaf_tls_acceptor(&state.ca, host)?;
    if let Ok(mut cache) = state.leaf_tls_cache.lock() {
        if cache.len() >= MAX_CACHED_LEAF_CERTS {
            cache.clear();
        }
        cache.insert(cache_key, acceptor.clone());
    }
    Ok(acceptor)
}

fn build_leaf_tls_acceptor(ca: &ForkCaMaterial, host: &str) -> Result<TlsAcceptor, ForkError> {
    let leaf_params = CertificateParams::new(vec![host.to_string()])
        .map_err(|e| ForkError::StandinServer(format!("leaf cert params for `{host}`: {e}")))?;
    let leaf_key = KeyPair::generate()
        .map_err(|e| ForkError::StandinServer(format!("generate leaf key: {e}")))?;
    let leaf_cert = leaf_params
        .signed_by(&leaf_key, &ca.ca_cert, &ca.ca_key)
        .map_err(|e| ForkError::StandinServer(format!("sign leaf cert: {e}")))?;

    let cert_chain = vec![
        CertificateDer::from(leaf_cert.der().to_vec()),
        CertificateDer::from(ca.ca_cert_der.clone()),
    ];
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cfg = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(cert_chain, key_der)
        .map_err(|e| ForkError::StandinServer(format!("rustls ServerConfig: {e}")))?;
    Ok(TlsAcceptor::from(Arc::new(cfg)))
}

/// Bridges an `AF_UNIX` listening socket on the filesystem to a loopback TCP target
/// inside a sealed Linux network namespace (zero veth / zero outbound route).
#[cfg(unix)]
pub async fn run_unix_to_tcp_bridge(
    unix_socket_path: &Path,
    target_tcp: SocketAddr,
) -> Result<(), ForkError> {
    use tokio::net::UnixListener;
    if unix_socket_path.exists() {
        let _ = fs::remove_file(unix_socket_path);
    }
    if let Some(parent) = unix_socket_path.parent() {
        fs::create_dir_all(parent).map_err(|e| ForkError::io_at(parent, e))?;
    }
    let listener =
        UnixListener::bind(unix_socket_path).map_err(|e| ForkError::io_at(unix_socket_path, e))?;
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // Keep the bridge socket strictly owner-only (0o600). When this bridge runs as root
        // inside `sudo ip netns exec`, align socket ownership with the user-owned parent
        // `run_dir` so the unprivileged host-side `tcp-to-unix` bridge can connect cleanly.
        if unsafe { libc::geteuid() } == 0 {
            if let Some(parent) = unix_socket_path.parent() {
                if let Ok(pmeta) = fs::metadata(parent) {
                    let uid = pmeta.uid();
                    let gid = pmeta.gid();
                    if uid != 0 {
                        if let Ok(c_path) = CString::new(unix_socket_path.as_os_str().as_bytes()) {
                            let _ = unsafe { libc::chown(c_path.as_ptr(), uid, gid) };
                        }
                    }
                }
            }
        }
        fs::set_permissions(unix_socket_path, fs::Permissions::from_mode(0o600))
            .map_err(|e| ForkError::io_at(unix_socket_path, e))?;
    }
    loop {
        let (mut unix_stream, _) = listener
            .accept()
            .await
            .map_err(|e| ForkError::io_at(unix_socket_path, e))?;
        tokio::spawn(async move {
            if let Ok(mut tcp_stream) = TcpStream::connect(target_tcp).await {
                let _ = tokio::io::copy_bidirectional(&mut unix_stream, &mut tcp_stream).await;
            }
        });
    }
}

/// Bridges a host loopback TCP listener (`127.0.0.1:<port>`) to an `AF_UNIX` socket
/// served by `run_unix_to_tcp_bridge` inside the sealed fork namespace.
#[cfg(unix)]
pub async fn run_tcp_to_unix_bridge(
    listen_tcp: SocketAddr,
    unix_socket_path: &Path,
) -> Result<(), ForkError> {
    use tokio::net::UnixStream;
    let listener = TcpListener::bind(listen_tcp)
        .await
        .map_err(|e| ForkError::StandinServer(format!("bridge bind {listen_tcp}: {e}")))?;
    let sock = unix_socket_path.to_path_buf();
    loop {
        let (mut tcp_stream, _) = listener
            .accept()
            .await
            .map_err(|e| ForkError::StandinServer(format!("bridge accept: {e}")))?;
        let sock_clone = sock.clone();
        tokio::spawn(async move {
            if let Ok(mut unix_stream) = UnixStream::connect(&sock_clone).await {
                let _ = tokio::io::copy_bidirectional(&mut tcp_stream, &mut unix_stream).await;
            }
        });
    }
}
