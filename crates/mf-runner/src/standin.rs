//! Local GitHub Actions runtime stand-in server (`product-plan.md §3.5`) providing
//! Ed25519 (`EdDSA`) JIT OIDC federation tokens, RFC 8037 `OKP` JWKS discovery,
//! and bounded local build-cache blob storage.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use bytes::Bytes;
use chrono::Utc;
use ed25519_dalek::{Signature, VerifyingKey};
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use mf_gate::ReceiptSigner;
use mf_protocol::sha256_hex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch, Semaphore};
use tokio::task::{JoinHandle, JoinSet};

use crate::crypto::{constant_time_str_eq, decode_public_key_hex_bytes, sign_ed25519};
use crate::RunnerError;

/// Maximum permitted `PUT /cache/{key}` request body size (16 MiB).
pub const MAX_CACHE_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Maximum concurrent client connections accepted by the local stand-in server.
const MAX_STANDIN_CONNECTIONS: usize = 128;

/// Maximum time allowed for a client to transmit HTTP/1.1 request headers.
const STANDIN_HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);

static CACHE_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// JSON response payload returned by `GET /oidc/token`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OidcTokenResponse {
    pub value: String,
    pub token: String,
}

/// Standard RFC 8037 `OKP` `Ed25519` JWK entry served at `GET /.well-known/jwks.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwkEntry {
    pub kty: String,
    pub crv: String,
    #[serde(rename = "use")]
    pub key_use: String,
    pub alg: String,
    pub kid: String,
    pub x: String,
}

/// Standard JSON Web Key Set (`JWKS`) document served at `GET /.well-known/jwks.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwksDocument {
    pub keys: Vec<JwkEntry>,
}

struct StandinState {
    local_addr: SocketAddr,
    cache_root: PathBuf,
    oidc_signer: ReceiptSigner,
    jwks: JwksDocument,
    runtime_token: String,
    repo: String,
    git_ref: String,
    commit_sha: String,
}

/// Handle to a running local GitHub Actions stand-in HTTP server.
pub struct ActionsStandinHandle {
    pub local_addr: SocketAddr,
    pub runtime_token: String,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for ActionsStandinHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActionsStandinHandle")
            .field("local_addr", &self.local_addr)
            .field("runtime_token", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl ActionsStandinHandle {
    /// Returns the bound local socket address.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns the bearer runtime token required for `GET /oidc/token`.
    pub fn runtime_token(&self) -> &str {
        &self.runtime_token
    }

    /// Returns the base HTTP origin (`http://<addr>`) of the stand-in server.
    pub fn base_url(&self) -> String {
        format!("http://{}", self.local_addr)
    }

    /// Returns the OIDC token endpoint URL (`http://<addr>/oidc/token`).
    pub fn oidc_token_url(&self) -> String {
        format!("http://{}/oidc/token", self.local_addr)
    }

    /// Returns the JWKS discovery URL (`http://<addr>/.well-known/jwks.json`).
    pub fn jwks_url(&self) -> String {
        format!("http://{}/.well-known/jwks.json", self.local_addr)
    }

    /// Returns the cache base URL (`http://<addr>/cache`).
    pub fn cache_url(&self) -> String {
        format!("http://{}/cache", self.local_addr)
    }

    /// Returns standard GitHub Actions environment variables pointing steps at this stand-in.
    pub fn actions_env(&self) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        env.insert(
            "ACTIONS_ID_TOKEN_REQUEST_URL".to_string(),
            self.oidc_token_url(),
        );
        env.insert(
            "ACTIONS_ID_TOKEN_REQUEST_TOKEN".to_string(),
            self.runtime_token.clone(),
        );
        env.insert("ACTIONS_CACHE_URL".to_string(), self.cache_url());
        env.insert(
            "ACTIONS_RUNTIME_TOKEN".to_string(),
            self.runtime_token.clone(),
        );
        env.insert("MAKEFAST_STANDIN_URL".to_string(), self.base_url());
        env
    }

    /// Gracefully stops the stand-in HTTP server and awaits active connection tasks.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.await;
        }
    }
}

