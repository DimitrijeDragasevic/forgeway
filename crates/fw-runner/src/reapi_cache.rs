//! Bazel Remote Execution API (REAPI v2) Content-Addressable Build Cache Server
//! and deterministic HTTP recording/replay proxy (`product-plan.md §3.5, §8`).
//!
//! Security properties:
//! - Content-addressed storage (`blobs/sha256/<hex>`) with strict SHA-256 + byte-length
//!   verification on **every** write and read (`MAX_REAPI_BLOB_BYTES = 64 MiB`).
//! - Atomic temporary-file + `rename` writes so concurrent readers never observe partial blobs.
//! - SQLite WAL `reapi_action_cache` table storing serialized `ActionResult` manifests, verifying
//!   every referenced output digest exists and passes SHA-256 verification in CAS before persisting.
//! - Cacheract-class PR cache-poisoning defense: `read_only_for_untrusted: bool` OR request
//!   header `X-Forgeway-Untrusted-Trigger: true` rejects all `PUT`/`POST` cache mutations with
//!   `403 Forbidden` while continuing to serve read-only cache hits.

use std::collections::{BTreeMap, HashSet};
use std::convert::Infallible;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use bytes::Bytes;
use fw_protocol::{now_utc_rfc3339, sha256_hex};
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch, Semaphore};
use tokio::task::{JoinHandle, JoinSet};

use crate::crypto::constant_time_str_eq;
use crate::RunnerError;

/// Maximum permitted REAPI CAS / ActionCache blob size (`64 MiB`).
pub const MAX_REAPI_BLOB_BYTES: usize = 64 * 1024 * 1024;

/// Maximum number of digests/items accepted in a single `findMissingBlobs` or `batchUpdateBlobs` request.
pub const MAX_REAPI_BATCH_ITEMS: usize = 512;

/// Maximum concurrent client connections accepted by REAPI / proxy HTTP servers.
pub const MAX_REAPI_CONCURRENT_CONNECTIONS: usize = 128;

/// Maximum time allowed for a client to finish sending HTTP/1.1 request headers.
pub const REAPI_HEADER_READ_TIMEOUT_SECS: u64 = 10;

/// Request header marking an untrusted PR / fork workflow trigger; when set to `true` (or `1`),
/// all `PUT` / `POST` cache writes are rejected with `403 Forbidden`.
pub const UNTRUSTED_TRIGGER_HEADER: &str = "x-forgeway-untrusted-trigger";

static REAPI_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn deserialize_u64_or_string<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum NumOrStr {
        Num(u64),
        Str(String),
    }

    match NumOrStr::deserialize(deserializer)? {
        NumOrStr::Num(n) => Ok(n),
        NumOrStr::Str(s) => s.trim().parse::<u64>().map_err(serde::de::Error::custom),
    }
}

/// REAPI v2 `Digest` (`{ hash, size_bytes }`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ReapiDigest {
    pub hash: String,
    #[serde(
        alias = "sizeBytes",
        default,
        deserialize_with = "deserialize_u64_or_string"
    )]
    pub size_bytes: u64,
}

/// REAPI v2 `OutputFile` entry inside an [`ReapiActionResult`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReapiOutputFile {
    pub path: String,
    pub digest: ReapiDigest,
    #[serde(default, alias = "isExecutable")]
    pub is_executable: bool,
}

/// REAPI v2 `ActionResult` manifest stored in the SQLite WAL `reapi_action_cache` table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReapiActionResult {
    #[serde(default, alias = "outputFiles")]
    pub output_files: Vec<ReapiOutputFile>,
    #[serde(default, alias = "exitCode")]
    pub exit_code: i32,
    #[serde(
        default,
        alias = "stdoutDigest",
        skip_serializing_if = "Option::is_none"
    )]
    pub stdout_digest: Option<ReapiDigest>,
    #[serde(
        default,
        alias = "stderrDigest",
        skip_serializing_if = "Option::is_none"
    )]
    pub stderr_digest: Option<ReapiDigest>,
    #[serde(default, alias = "stdoutRaw", skip_serializing_if = "Option::is_none")]
    pub stdout_raw_base64: Option<String>,
    #[serde(default, alias = "stderrRaw", skip_serializing_if = "Option::is_none")]
    pub stderr_raw_base64: Option<String>,
}

/// Request body for `POST /v2/{instance}/cas:findMissingBlobs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindMissingBlobsRequest {
    #[serde(default, alias = "blobDigests")]
    pub blob_digests: Vec<ReapiDigest>,
}

/// Response body for `POST /v2/{instance}/cas:findMissingBlobs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindMissingBlobsResponse {
    pub missing_blob_digests: Vec<ReapiDigest>,
}

/// Single entry for `POST /v2/{instance}/cas:batchUpdateBlobs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchUpdateBlobRequestEntry {
    pub digest: ReapiDigest,
    pub data_base64: String,
}

/// Request body for `POST /v2/{instance}/cas:batchUpdateBlobs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchUpdateBlobsRequest {
    #[serde(default)]
    pub requests: Vec<BatchUpdateBlobRequestEntry>,
}

/// Per-blob status returned by `POST /v2/{instance}/cas:batchUpdateBlobs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchUpdateBlobResponseEntry {
    pub digest: ReapiDigest,
    pub status_code: u16,
}

/// Response body for `POST /v2/{instance}/cas:batchUpdateBlobs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchUpdateBlobsResponse {
    pub responses: Vec<BatchUpdateBlobResponseEntry>,
}

/// Configuration for [`ReapiCacheServer`].
#[derive(Clone)]
pub struct ReapiCacheConfig {
    pub storage_root: PathBuf,
    pub read_only_for_untrusted: bool,
    /// Optional Bearer authentication token required on all cache mutations (`PUT` / `POST`).
    /// When omitted, mutations are only permitted from direct loopback peers on a loopback-bound
    /// listener without proxy-forwarding or untrusted-trigger headers; non-loopback or proxied
    /// mutations always fail closed with `403 Forbidden` unless a valid `write_auth_token` is set.
    pub write_auth_token: Option<String>,
}