impl Drop for ActionsStandinHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            jh.abort();
        }
    }
}

/// Starts the local GitHub Actions stand-in HTTP server bound to `bind_addr`.
pub async fn start_actions_standin_server(
    bind_addr: SocketAddr,
    cache_root: PathBuf,
    oidc_signer: ReceiptSigner,
    repo: String,
    git_ref: String,
    commit_sha: String,
) -> Result<ActionsStandinHandle, RunnerError> {
    verify_non_symlink_cache_root(&cache_root)?;
    tokio::fs::create_dir_all(&cache_root).await?;

    let pk_bytes = decode_public_key_hex_bytes(&oidc_signer.public_key_hex())?;
    let jwks = JwksDocument {
        keys: vec![JwkEntry {
            kty: "OKP".to_string(),
            crv: "Ed25519".to_string(),
            key_use: "sig".to_string(),
            alg: "EdDSA".to_string(),
            kid: oidc_signer.key_id(),
            x: URL_SAFE_NO_PAD.encode(pk_bytes),
        }],
    };

    // Generate an unpredictable 256-bit bearer runtime token from fresh OS CSPRNG entropy.
    let entropy = ReceiptSigner::generate();
    let token_material = entropy.sign_bytes(b"mf-standin-runtime-token-v1");
    let runtime_token = format!("mf-rt-{}", sha256_hex(&token_material));

    let listener = TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;

    let state = Arc::new(StandinState {
        local_addr,
        cache_root,
        oidc_signer,
        jwks,
        runtime_token: runtime_token.clone(),
        repo,
        git_ref,
        commit_sha,
    });

    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let (conn_shutdown_tx, conn_shutdown_rx) = watch::channel(false);
    let conn_semaphore = Arc::new(Semaphore::new(MAX_STANDIN_CONNECTIONS));

    let join_handle = tokio::spawn(async move {
        let mut conn_tasks = JoinSet::new();

        loop {
            tokio::select! {
                _ = &mut shutdown_rx => {
                    let _ = conn_shutdown_tx.send(true);
                    break;
                }
                Some(_) = conn_tasks.join_next(), if !conn_tasks.is_empty() => {}
                accept_res = listener.accept() => {
                    let Ok((stream, _peer)) = accept_res else {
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
                                Ok::<_, Infallible>(handle_standin_request(state, req).await)
                            }
                        });

                        let conn = http1::Builder::new()
                            .timer(TokioTimer::new())
                            .header_read_timeout(STANDIN_HEADER_READ_TIMEOUT)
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

    Ok(ActionsStandinHandle {
        local_addr,
        runtime_token,
        shutdown_tx: Some(shutdown_tx),
        join_handle: Some(join_handle),
    })
}

/// Verifies an `EdDSA` JWT minted by [`start_actions_standin_server`] against a [`JwksDocument`]
/// and optional expected audience, returning the verified claims JSON payload.
pub fn verify_oidc_jwt(
    jwt: &str,
    jwks: &JwksDocument,
    expected_audience: Option<&str>,
) -> Result<Value, RunnerError> {
    let parts: Vec<&str> = jwt.trim().split('.').collect();
    if parts.len() != 3 {
        return Err(RunnerError::Crypto(
            "invalid JWT format: expected 3 dot-separated segments".to_string(),
        ));
    }

    let header_bytes = URL_SAFE_NO_PAD
        .decode(parts[0])
        .map_err(|e| RunnerError::InvalidBase64(format!("invalid JWT header base64url: {e}")))?;
    let claims_bytes = URL_SAFE_NO_PAD
        .decode(parts[1])
        .map_err(|e| RunnerError::InvalidBase64(format!("invalid JWT claims base64url: {e}")))?;
    let sig_bytes = URL_SAFE_NO_PAD
        .decode(parts[2])
        .map_err(|e| RunnerError::InvalidBase64(format!("invalid JWT signature base64url: {e}")))?;

    let header_json: Value = serde_json::from_slice(&header_bytes)?;
    let alg = header_json
        .get("alg")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if alg != "EdDSA" {
        return Err(RunnerError::Crypto(format!(
            "unsupported JWT alg `{alg}` (expected `EdDSA`)"
        )));
    }
    let kid = header_json
        .get("kid")
        .and_then(Value::as_str)
        .ok_or_else(|| RunnerError::Crypto("JWT header missing `kid`".to_string()))?;

    let jwk = jwks
        .keys
        .iter()
        .find(|k| k.kid == kid && k.kty == "OKP" && k.crv == "Ed25519")
        .ok_or_else(|| {
            RunnerError::Crypto(format!("no matching OKP Ed25519 JWK for kid `{kid}`"))
        })?;

    let raw_pk = URL_SAFE_NO_PAD
        .decode(&jwk.x)
        .map_err(|e| RunnerError::InvalidBase64(format!("invalid JWK `x` base64url: {e}")))?;
    let pk_arr: [u8; 32] = raw_pk.try_into().map_err(|v: Vec<u8>| {
        RunnerError::Crypto(format!("JWK `x` must be 32 bytes, got {}", v.len()))
    })?;
    let verifying_key = VerifyingKey::from_bytes(&pk_arr)
        .map_err(|e| RunnerError::Crypto(format!("invalid Ed25519 JWK public key: {e}")))?;

    let signature = Signature::from_slice(&sig_bytes)
        .map_err(|e| RunnerError::Crypto(format!("invalid Ed25519 JWT signature length: {e}")))?;

    let signing_input = format!("{}.{}", parts[0], parts[1]);
    verifying_key
        .verify_strict(signing_input.as_bytes(), &signature)
        .map_err(|e| {
            RunnerError::Crypto(format!("JWT Ed25519 signature verification failed: {e}"))
        })?;

    let claims: Value = serde_json::from_slice(&claims_bytes)?;
    let now = Utc::now().timestamp();
    if let Some(nbf) = claims.get("nbf").and_then(Value::as_i64) {
        if now < nbf {
            return Err(RunnerError::Crypto(
                "JWT is not yet valid (`nbf`)".to_string(),
            ));
        }
    }
    let exp = claims
        .get("exp")
        .and_then(Value::as_i64)
        .ok_or_else(|| RunnerError::Crypto("JWT missing `exp` claim".to_string()))?;
    if now >= exp {
        return Err(RunnerError::Crypto("JWT is expired".to_string()));
    }

    if let Some(expected_aud) = expected_audience {
        let actual_aud = claims
            .get("aud")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if actual_aud != expected_aud {
            return Err(RunnerError::Crypto(format!(
                "JWT audience mismatch: expected `{expected_aud}`, got `{actual_aud}`"
            )));
        }
    }

    Ok(claims)
}

async fn handle_standin_request(
    state: Arc<StandinState>,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = req.uri().query().map(str::to_string);

    match (method, path.as_str()) {
        (Method::GET, "/.well-known/jwks.json") => json_response(StatusCode::OK, &state.jwks),
        (Method::GET, "/.well-known/openid-configuration") => {
            let iss = format!("http://{}", state.local_addr);
            json_response(
                StatusCode::OK,
                &json!({
                    "issuer": iss,
                    "jwks_uri": format!("http://{}/.well-known/jwks.json", state.local_addr),
                    "id_token_signing_alg_values_supported": ["EdDSA"],
                    "response_types_supported": ["id_token"],
                    "subject_types_supported": ["public"],
                }),
            )
        }
        (Method::GET, "/oidc/token") => {
            if !verify_bearer_header(
                &state.runtime_token,
                req.headers().get(header::AUTHORIZATION),
            ) {
                return error_response(
                    StatusCode::UNAUTHORIZED,
                    "missing or invalid Authorization: Bearer token",
                );
            }
            let audience = parse_query_param(query.as_deref(), "audience")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("https://github.com/{}", state.repo));

            match mint_eddsa_jwt(&state, &audience) {
                Ok(jwt) => json_response(
                    StatusCode::OK,
                    &OidcTokenResponse {
                        value: jwt.clone(),
                        token: jwt,
                    },
                ),
                Err(err) => error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("failed to mint OIDC token: {err}"),
                ),
            }
        }
        (Method::PUT | Method::POST, p) if p.starts_with("/cache/") => {
            if !verify_bearer_header(
                &state.runtime_token,
                req.headers().get(header::AUTHORIZATION),
            ) {
                return error_response(
                    StatusCode::UNAUTHORIZED,
                    "missing or invalid Authorization: Bearer token for cache write",
                );
            }
            let key = &p["/cache/".len()..];
            if !is_safe_cache_key(key) {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid cache key: must be non-empty [A-Za-z0-9._-] without traversal",
                );
            }
            let body_bytes = match read_limited_cache_body(req.into_body()).await {
                Ok(b) => b,
                Err(resp) => return *resp,
            };
            match write_cache_blob_atomic(&state.cache_root, key, &body_bytes).await {
                Ok(()) => json_response(
                    StatusCode::CREATED,
                    &json!({
                        "key": key,
                        "size_bytes": body_bytes.len(),
                        "sha256": sha256_hex(&body_bytes),
                    }),
                ),
                Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                    error_response(StatusCode::FORBIDDEN, format!("refused cache write: {err}"))
                }
                Err(err) => error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("failed to persist cache blob: {err}"),
                ),
            }
        }
        (Method::GET, p) if p.starts_with("/cache/") => {
            if !verify_bearer_header(
                &state.runtime_token,
                req.headers().get(header::AUTHORIZATION),
            ) {
                return error_response(
                    StatusCode::UNAUTHORIZED,
                    "missing or invalid Authorization: Bearer token for cache read",
                );
            }
            let key = &p["/cache/".len()..];
            if !is_safe_cache_key(key) {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid cache key: must be non-empty [A-Za-z0-9._-] without traversal",
                );
            }
            if verify_non_symlink_cache_root(&state.cache_root).is_err() {
                return error_response(
                    StatusCode::FORBIDDEN,
                    "refusing symlinked cache storage root",
                );
            }
            let blob_path = state.cache_root.join(key);
            let meta = match tokio::fs::symlink_metadata(&blob_path).await {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return error_response(
                        StatusCode::NOT_FOUND,
                        format!("cache key `{key}` not found"),
                    );
                }
                Err(e) => {
                    return error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("failed to inspect cache key `{key}`: {e}"),
                    );
                }
            };
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return error_response(
                    StatusCode::FORBIDDEN,
                    format!("refusing to serve symlinked or non-regular cache key `{key}`"),
                );
            }
            match tokio::fs::read(&blob_path).await {
                Ok(bytes) => Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/octet-stream")
                    .body(Full::new(Bytes::from(bytes)))
                    .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()))),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => error_response(
                    StatusCode::NOT_FOUND,
                    format!("cache key `{key}` not found"),
                ),
                Err(e) => error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("failed to read cache key `{key}`: {e}"),
                ),
            }
        }
        _ => error_response(StatusCode::NOT_FOUND, "not found"),
    }
}