impl std::fmt::Debug for ReapiCacheConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReapiCacheConfig")
            .field("storage_root", &self.storage_root)
            .field("read_only_for_untrusted", &self.read_only_for_untrusted)
            .field(
                "write_auth_token",
                &self.write_auth_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl ReapiCacheConfig {
    /// Creates a [`ReapiCacheConfig`] rooted at `storage_root`.
    ///
    /// Untrusted mutations (any request carrying `X-Forgeway-Untrusted-Trigger: true`, any
    /// non-loopback or proxied connection without a configured `write_auth_token`, or any server
    /// started with `read_only_for_untrusted = true`) are rejected fail-closed with `403 Forbidden`.
    pub fn new(storage_root: impl Into<PathBuf>) -> Self {
        Self {
            storage_root: storage_root.into(),
            read_only_for_untrusted: false,
            write_auth_token: None,
        }
    }

    /// Creates a strictly read-only [`ReapiCacheConfig`] (`read_only_for_untrusted = true`)
    /// suitable for untrusted PR sandboxes.
    pub fn read_only(storage_root: impl Into<PathBuf>) -> Self {
        Self {
            storage_root: storage_root.into(),
            read_only_for_untrusted: true,
            write_auth_token: None,
        }
    }

    /// Sets `read_only_for_untrusted` on the server configuration.
    pub fn with_read_only_for_untrusted(mut self, read_only: bool) -> Self {
        self.read_only_for_untrusted = read_only;
        self
    }

    /// Requires `Authorization: Bearer <token>` on every cache mutation (`PUT` / `POST`).
    pub fn with_write_auth_token(mut self, token: impl Into<String>) -> Self {
        let raw = token.into();
        let trimmed = raw.trim();
        self.write_auth_token = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
        self
    }
}

struct ReapiState {
    blobs_dir: PathBuf,
    db: Mutex<Connection>,
    read_only_for_untrusted: bool,
    write_auth_token: Option<String>,
    loopback_bound: bool,
}

/// Running handle to a [`ReapiCacheServer`].
pub struct ReapiCacheServerHandle {
    local_addr: SocketAddr,
    storage_root: PathBuf,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for ReapiCacheServerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReapiCacheServerHandle")
            .field("local_addr", &self.local_addr)
            .field("storage_root", &self.storage_root)
            .finish_non_exhaustive()
    }
}

impl ReapiCacheServerHandle {
    /// Returns the bound TCP socket address.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns the HTTP origin (`http://<addr>`).
    pub fn base_url(&self) -> String {
        format!("http://{}", self.local_addr)
    }

    /// Returns the on-disk storage root containing `blobs/sha256/` and `reapi_action_cache.sqlite3`.
    pub fn storage_root(&self) -> &Path {
        &self.storage_root
    }

    /// Returns the path of a content-addressed CAS blob (`<storage_root>/blobs/sha256/<hash>`).
    pub fn cas_blob_path(&self, sha256_hex_digest: &str) -> PathBuf {
        self.storage_root
            .join("blobs")
            .join("sha256")
            .join(sha256_hex_digest.to_ascii_lowercase())
    }

    /// Gracefully stops the REAPI HTTP server and awaits active connection tasks.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.await;
        }
    }
}

impl Drop for ReapiCacheServerHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            jh.abort();
        }
    }
}

/// Bazel REAPI v2 Content-Addressable Storage (CAS) & ActionCache (AC) HTTP server.
#[derive(Debug, Clone)]
pub struct ReapiCacheServer {
    config: ReapiCacheConfig,
}

impl ReapiCacheServer {
    /// Creates a [`ReapiCacheServer`] with `config`.
    pub fn new(config: ReapiCacheConfig) -> Self {
        Self { config }
    }

    /// Initializes `blobs/sha256/` and the SQLite WAL `reapi_action_cache` database, then binds
    /// and serves REAPI v2 HTTP endpoints on `bind_addr`.
    pub async fn start(self, bind_addr: SocketAddr) -> Result<ReapiCacheServerHandle, RunnerError> {
        verify_non_symlink_storage_root(&self.config.storage_root)?;
        let blobs_dir = self.config.storage_root.join("blobs").join("sha256");
        fs::create_dir_all(&blobs_dir)?;

        let db_path = self.config.storage_root.join("reapi_action_cache.sqlite3");
        let conn = Connection::open(&db_path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;\
             PRAGMA synchronous = NORMAL;\
             PRAGMA foreign_keys = ON;\
             CREATE TABLE IF NOT EXISTS reapi_action_cache (\
                 instance_name TEXT NOT NULL,\
                 action_hash TEXT NOT NULL,\
                 action_size INTEGER NOT NULL,\
                 action_result_json BLOB NOT NULL,\
                 updated_at_utc TEXT NOT NULL,\
                 PRIMARY KEY (instance_name, action_hash, action_size)\
             );",
        )?;

        let listener = TcpListener::bind(bind_addr).await?;
        let local_addr = listener.local_addr()?;

        let state = Arc::new(ReapiState {
            blobs_dir,
            db: Mutex::new(conn),
            read_only_for_untrusted: self.config.read_only_for_untrusted,
            write_auth_token: self.config.write_auth_token,
            loopback_bound: local_addr.ip().is_loopback(),
        });

        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let (conn_shutdown_tx, conn_shutdown_rx) = watch::channel(false);
        let conn_semaphore = Arc::new(Semaphore::new(MAX_REAPI_CONCURRENT_CONNECTIONS));

        let join_handle = tokio::spawn(async move {
            let mut conn_tasks = JoinSet::new();
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => {
                        let _ = conn_shutdown_tx.send(true);
                        break;
                    }
                    Some(_) = conn_tasks.join_next(), if !conn_tasks.is_empty() => {}
                    accepted = listener.accept() => {
                        let Ok((stream, peer_addr)) = accepted else {
                            continue;
                        };
                        let Ok(permit) = Arc::clone(&conn_semaphore).try_acquire_owned() else {
                            drop(stream);
                            continue;
                        };
                        let _ = stream.set_nodelay(true);
                        let io = TokioIo::new(stream);
                        let state = Arc::clone(&state);
                        let mut watch_rx = conn_shutdown_rx.clone();

                        conn_tasks.spawn(async move {
                            let _permit = permit;
                            let svc = service_fn(move |req: Request<Incoming>| {
                                let state = Arc::clone(&state);
                                async move {
                                    Ok::<_, Infallible>(
                                        handle_reapi_request(state, peer_addr, req).await,
                                    )
                                }
                            });

                            let conn = http1::Builder::new()
                                .timer(TokioTimer::new())
                                .header_read_timeout(Duration::from_secs(
                                    REAPI_HEADER_READ_TIMEOUT_SECS,
                                ))
                                .serve_connection(io, svc);
                            tokio::pin!(conn);

                            loop {
                                tokio::select! {
                                    res = conn.as_mut() => {
                                        let _ = res;
                                        break;
                                    }
                                    changed = watch_rx.changed() => {
                                        if changed.is_err() || *watch_rx.borrow() {
                                            conn.as_mut().graceful_shutdown();
                                            let _ = conn.as_mut().await;
                                            break;
                                        }
                                    }
                                }
                            }
                        });
                    }
                }
            }

            while conn_tasks.join_next().await.is_some() {}
        });

        Ok(ReapiCacheServerHandle {
            local_addr,
            storage_root: self.config.storage_root,
            shutdown_tx: Some(shutdown_tx),
            join_handle: Some(join_handle),
        })
    }
}

#[derive(Debug)]
enum ReapiRoute {
    CasBlob {
        hash: String,
        size: usize,
    },
    CasFindMissingBlobs,
    CasBatchUpdateBlobs,
    ActionCache {
        instance: String,
        hash: String,
        size: usize,
    },
}

fn parse_reapi_route(path: &str) -> Result<Option<ReapiRoute>, String> {
    let Some(rest) = path.strip_prefix("/v2/") else {
        return Ok(None);
    };

    if let Some(instance) = rest.strip_suffix("/cas:findMissingBlobs") {
        validate_instance_name(instance)?;
        return Ok(Some(ReapiRoute::CasFindMissingBlobs));
    }

    if let Some(instance) = rest.strip_suffix("/cas:batchUpdateBlobs") {
        validate_instance_name(instance)?;
        return Ok(Some(ReapiRoute::CasBatchUpdateBlobs));
    }

    // Match `/v2/{instance}/cas/{hash}/{size}` or `/v2/{instance}/ac/{hash}/{size}`
    // where `{instance}` may be a single segment or slash-separated logical prefix.
    let segments: Vec<&str> = rest.split('/').collect();
    if segments.len() >= 4 {
        let kind_idx = segments.len() - 3;
        let kind = segments[kind_idx];
        if kind == "cas" || kind == "ac" {
            let instance = segments[..kind_idx].join("/");
            validate_instance_name(&instance)?;
            let hash = validate_sha256_hex(segments[kind_idx + 1])?;
            let size = parse_blob_size(segments[kind_idx + 2])?;
            return if kind == "cas" {
                Ok(Some(ReapiRoute::CasBlob { hash, size }))
            } else {
                Ok(Some(ReapiRoute::ActionCache {
                    instance,
                    hash,
                    size,
                }))
            };
        }
    }

    Ok(None)
}

async fn handle_reapi_request(
    state: Arc<ReapiState>,
    peer_addr: SocketAddr,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    let method = req.method().clone();
    let path = req.uri().path().to_string();

    let route = match parse_reapi_route(&path) {
        Ok(Some(r)) => r,
        Ok(None) => return reapi_error(StatusCode::NOT_FOUND, "unknown REAPI v2 endpoint"),
        Err(msg) => return reapi_error(StatusCode::BAD_REQUEST, msg),
    };

    // Enforce Cacheract-class PR cache-poisoning & unauthenticated-write isolation
    // BEFORE reading write bodies! (`CasFindMissingBlobs` is read-only and never a mutation.)
    let is_mutation = matches!(
        (&method, &route),
        (
            &Method::PUT,
            ReapiRoute::CasBlob { .. } | ReapiRoute::ActionCache { .. }
        ) | (&Method::POST, ReapiRoute::CasBatchUpdateBlobs)
    );

    if is_mutation {
        if state.read_only_for_untrusted || has_untrusted_trigger_header(&req) {
            return reapi_error(
                StatusCode::FORBIDDEN,
                "cache writes are forbidden for untrusted PR triggers (read-only REAPI cache enforced)",
            );
        }
        if let Some(ref expected_token) = state.write_auth_token {
            if !verify_reapi_bearer_header(expected_token, req.headers().get(header::AUTHORIZATION))
            {
                return reapi_error(
                    StatusCode::UNAUTHORIZED,
                    "missing or invalid Authorization: Bearer token for REAPI cache mutation",
                );
            }
        } else if !state.loopback_bound
            || !peer_addr.ip().is_loopback()
            || has_forwarded_headers(&req)
        {
            return reapi_error(
                StatusCode::FORBIDDEN,
                "unauthenticated REAPI cache mutations are forbidden on non-loopback or proxied connections",
            );
        }
    }

    match (method, route) {
        (Method::GET, ReapiRoute::CasBlob { hash, size }) => {
            handle_cas_get_or_head(&state, &hash, size, false).await
        }
        (Method::HEAD, ReapiRoute::CasBlob { hash, size }) => {
            handle_cas_get_or_head(&state, &hash, size, true).await
        }
        (Method::PUT, ReapiRoute::CasBlob { hash, size }) => {
            let body = match read_bounded_reapi_body(req.into_body()).await {
                Ok(b) => b,
                Err(resp) => return *resp,
            };
            handle_cas_put(&state, &hash, size, &body).await
        }
        (Method::POST, ReapiRoute::CasFindMissingBlobs) => {
            let body = match read_bounded_reapi_body(req.into_body()).await {
                Ok(b) => b,
                Err(resp) => return *resp,
            };
            handle_find_missing_blobs(&state, &body).await
        }
        (Method::POST, ReapiRoute::CasBatchUpdateBlobs) => {
            let body = match read_bounded_reapi_body(req.into_body()).await {
                Ok(b) => b,
                Err(resp) => return *resp,
            };
            handle_batch_update_blobs(&state, &body).await
        }
        (
            Method::GET,
            ReapiRoute::ActionCache {
                instance,
                hash,
                size,
            },
        ) => handle_ac_get(&state, &instance, &hash, size).await,
        (
            Method::PUT,
            ReapiRoute::ActionCache {
                instance,
                hash,
                size,
            },
        ) => {
            let body = match read_bounded_reapi_body(req.into_body()).await {
                Ok(b) => b,
                Err(resp) => return *resp,
            };
            handle_ac_put(&state, &instance, &hash, size, &body).await
        }
        _ => reapi_error(
            StatusCode::METHOD_NOT_ALLOWED,
            "HTTP method not allowed on REAPI v2 route",
        ),
    }
}

async fn handle_cas_get_or_head(
    state: &ReapiState,
    hash: &str,
    expected_size: usize,
    head_only: bool,
) -> Response<Full<Bytes>> {
    let blob_path = state.blobs_dir.join(hash);
    match verify_cas_blob_on_disk(&blob_path, hash, expected_size).await {
        Ok(Some(bytes)) => {
            let payload = if head_only {
                Bytes::new()
            } else {
                Bytes::from(bytes)
            };
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .header(header::CONTENT_LENGTH, expected_size.to_string())
                .body(Full::new(payload))
                .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
        }
        Ok(None) => reapi_error(
            StatusCode::NOT_FOUND,
            format!("CAS blob `{hash}/{expected_size}` not found"),
        ),
        Err(integrity_err) => reapi_error(StatusCode::INTERNAL_SERVER_ERROR, integrity_err),
    }
}

async fn handle_cas_put(
    state: &ReapiState,
    expected_hash: &str,
    expected_size: usize,
    body: &[u8],
) -> Response<Full<Bytes>> {
    if body.len() != expected_size {
        return reapi_error(
            StatusCode::BAD_REQUEST,
            format!(
                "CAS blob byte length mismatch: URL declared {expected_size} bytes, got {}",
                body.len()
            ),
        );
    }

    let actual_hash = sha256_hex(body);
    if actual_hash != expected_hash {
        return reapi_error(
            StatusCode::BAD_REQUEST,
            format!(
                "CAS blob SHA-256 digest mismatch: expected `{expected_hash}`, computed `{actual_hash}`"
            ),
        );
    }

    match write_cas_blob_atomic(&state.blobs_dir, expected_hash, body).await {
        Ok(()) => reapi_json(
            StatusCode::OK,
            &json!({
                "hash": expected_hash,
                "size_bytes": expected_size,
            }),
        ),
        Err(err) => reapi_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed writing CAS blob `{expected_hash}`: {err}"),
        ),
    }
}