fn mint_eddsa_jwt(state: &StandinState, audience: &str) -> Result<String, RunnerError> {
    let now = Utc::now().timestamp();
    let exp = now + 3600;
    let iss = format!("http://{}", state.local_addr);
    let sub = format!("repo:{}:ref:{}", state.repo, state.git_ref);

    let header_json = json!({
        "alg": "EdDSA",
        "typ": "JWT",
        "kid": state.oidc_signer.key_id(),
    });
    let claims_json = json!({
        "iss": iss,
        "sub": sub,
        "aud": audience,
        "repository": state.repo,
        "ref": state.git_ref,
        "sha": state.commit_sha,
        "iat": now,
        "nbf": now,
        "exp": exp,
    });

    let header_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header_json)?);
    let claims_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims_json)?);
    let signing_input = format!("{header_b64}.{claims_b64}");

    let signature = sign_ed25519(&state.oidc_signer, signing_input.as_bytes())?;
    let sig_b64 = URL_SAFE_NO_PAD.encode(signature.to_bytes());

    Ok(format!("{signing_input}.{sig_b64}"))
}

fn verify_bearer_header(expected_token: &str, auth_header: Option<&header::HeaderValue>) -> bool {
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
    if provided.is_empty() {
        return false;
    }
    constant_time_str_eq(expected_token, provided)
}