async fn handle_find_missing_blobs(state: &ReapiState, body: &[u8]) -> Response<Full<Bytes>> {
    let req: FindMissingBlobsRequest = match serde_json::from_slice(body) {
        Ok(r) => r,
        Err(e) => {
            return reapi_error(
                StatusCode::BAD_REQUEST,
                format!("invalid findMissingBlobs JSON: {e}"),
            )
        }
    };

    if req.blob_digests.len() > MAX_REAPI_BATCH_ITEMS {
        return reapi_error(
            StatusCode::BAD_REQUEST,
            format!(
                "INVALID_ARGUMENT: findMissingBlobs count {} exceeds maximum {MAX_REAPI_BATCH_ITEMS}",
                req.blob_digests.len()
            ),
        );
    }

    let mut seen: HashSet<(String, u64)> = HashSet::with_capacity(req.blob_digests.len());
    let mut missing = Vec::new();
    for digest in req.blob_digests {
        let normalized_hash = match validate_sha256_hex(&digest.hash) {
            Ok(h) => h,
            Err(msg) => return reapi_error(StatusCode::BAD_REQUEST, msg),
        };
        if digest.size_bytes > MAX_REAPI_BLOB_BYTES as u64 {
            return reapi_error(
                StatusCode::BAD_REQUEST,
                format!(
                    "digest `{normalized_hash}` size_bytes {} exceeds {MAX_REAPI_BLOB_BYTES}",
                    digest.size_bytes
                ),
            );
        }
        if !seen.insert((normalized_hash.clone(), digest.size_bytes)) {
            continue;
        }
        let expected_size = digest.size_bytes as usize;
        let blob_path = state.blobs_dir.join(&normalized_hash);
        match verify_cas_blob_on_disk(&blob_path, &normalized_hash, expected_size).await {
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => missing.push(ReapiDigest {
                hash: normalized_hash,
                size_bytes: digest.size_bytes,
            }),
        }
    }

    reapi_json(
        StatusCode::OK,
        &FindMissingBlobsResponse {
            missing_blob_digests: missing,
        },
    )
}

async fn handle_batch_update_blobs(state: &ReapiState, body: &[u8]) -> Response<Full<Bytes>> {
    let req: BatchUpdateBlobsRequest = match serde_json::from_slice(body) {
        Ok(r) => r,
        Err(e) => {
            return reapi_error(
                StatusCode::BAD_REQUEST,
                format!("invalid batchUpdateBlobs JSON: {e}"),
            )
        }
    };

    if req.requests.len() > MAX_REAPI_BATCH_ITEMS {
        return reapi_error(
            StatusCode::BAD_REQUEST,
            format!(
                "INVALID_ARGUMENT: batchUpdateBlobs count {} exceeds maximum {MAX_REAPI_BATCH_ITEMS}",
                req.requests.len()
            ),
        );
    }

    let mut seen: HashSet<(String, u64)> = HashSet::with_capacity(req.requests.len());
    let mut responses = Vec::with_capacity(req.requests.len());
    for item in req.requests {
        let Ok(hash) = validate_sha256_hex(&item.digest.hash) else {
            return reapi_error(StatusCode::BAD_REQUEST, "invalid digest hash in batch");
        };
        let Ok(raw) = BASE64_STANDARD.decode(item.data_base64.trim()) else {
            return reapi_error(StatusCode::BAD_REQUEST, "invalid base64 data in batch");
        };
        if raw.len() as u64 != item.digest.size_bytes
            || raw.len() > MAX_REAPI_BLOB_BYTES
            || sha256_hex(&raw) != hash
        {
            return reapi_error(
                StatusCode::BAD_REQUEST,
                format!("digest verification failed in batchUpdateBlobs for `{hash}`"),
            );
        }
        if !seen.insert((hash.clone(), item.digest.size_bytes)) {
            continue;
        }
        if let Err(e) = write_cas_blob_atomic(&state.blobs_dir, &hash, &raw).await {
            return reapi_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed persisting batch blob `{hash}`: {e}"),
            );
        }
        responses.push(BatchUpdateBlobResponseEntry {
            digest: ReapiDigest {
                hash,
                size_bytes: item.digest.size_bytes,
            },
            status_code: 0,
        });
    }

    reapi_json(StatusCode::OK, &BatchUpdateBlobsResponse { responses })
}

async fn handle_ac_get(
    state: &ReapiState,
    instance: &str,
    action_hash: &str,
    action_size: usize,
) -> Response<Full<Bytes>> {
    let stored: Option<Vec<u8>> = {
        let db = state.db.lock().unwrap_or_else(|e| e.into_inner());
        match db
            .query_row(
                "SELECT action_result_json FROM reapi_action_cache \
                 WHERE instance_name = ?1 AND action_hash = ?2 AND action_size = ?3",
                params![instance, action_hash, action_size as i64],
                |row| row.get(0),
            )
            .optional()
        {
            Ok(val) => val,
            Err(e) => {
                return reapi_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("ActionCache SQLite read failed: {e}"),
                )
            }
        }
    };

    let Some(raw_json) = stored else {
        return reapi_error(
            StatusCode::NOT_FOUND,
            format!("ActionCache miss for `{action_hash}/{action_size}`"),
        );
    };

    // Re-verify all referenced output blobs still exist & pass SHA-256 verification in CAS
    // before returning a cache hit!
    if let Ok(action_result) = serde_json::from_slice::<ReapiActionResult>(&raw_json) {
        for digest in collect_action_result_digests(&action_result) {
            if let Ok(norm_hash) = validate_sha256_hex(&digest.hash) {
                let blob_path = state.blobs_dir.join(&norm_hash);
                match verify_cas_blob_on_disk(&blob_path, &norm_hash, digest.size_bytes as usize)
                    .await
                {
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => {
                        return reapi_error(
                            StatusCode::NOT_FOUND,
                            format!(
                                "ActionCache entry references missing or corrupted CAS blob `{norm_hash}`"
                            ),
                        );
                    }
                }
            }
        }
    }

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(raw_json)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
}