fn is_safe_cache_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 256
        && key != "."
        && !key.contains("..")
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

async fn read_limited_cache_body(body: Incoming) -> Result<Bytes, Box<Response<Full<Bytes>>>> {
    match Limited::new(body, MAX_CACHE_BODY_BYTES).collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(err) => {
            if err.downcast_ref::<LengthLimitError>().is_some() {
                Err(Box::new(error_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!("cache blob exceeds {MAX_CACHE_BODY_BYTES} byte limit"),
                )))
            } else {
                Err(Box::new(error_response(
                    StatusCode::BAD_REQUEST,
                    format!("failed to read request body: {err}"),
                )))
            }
        }
    }
}

fn verify_non_symlink_cache_root(root: &Path) -> Result<(), RunnerError> {
    if root.as_os_str().is_empty() {
        return Err(RunnerError::StandinServer(
            "cache_root must not be empty".to_string(),
        ));
    }
    for ancestor in root.ancestors() {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        match std::fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(RunnerError::StandinServer(format!(
                        "refusing symlinked stand-in cache root `{}`",
                        ancestor.display()
                    )));
                }
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(RunnerError::Io(e)),
        }
    }
    Ok(())
}

async fn write_cache_blob_atomic(cache_root: &Path, key: &str, data: &[u8]) -> std::io::Result<()> {
    if let Ok(meta) = tokio::fs::symlink_metadata(cache_root).await {
        if meta.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "refusing to write into symlinked cache directory",
            ));
        }
    }
    tokio::fs::create_dir_all(cache_root).await?;
    let dst_path = cache_root.join(key);
    if let Ok(meta) = tokio::fs::symlink_metadata(&dst_path).await {
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "refusing to overwrite symlinked or non-regular cache entry",
            ));
        }
    }

    let seq = CACHE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = cache_root.join(format!(
        ".mf_cache_tmp_{}_{}_{}",
        std::process::id(),
        seq,
        key
    ));

    let write_res = async {
        let mut f = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .await?;
        f.write_all(data).await?;
        f.flush().await?;
        Ok::<(), std::io::Error>(())
    }
    .await;

    if let Err(err) = write_res {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(err);
    }
    if let Err(err) = tokio::fs::rename(&tmp_path, &dst_path).await {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(err);
    }
    Ok(())
}

fn parse_query_param(query: Option<&str>, target_key: &str) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k == target_key {
            return Some(percent_decode(v));
        }
    }
    None
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn json_response<T: Serialize>(status: StatusCode, payload: &T) -> Response<Full<Bytes>> {
    let body = serde_json::to_vec(payload)
        .map(Bytes::from)
        .unwrap_or_else(|_| Bytes::from_static(br#"{"error":"serialization failed"}"#));
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(body.clone()))
        .unwrap_or_else(|_| Response::new(Full::new(body)))
}

fn error_response(status: StatusCode, message: impl Into<String>) -> Response<Full<Bytes>> {
    json_response(status, &json!({ "error": message.into() }))
}