async fn handle_ac_put(
    state: &ReapiState,
    instance: &str,
    action_hash: &str,
    action_size: usize,
    body: &[u8],
) -> Response<Full<Bytes>> {
    let action_result: ReapiActionResult = match serde_json::from_slice(body) {
        Ok(ar) => ar,
        Err(e) => {
            return reapi_error(
                StatusCode::BAD_REQUEST,
                format!("invalid ActionResult JSON payload: {e}"),
            )
        }
    };

    for out_file in &action_result.output_files {
        if out_file.path.is_empty()
            || out_file.path.starts_with('/')
            || out_file.path.contains('\\')
            || out_file.path.contains('\0')
            || out_file
                .path
                .split('/')
                .any(|seg| seg.is_empty() || seg == "." || seg == "..")
        {
            return reapi_error(
                StatusCode::BAD_REQUEST,
                format!("unsafe ActionResult output_file path `{}`", out_file.path),
            );
        }
    }

    // Verify every referenced output blob digest already exists & passes SHA-256 check in CAS!
    for digest in collect_action_result_digests(&action_result) {
        let norm_hash = match validate_sha256_hex(&digest.hash) {
            Ok(h) => h,
            Err(msg) => return reapi_error(StatusCode::BAD_REQUEST, msg),
        };
        if digest.size_bytes > MAX_REAPI_BLOB_BYTES as u64 {
            return reapi_error(
                StatusCode::BAD_REQUEST,
                format!(
                    "ActionResult output digest `{norm_hash}` exceeds {MAX_REAPI_BLOB_BYTES} bytes"
                ),
            );
        }
        let blob_path = state.blobs_dir.join(&norm_hash);
        match verify_cas_blob_on_disk(&blob_path, &norm_hash, digest.size_bytes as usize).await {
            Ok(Some(_)) => {}
            Ok(None) => {
                return reapi_error(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "ActionResult references missing CAS blob `{norm_hash}/{}`",
                        digest.size_bytes
                    ),
                );
            }
            Err(err) => return reapi_error(StatusCode::INTERNAL_SERVER_ERROR, err),
        }
    }

    let canonical_json = match serde_json::to_vec(&action_result) {
        Ok(v) => v,
        Err(e) => {
            return reapi_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed serializing ActionResult: {e}"),
            )
        }
    };

    let now = now_utc_rfc3339();
    {
        let db = state.db.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = db.execute(
            "INSERT INTO reapi_action_cache \
                 (instance_name, action_hash, action_size, action_result_json, updated_at_utc) \
             VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT(instance_name, action_hash, action_size) DO UPDATE SET \
                 action_result_json = excluded.action_result_json, \
                 updated_at_utc = excluded.updated_at_utc",
            params![
                instance,
                action_hash,
                action_size as i64,
                &canonical_json,
                now
            ],
        ) {
            return reapi_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("ActionCache SQLite write failed: {e}"),
            );
        }
    }

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(canonical_json)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
}

fn collect_action_result_digests(ar: &ReapiActionResult) -> Vec<&ReapiDigest> {
    let mut out: Vec<&ReapiDigest> = ar.output_files.iter().map(|f| &f.digest).collect();
    if let Some(ref d) = ar.stdout_digest {
        out.push(d);
    }
    if let Some(ref d) = ar.stderr_digest {
        out.push(d);
    }
    out
}

async fn verify_cas_blob_on_disk(
    blob_path: &Path,
    expected_hash: &str,
    expected_size: usize,
) -> Result<Option<Vec<u8>>, String> {
    let meta = match tokio::fs::symlink_metadata(blob_path).await {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("CAS stat error for `{expected_hash}`: {e}")),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "CAS integrity violation: `{}` is not a regular file",
            blob_path.display()
        ));
    }
    if meta.len() > MAX_REAPI_BLOB_BYTES as u64 {
        return Err(format!(
            "CAS integrity violation: `{expected_hash}` exceeds {MAX_REAPI_BLOB_BYTES} bytes"
        ));
    }

    let bytes = tokio::fs::read(blob_path)
        .await
        .map_err(|e| format!("CAS read error for `{expected_hash}`: {e}"))?;
    if bytes.len() != expected_size {
        return Err(format!(
            "CAS size mismatch for `{expected_hash}`: expected {expected_size} bytes, on disk {}",
            bytes.len()
        ));
    }
    let computed = sha256_hex(&bytes);
    if computed != expected_hash {
        return Err(format!(
            "CAS SHA-256 integrity failure on disk for `{expected_hash}` (computed `{computed}`)"
        ));
    }
    Ok(Some(bytes))
}

async fn write_cas_blob_atomic(blobs_dir: &Path, hash: &str, data: &[u8]) -> std::io::Result<()> {
    let dst = blobs_dir.join(hash);
    if let Ok(meta) = tokio::fs::symlink_metadata(&dst).await {
        if meta.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "refusing to write through symlinked CAS blob path",
            ));
        }
        if meta.is_file() && meta.len() == data.len() as u64 {
            if let Ok(existing) = tokio::fs::read(&dst).await {
                if sha256_hex(&existing) == hash {
                    return Ok(());
                }
            }
        }
    }

    let seq = REAPI_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = blobs_dir.join(format!(
        ".fw_cas_tmp_{}_{}_{}",
        std::process::id(),
        seq,
        hash
    ));
    if let Err(e) = tokio::fs::write(&tmp, data).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e);
    }
    if let Err(e) = tokio::fs::rename(&tmp, &dst).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Deterministic Recording / Offline-Replay HTTP Proxy (`product-plan.md §3.5`)
// ---------------------------------------------------------------------------

/// Recorded outbound HTTP response stored by [`RecordingHttpProxy`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedProxyExchange {
    pub method: String,
    pub target_url: String,
    pub status: u16,
    pub content_type: Option<String>,
    pub body_sha256: String,
    pub body_base64: String,
}

/// Recording and offline-replay HTTP proxy supporting both standard `HTTP_PROXY`
/// absolute-form requests and explicit `X-Forgeway-Target-Url` forwarding.
#[derive(Debug, Clone)]
pub struct RecordingHttpProxy {
    entries: Arc<Mutex<BTreeMap<String, RecordedProxyExchange>>>,
    replay_only: bool,
    unrecorded_status: u16,
    passthrough_addrs: Vec<SocketAddr>,
    allow_loopback_upstream: bool,
}

impl Default for RecordingHttpProxy {
    fn default() -> Self {
        Self::new(false)
    }
}

impl RecordingHttpProxy {
    /// Creates a [`RecordingHttpProxy`]. When `replay_only` is `true`, unrecorded outbound
    /// requests fail closed with `unrecorded_status` (default `502 Bad Gateway`) instead of
    /// dialing upstream.
    ///
    /// SSRF protection blocks loopback, RFC1918 private, link-local, cloud metadata, CGNAT, and
    /// IPv6 ULA targets by default. Use [`Self::with_allow_loopback_upstream`] in local/test
    /// configurations that intentionally record loopback test servers.
    pub fn new(replay_only: bool) -> Self {
        Self {
            entries: Arc::new(Mutex::new(BTreeMap::new())),
            replay_only,
            unrecorded_status: StatusCode::BAD_GATEWAY.as_u16(),
            passthrough_addrs: Vec::new(),
            allow_loopback_upstream: false,
        }
    }

    /// Pre-loads recorded exchanges for deterministic offline replay.
    pub fn from_recordings(recordings: impl IntoIterator<Item = RecordedProxyExchange>) -> Self {
        let mut map = BTreeMap::new();
        for rec in recordings {
            let key = proxy_cache_key(&rec.method, &rec.target_url);
            map.insert(key, rec);
        }
        Self {
            entries: Arc::new(Mutex::new(map)),
            replay_only: true,
            unrecorded_status: StatusCode::BAD_GATEWAY.as_u16(),
            passthrough_addrs: Vec::new(),
            allow_loopback_upstream: false,
        }
    }

    /// Configures the HTTP status code returned when `replay_only` is `true` and an outbound
    /// request is not present in the recorded exchanges (e.g., `599` for sealed replay stubs).
    pub fn with_unrecorded_status(mut self, status: u16) -> Self {
        self.unrecorded_status = status;
        self
    }

    /// Registers a local socket address (such as an in-process [`crate::ActionsStandinHandle`])
    /// that is forwarded transparently without recording or failing closed in replay mode.
    pub fn with_passthrough_addr(mut self, addr: SocketAddr) -> Self {
        self.passthrough_addrs.push(addr);
        self
    }

    /// Permits dialing loopback (`127.0.0.0/8`, `::1`, `localhost`) upstream URLs for local
    /// development and test fixtures while keeping RFC1918, link-local, metadata, CGNAT, and ULA
    /// SSRF blocks enforced.
    pub fn with_allow_loopback_upstream(mut self, allow: bool) -> Self {
        self.allow_loopback_upstream = allow;
        self
    }

    /// Exports all recorded HTTP exchanges sorted deterministically by key.
    pub fn export_recordings(&self) -> Vec<RecordedProxyExchange> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect()
    }

    /// Starts the recording/replay HTTP proxy bound to `bind_addr`.
    pub async fn start(
        &self,
        bind_addr: SocketAddr,
    ) -> Result<ReapiCacheServerHandle, RunnerError> {
        let listener = TcpListener::bind(bind_addr).await?;
        let local_addr = listener.local_addr()?;
        let entries = Arc::clone(&self.entries);
        let replay_only = self.replay_only;
        let unrecorded_status = self.unrecorded_status;
        let passthrough_addrs = Arc::new(self.passthrough_addrs.clone());
        let allow_loopback_upstream = self.allow_loopback_upstream;
        let upstream_client = reqwest::Client::builder()
            .use_rustls_tls()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| RunnerError::ReapiCache(format!("proxy client init failed: {e}")))?;

        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let (conn_shutdown_tx, conn_shutdown_rx) = watch::channel(false);
        let conn_semaphore = Arc::new(Semaphore::new(MAX_REAPI_CONCURRENT_CONNECTIONS));
        let join_handle = tokio::spawn(async move {
            let mut conn_tasks = JoinSet::new();
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => {
                        let _ = conn_shutdown_tx.send(true);
                        break;
                    }
                    Some(_) = conn_tasks.join_next(), if !conn_tasks.is_empty() => {}
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else {
                            continue;
                        };
                        let Ok(permit) = Arc::clone(&conn_semaphore).try_acquire_owned() else {
                            drop(stream);
                            continue;
                        };
                        let _ = stream.set_nodelay(true);
                        let io = TokioIo::new(stream);
                        let entries = Arc::clone(&entries);
                        let client = upstream_client.clone();
                        let passthrough_addrs = Arc::clone(&passthrough_addrs);
                        let mut watch_rx = conn_shutdown_rx.clone();
                        conn_tasks.spawn(async move {
                            let _permit = permit;
                            let svc = service_fn(move |req: Request<Incoming>| {
                                let entries = Arc::clone(&entries);
                                let client = client.clone();
                                let passthrough_addrs = Arc::clone(&passthrough_addrs);
                                async move {
                                    Ok::<_, Infallible>(
                                        handle_recording_proxy_req(
                                            entries,
                                            client,
                                            replay_only,
                                            unrecorded_status,
                                            passthrough_addrs,
                                            allow_loopback_upstream,
                                            req,
                                        )
                                        .await,
                                    )
                                }
                            });
                            let conn = http1::Builder::new()
                                .timer(TokioTimer::new())
                                .header_read_timeout(Duration::from_secs(
                                    REAPI_HEADER_READ_TIMEOUT_SECS,
                                ))
                                .serve_connection(io, svc);
                            tokio::pin!(conn);
                            loop {
                                tokio::select! {
                                    res = conn.as_mut() => {
                                        let _ = res;
                                        break;
                                    }
                                    changed = watch_rx.changed() => {
                                        if changed.is_err() || *watch_rx.borrow() {
                                            conn.as_mut().graceful_shutdown();
                                            let _ = conn.as_mut().await;
                                            break;
                                        }
                                    }
                                }
                            }
                        });
                    }
                }
            }
            while conn_tasks.join_next().await.is_some() {}
        });

        Ok(ReapiCacheServerHandle {
            local_addr,
            storage_root: PathBuf::new(),
            shutdown_tx: Some(shutdown_tx),
            join_handle: Some(join_handle),
        })
    }
}

fn is_hop_by_hop_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "host"
            | "connection"
            | "proxy-connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "x-forgeway-target-url"
    )
}

fn target_matches_passthrough(target_url: &str, passthrough_addrs: &[SocketAddr]) -> bool {
    if passthrough_addrs.is_empty() {
        return false;
    }
    let Ok(uri) = target_url.parse::<http::Uri>() else {
        return false;
    };
    let Some(host) = uri.host() else {
        return false;
    };
    let port = match uri.port_u16() {
        Some(p) => p,
        None => match uri.scheme_str() {
            Some("http") => 80,
            Some("https") => 443,
            _ => return false,
        },
    };
    let norm_host = host.trim_matches(['[', ']']);
    passthrough_addrs.iter().any(|addr| {
        if addr.port() != port {
            return false;
        }
        if norm_host == addr.ip().to_string() {
            return true;
        }
        addr.ip().is_loopback()
            && (norm_host.eq_ignore_ascii_case("localhost")
                || norm_host == "127.0.0.1"
                || norm_host == "::1")
    })
}

async fn handle_recording_proxy_req(
    entries: Arc<Mutex<BTreeMap<String, RecordedProxyExchange>>>,
    client: reqwest::Client,
    replay_only: bool,
    unrecorded_status: u16,
    passthrough_addrs: Arc<Vec<SocketAddr>>,
    allow_loopback_upstream: bool,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    let method = req.method().as_str().to_uppercase();
    let target_url = req
        .headers()
        .get("x-forgeway-target-url")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
        .map(str::to_string)
        .or_else(|| {
            if matches!(req.uri().scheme_str(), Some("http" | "https")) {
                Some(req.uri().to_string())
            } else {
                None
            }
        });

    let Some(target_url) = target_url else {
        return reapi_error(
            StatusCode::BAD_REQUEST,
            "missing valid `X-Forgeway-Target-Url` header or absolute proxy request URI",
        );
    };

    let is_passthrough = target_matches_passthrough(&target_url, &passthrough_addrs);
    let key = proxy_cache_key(&method, &target_url);

    if !is_passthrough {
        if let Some(hit) = entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
        {
            let raw = BASE64_STANDARD
                .decode(hit.body_base64.trim())
                .unwrap_or_default();
            let mut builder = Response::builder()
                .status(StatusCode::from_u16(hit.status).unwrap_or(StatusCode::OK))
                .header("x-forgeway-proxy-replay", "hit");
            if let Some(ct) = hit.content_type {
                builder = builder.header(header::CONTENT_TYPE, ct);
            }
            return builder
                .body(Full::new(Bytes::from(raw)))
                .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())));
        }

        if replay_only {
            let status = StatusCode::from_u16(unrecorded_status).unwrap_or(StatusCode::BAD_GATEWAY);
            if unrecorded_status == 599 {
                return reapi_error(status, "forgeway_network_sealed_unrecorded_egress");
            }
            return reapi_error(
                status,
                format!("offline replay cache miss for `{method} {target_url}`"),
            );
        }

        if let Err(reason) = validate_proxy_target_ssrf(&target_url, allow_loopback_upstream).await
        {
            return reapi_error(StatusCode::FORBIDDEN, reason);
        }
    }

    let req_method = match reqwest::Method::from_bytes(method.as_bytes()) {
        Ok(m) => m,
        Err(_) => return reapi_error(StatusCode::BAD_REQUEST, "invalid HTTP method"),
    };
    let forward_headers: Vec<(String, Vec<u8>)> = req
        .headers()
        .iter()
        .filter(|(k, _)| !is_hop_by_hop_header(k.as_str()))
        .map(|(k, v)| (k.as_str().to_string(), v.as_bytes().to_vec()))
        .collect();
    let req_body = match read_bounded_reapi_body(req.into_body()).await {
        Ok(b) => b,
        Err(resp) => return *resp,
    };

    let mut req_builder = client.request(req_method, &target_url).body(req_body);
    for (k, v) in forward_headers {
        req_builder = req_builder.header(k, v);
    }

    let upstream_resp = match req_builder.send().await {
        Ok(r) => r,
        Err(e) => {
            return reapi_error(
                StatusCode::BAD_GATEWAY,
                format!("upstream proxy fetch failed: {e}"),
            )
        }
    };

    let status_u16 = upstream_resp.status().as_u16();
    let content_type = upstream_resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    if let Some(cl) = upstream_resp.content_length() {
        if cl > MAX_REAPI_BLOB_BYTES as u64 {
            return reapi_error(StatusCode::PAYLOAD_TOO_LARGE, "upstream body too large");
        }
    }
    let mut streamed = Vec::new();
    let mut upstream_resp = upstream_resp;
    loop {
        match upstream_resp.chunk().await {
            Ok(Some(chunk)) => {
                let next_len = streamed.len().saturating_add(chunk.len());
                if next_len > MAX_REAPI_BLOB_BYTES {
                    return reapi_error(StatusCode::PAYLOAD_TOO_LARGE, "upstream body too large");
                }
                streamed.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(e) => return reapi_error(StatusCode::BAD_GATEWAY, e.to_string()),
        }
    }
    let body_bytes = Bytes::from(streamed);

    if !is_passthrough {
        let rec = RecordedProxyExchange {
            method,
            target_url,
            status: status_u16,
            content_type: content_type.clone(),
            body_sha256: sha256_hex(&body_bytes),
            body_base64: BASE64_STANDARD.encode(&body_bytes),
        };
        entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, rec);
    }

    let mut builder = Response::builder()
        .status(StatusCode::from_u16(status_u16).unwrap_or(StatusCode::OK))
        .header(
            "x-forgeway-proxy-replay",
            if is_passthrough {
                "passthrough"
            } else {
                "recorded"
            },
        );
    if let Some(ct) = content_type {
        builder = builder.header(header::CONTENT_TYPE, ct);
    }
    builder
        .body(Full::new(body_bytes))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
}

fn proxy_cache_key(method: &str, url: &str) -> String {
    sha256_hex(format!("{}:{url}", method.to_ascii_uppercase()).as_bytes())
}

/// Returns `true` if `ip` belongs to a non-public / SSRF-sensitive IP range
/// (RFC1918 private, link-local / cloud metadata, CGNAT, IPv6 ULA, unspecified,
/// broadcast, multicast, documentation/reserved, or loopback unless `allow_loopback` is `true`).
pub fn is_ssrf_blocked_ip(ip: IpAddr, allow_loopback: bool) -> bool {
    match ip {
        IpAddr::V4(v4) => is_ssrf_blocked_ipv4(v4, allow_loopback),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_ssrf_blocked_ipv4(mapped, allow_loopback);
            }
            // Also unwrap deprecated IPv4-compatible IPv6 (`::a.b.c.d`) except `::` and `::1`.
            if !v6.is_unspecified() && !v6.is_loopback() {
                if let Some(compat) = v6.to_ipv4() {
                    return is_ssrf_blocked_ipv4(compat, allow_loopback);
                }
            }
            is_ssrf_blocked_ipv6(v6, allow_loopback)
        }
    }
}

fn is_ssrf_blocked_ipv4(ip: Ipv4Addr, allow_loopback: bool) -> bool {
    let [a, b, c, _d] = ip.octets();
    if ip.is_loopback() {
        return !allow_loopback;
    }
    // Unspecified / "this network" (0.0.0.0/8)
    if a == 0 {
        return true;
    }
    // RFC1918 private: 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16
    if ip.is_private() {
        return true;
    }
    // CGNAT / shared address space (RFC 6598): 100.64.0.0/10
    if a == 100 && (64..=127).contains(&b) {
        return true;
    }
    // Link-local & cloud metadata (AWS/GCP/Azure IMDS): 169.254.0.0/16
    if ip.is_link_local() {
        return true;
    }
    // IETF protocol assignments (192.0.0.0/24), TEST-NET-1 (192.0.2.0/24)
    if a == 192 && b == 0 && (c == 0 || c == 2) {
        return true;
    }
    // Benchmarking (RFC 2544): 198.18.0.0/15
    if a == 198 && (b == 18 || b == 19) {
        return true;
    }
    // TEST-NET-2 (198.51.100.0/24) and TEST-NET-3 (203.0.113.0/24)
    if (a == 198 && b == 51 && c == 100) || (a == 203 && b == 0 && c == 113) {
        return true;
    }
    // Multicast (224.0.0.0/4), reserved (240.0.0.0/4), broadcast (255.255.255.255)
    if ip.is_multicast() || ip.is_broadcast() || a >= 240 {
        return true;
    }
    false
}

fn is_ssrf_blocked_ipv6(ip: Ipv6Addr, allow_loopback: bool) -> bool {
    if ip.is_loopback() {
        return !allow_loopback;
    }
    if ip.is_unspecified() || ip.is_multicast() {
        return true;
    }
    let seg0 = ip.segments()[0];
    // Unique Local Addresses (ULA): fc00::/7
    if (seg0 & 0xfe00) == 0xfc00 {
        return true;
    }
    // Link-local unicast: fe80::/10
    if (seg0 & 0xffc0) == 0xfe80 {
        return true;
    }
    // Deprecated site-local: fec0::/10
    if (seg0 & 0xffc0) == 0xfec0 {
        return true;
    }
    // Documentation: 2001:db8::/32
    if seg0 == 0x2001 && ip.segments()[1] == 0x0db8 {
        return true;
    }
    // 6to4 / Teredo / NAT64 well-known prefix embedding IPv4
    if seg0 == 0x0064 && ip.segments()[1] == 0xff9b {
        return true;
    }
    false
}

fn is_blocked_metadata_hostname(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "metadata"
            | "metadata.google.internal"
            | "metadata.goog"
            | "metadata.azure.internal"
            | "instance-data"
            | "instance-data.ec2.internal"
    ) || lower.ends_with(".internal")
        || lower.ends_with(".local")
}

async fn validate_proxy_target_ssrf(target_url: &str, allow_loopback: bool) -> Result<(), String> {
    let uri = target_url
        .parse::<http::Uri>()
        .map_err(|e| format!("SSRF guard rejected invalid target URL: {e}"))?;
    let scheme = uri.scheme_str().unwrap_or_default();
    if scheme != "http" && scheme != "https" {
        return Err(format!(
            "SSRF guard rejected unsupported URI scheme `{scheme}`"
        ));
    }
    let authority = uri
        .authority()
        .ok_or_else(|| "SSRF guard rejected target URL missing authority".to_string())?;
    if authority.as_str().contains('@') {
        return Err("SSRF guard rejected target URL containing userinfo".to_string());
    }
    let host = uri
        .host()
        .ok_or_else(|| "SSRF guard rejected target URL missing host".to_string())?;
    let norm_host = host.trim_matches(['[', ']']);
    if norm_host.is_empty() {
        return Err("SSRF guard rejected empty host".to_string());
    }
    if is_blocked_metadata_hostname(norm_host) {
        return Err(format!(
            "SSRF guard blocked internal/metadata hostname `{norm_host}`"
        ));
    }
    if !allow_loopback && norm_host.eq_ignore_ascii_case("localhost") {
        return Err("SSRF guard blocked loopback host `localhost`".to_string());
    }

    if let Ok(ip) = norm_host.parse::<IpAddr>() {
        if is_ssrf_blocked_ip(ip, allow_loopback) {
            return Err(format!("SSRF guard blocked disallowed IP address `{ip}`"));
        }
        return Ok(());
    }

    let port = uri
        .port_u16()
        .unwrap_or(if scheme == "https" { 443 } else { 80 });
    let resolved: Vec<SocketAddr> = tokio::net::lookup_host((norm_host, port))
        .await
        .map_err(|e| format!("SSRF guard failed resolving host `{norm_host}`: {e}"))?
        .collect();
    if resolved.is_empty() {
        return Err(format!(
            "SSRF guard blocked host `{norm_host}` with no resolved addresses"
        ));
    }
    for addr in resolved {
        if is_ssrf_blocked_ip(addr.ip(), allow_loopback) {
            return Err(format!(
                "SSRF guard blocked host `{norm_host}` resolving to disallowed IP `{}`",
                addr.ip()
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Validation & Response Helpers
// ---------------------------------------------------------------------------

fn verify_reapi_bearer_header(
    expected_token: &str,
    auth_header: Option<&header::HeaderValue>,
) -> bool {
    let Some(raw) = auth_header.and_then(|h| h.to_str().ok()) else {
        return false;
    };
    let trimmed = raw.trim();
    let Some(provided) = trimmed
        .strip_prefix("Bearer ")
        .or_else(|| trimmed.strip_prefix("bearer "))
        .map(str::trim)
    else {
        return false;
    };
    !provided.is_empty() && constant_time_str_eq(expected_token, provided)
}

fn has_forwarded_headers(req: &Request<Incoming>) -> bool {
    req.headers().contains_key("x-forwarded-for")
        || req.headers().contains_key("forwarded")
        || req.headers().contains_key("x-real-ip")
}

fn has_untrusted_trigger_header(req: &Request<Incoming>) -> bool {
    req.headers()
        .get(UNTRUSTED_TRIGGER_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .is_some_and(|val| {
            val.eq_ignore_ascii_case("true")
                || val == "1"
                || val.eq_ignore_ascii_case("yes")
                || val.eq_ignore_ascii_case("untrusted")
        })
}

fn validate_instance_name(instance: &str) -> Result<(), String> {
    if instance.is_empty()
        || instance.len() > 128
        || instance.contains("..")
        || instance.contains('\\')
        || instance.contains('\0')
        || !instance
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'))
    {
        return Err(format!("invalid REAPI instance name `{instance}`"));
    }
    Ok(())
}

fn validate_sha256_hex(raw: &str) -> Result<String, String> {
    if raw.len() != 64 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "invalid SHA-256 digest `{raw}` (expected 64 hexadecimal characters)"
        ));
    }
    Ok(raw.to_ascii_lowercase())
}

fn parse_blob_size(raw: &str) -> Result<usize, String> {
    let size = raw
        .parse::<usize>()
        .map_err(|_| format!("invalid REAPI blob size `{raw}`"))?;
    if size > MAX_REAPI_BLOB_BYTES {
        return Err(format!(
            "REAPI blob size {size} exceeds {MAX_REAPI_BLOB_BYTES} byte limit"
        ));
    }
    Ok(size)
}

fn verify_non_symlink_storage_root(root: &Path) -> Result<(), RunnerError> {
    if root.as_os_str().is_empty() {
        return Err(RunnerError::ReapiCache(
            "storage_root must not be empty".to_string(),
        ));
    }
    for ancestor in root.ancestors() {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        match fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(RunnerError::ReapiCache(format!(
                        "refusing symlinked REAPI storage root `{}`",
                        ancestor.display()
                    )));
                }
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(RunnerError::Io(e)),
        }
    }
    fs::create_dir_all(root)?;
    Ok(())
}

async fn read_bounded_reapi_body(body: Incoming) -> Result<Bytes, Box<Response<Full<Bytes>>>> {
    match Limited::new(body, MAX_REAPI_BLOB_BYTES).collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(err) => {
            if err.downcast_ref::<LengthLimitError>().is_some() {
                Err(Box::new(reapi_error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!("REAPI blob exceeds {MAX_REAPI_BLOB_BYTES} byte limit"),
                )))
            } else {
                Err(Box::new(reapi_error(
                    StatusCode::BAD_REQUEST,
                    format!("failed reading request body: {err}"),
                )))
            }
        }
    }
}

fn reapi_json<T: Serialize>(status: StatusCode, payload: &T) -> Response<Full<Bytes>> {
    let body = serde_json::to_vec(payload)
        .map(Bytes::from)
        .unwrap_or_else(|_| Bytes::from_static(br#"{"error":"serialization failed"}"#));
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(body.clone()))
        .unwrap_or_else(|_| Response::new(Full::new(body)))
}

fn reapi_error(status: StatusCode, message: impl Into<String>) -> Response<Full<Bytes>> {
    let msg: Value = json!({ "error": message.into() });
    reapi_json(status, &msg)
}
