#![forbid(unsafe_code)]
//! Live OCI Distribution Spec v1.1 Registry Client (`reqwest` + `rustls`) and
//! Air-Gapped `.tar.gz` OCI Image Layout Bundle Exporter/Importer (`product-plan.md §3.6, §3.7`).

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv6Addr};
use std::path::Path;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use http::StatusCode;
use mf_protocol::sha256_hex;
use reqwest::header::{
    HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, LOCATION, WWW_AUTHENTICATE,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::policy::{verify_wasm_extension_bytes, WasmExtensionManifest};
use crate::wasm_runtime::{
    package_wasm_oci_layout, OciWasmBundleMetadata, OCI_IMAGE_LAYOUT_VERSION, OCI_INDEX_MEDIA_TYPE,
    OCI_MANIFEST_MEDIA_TYPE, OCI_WASM_ARTIFACT_TYPE, OCI_WASM_CONFIG_MEDIA_TYPE,
    OCI_WASM_LAYER_MEDIA_TYPE,
};
use crate::DriftError;

/// Strict maximum OCI manifest/config/layer blob size (`32 MiB`).
pub const MAX_OCI_BLOB_BYTES: usize = 32 * 1024 * 1024;

/// Maximum compressed air-gapped `.tar.gz` archive size read from disk (`64 MiB`).
pub const MAX_AIRGAPPED_ARCHIVE_BYTES: usize = MAX_OCI_BLOB_BYTES * 2;

/// Maximum total decompressed / extracted bytes permitted from an air-gapped `.tar.gz` bundle (`64 MiB`).
pub const MAX_AIRGAPPED_EXTRACTED_BYTES: usize = MAX_OCI_BLOB_BYTES * 2;

/// Maximum number of entries permitted inside an air-gapped OCI tar archive.
const MAX_AIRGAPPED_TAR_ENTRIES: usize = 256;

/// Maximum cached OCI Bearer tokens retained per client instance.
const MAX_TOKEN_CACHE_ENTRIES: usize = 1024;

/// Parsed OCI Distribution Spec v1.1 artifact reference (`host[:port]/repo[:tag]` or `@sha256:<64hex>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OciImageReference {
    pub registry: String,
    pub repository: String,
    pub reference: String,
    pub pinned_sha256: Option<String>,
}

/// Parses an OCI image/artifact reference of the form:
/// - `host[:port]/repo[/subpath][:tag]`
/// - `host[:port]/repo[/subpath]@sha256:<64hex>`
/// - `host[:port]/repo[/subpath]:tag@sha256:<64hex>`
pub fn parse_oci_reference(raw_ref: &str) -> Result<OciImageReference, DriftError> {
    let trimmed = raw_ref
        .trim()
        .strip_prefix("oci://")
        .or_else(|| raw_ref.trim().strip_prefix("https://"))
        .unwrap_or_else(|| raw_ref.trim());

    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(DriftError::OciRegistry(format!(
            "invalid empty or control-containing OCI reference `{raw_ref}`"
        )));
    }

    let (registry, remainder) = trimmed.split_once('/').ok_or_else(|| {
        DriftError::OciRegistry(format!(
            "OCI reference `{raw_ref}` must include `<registry>/<repository>`"
        ))
    })?;
    if registry.is_empty() || remainder.is_empty() {
        return Err(DriftError::OciRegistry(format!(
            "OCI reference `{raw_ref}` has empty registry or repository"
        )));
    }

    let (repo_and_optional_tag, pinned_sha256) = match remainder.split_once('@') {
        Some((before_at, digest_part)) => {
            let hex = digest_part.strip_prefix("sha256:").ok_or_else(|| {
                DriftError::OciRegistry(format!(
                    "OCI digest `{digest_part}` in `{raw_ref}` must use `sha256:<64hex>`"
                ))
            })?;
            if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(DriftError::OciRegistry(format!(
                    "OCI digest `{digest_part}` in `{raw_ref}` is not 64 hex characters"
                )));
            }
            (before_at, Some(hex.to_ascii_lowercase()))
        }
        None => (remainder, None),
    };

    // A `:tag` can only occur after the last `/` in `repo_and_optional_tag`.
    let last_slash = repo_and_optional_tag.rfind('/');
    let colon_after_slash = match last_slash {
        Some(slash_idx) => repo_and_optional_tag[slash_idx + 1..]
            .find(':')
            .map(|rel| slash_idx + 1 + rel),
        None => repo_and_optional_tag.find(':'),
    };

    let (repository, explicit_tag) = match colon_after_slash {
        Some(colon_idx) => {
            let repo = &repo_and_optional_tag[..colon_idx];
            let tag = &repo_and_optional_tag[colon_idx + 1..];
            if tag.is_empty() {
                return Err(DriftError::OciRegistry(format!(
                    "OCI reference `{raw_ref}` has trailing `:` with empty tag"
                )));
            }
            (repo, Some(tag))
        }
        None => (repo_and_optional_tag, None),
    };

    if repository.is_empty()
        || repository.starts_with('/')
        || repository.ends_with('/')
        || repository
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(DriftError::OciRegistry(format!(
            "invalid OCI repository path `{repository}` in `{raw_ref}`"
        )));
    }

    let reference = if let Some(ref hex) = pinned_sha256 {
        format!("sha256:{hex}")
    } else if let Some(tag) = explicit_tag {
        tag.to_string()
    } else {
        "latest".to_string()
    };

    Ok(OciImageReference {
        registry: registry.to_string(),
        repository: repository.to_string(),
        reference,
        pinned_sha256,
    })
}

#[derive(Debug, Clone)]
enum OciAuthConfig {
    None,
    Basic { username: String, password: String },
    Bearer(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BearerChallenge {
    realm: String,
    service: Option<String>,
    scope: Option<String>,
}

type TokenCacheKey = (String, String, String);

/// Production OCI Distribution Spec v1.1 registry client over HTTPS (`reqwest` + `rustls`).
#[derive(Clone)]
pub struct OciRegistryClient {
    http: reqwest::Client,
    root_certs_pem: Vec<Vec<u8>>,
    auth: OciAuthConfig,
    token_cache: Arc<Mutex<BTreeMap<TokenCacheKey, String>>>,
    allow_insecure_http: bool,
}

impl std::fmt::Debug for OciRegistryClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OciRegistryClient")
            .field("root_certs_count", &self.root_certs_pem.len())
            .field("allow_insecure_http", &self.allow_insecure_http)
            .finish_non_exhaustive()
    }
}

impl Default for OciRegistryClient {
    fn default() -> Self {
        Self::new()
    }
}

impl OciRegistryClient {
    /// Creates a new TLS-verified `OciRegistryClient` backed by `reqwest` + `rustls`.
    pub fn new() -> Self {
        let http =
            build_rustls_client_with_policy(&[], false).expect("default rustls reqwest client");
        Self {
            http,
            root_certs_pem: Vec::new(),
            auth: OciAuthConfig::None,
            token_cache: Arc::new(Mutex::new(BTreeMap::new())),
            allow_insecure_http: false,
        }
    }

    /// Trusts an additional PEM-encoded root or self-signed X.509 certificate for TLS connections.
    pub fn with_root_certificate_pem(mut self, pem: &[u8]) -> Result<Self, DriftError> {
        self.root_certs_pem.push(pem.to_vec());
        self.http =
            build_rustls_client_with_policy(&self.root_certs_pem, self.allow_insecure_http)?;
        Ok(self)
    }

    /// Configures HTTP Basic credentials (`username` / `password`), also forwarded during
    /// `401 WWW-Authenticate: Bearer` token realm exchanges.
    pub fn with_credentials(
        mut self,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        self.auth = OciAuthConfig::Basic {
            username: username.into(),
            password: password.into(),
        };
        self
    }

    /// Configures a static OAuth2 / registry Bearer token.
    pub fn with_bearer_token(mut self, token: impl Into<String>) -> Self {
        self.auth = OciAuthConfig::Bearer(token.into());
        self
    }

    /// Controls whether plain `http://` is used instead of `https://` (defaults to `false`).
    pub fn with_insecure_http(mut self, allow_http: bool) -> Self {
        self.allow_insecure_http = allow_http;
        if let Ok(rebuilt) =
            build_rustls_client_with_policy(&self.root_certs_pem, self.allow_insecure_http)
        {
            self.http = rebuilt;
        }
        self
    }

    fn scheme(&self) -> &'static str {
        if self.allow_insecure_http {
            "http"
        } else {
            "https"
        }
    }

    fn allow_loopback(&self) -> bool {
        self.allow_insecure_http || !self.root_certs_pem.is_empty()
    }

    async fn validate_target_url(&self, raw_url: &str) -> Result<reqwest::Url, DriftError> {
        validate_oci_target_url(raw_url, self.allow_insecure_http, self.allow_loopback()).await
    }

    /// Verifies `manifest` + `wasm_bytes`, uploads the config and `.wasm` layer blobs via
    /// `POST /v2/<repo>/blobs/uploads/` -> `PUT <upload_url>?digest=sha256:...`, and publishes
    /// the OCI v1.1 artifact manifest via `PUT /v2/<repo>/manifests/<ref>`, returning `sha256:<hex>`.
    pub async fn push_wasm_extension(
        &self,
        oci_ref: &str,
        manifest: &WasmExtensionManifest,
        wasm_bytes: &[u8],
    ) -> Result<String, DriftError> {
        verify_wasm_extension_bytes(manifest, wasm_bytes)?;
        if wasm_bytes.len() > MAX_OCI_BLOB_BYTES {
            return Err(DriftError::OciRegistry(format!(
                "Wasm extension `{}` size {} exceeds 32 MiB limit",
                manifest.name,
                wasm_bytes.len()
            )));
        }

        let parsed = parse_oci_reference(oci_ref)?;

        let config_bytes = serde_json::to_vec_pretty(manifest).map_err(|e| {
            DriftError::OciRegistry(format!("failed to serialize config JSON: {e}"))
        })?;
        let config_digest = format!("sha256:{}", sha256_hex(&config_bytes));
        let wasm_digest = format!("sha256:{}", sha256_hex(wasm_bytes));

        self.upload_blob(&parsed, &config_digest, &config_bytes)
            .await?;
        self.upload_blob(&parsed, &wasm_digest, wasm_bytes).await?;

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
                    "digest": wasm_digest,
                    "size": wasm_bytes.len(),
                }
            ],
            "annotations": {
                "io.makefast.extension.name": manifest.name,
                "org.opencontainers.image.ref.name": manifest.oci_ref,
            }
        });
        let manifest_bytes = serde_json::to_vec_pretty(&oci_manifest_json).map_err(|e| {
            DriftError::OciRegistry(format!("failed to serialize OCI manifest: {e}"))
        })?;
        let manifest_digest = format!("sha256:{}", sha256_hex(&manifest_bytes));

        let target_ref = if parsed.pinned_sha256.is_some() {
            manifest_digest.as_str()
        } else {
            parsed.reference.as_str()
        };

        let manifest_url = format!(
            "{}://{}/v2/{}/manifests/{}",
            self.scheme(),
            parsed.registry,
            parsed.repository,
            target_ref
        );

        let mut headers = HeaderMap::new();
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static(OCI_MANIFEST_MEDIA_TYPE),
        );

        let push_scope = format!("repository:{}:pull,push", parsed.repository);
        let resp = self
            .send_with_bearer_challenge(
                &parsed.registry,
                &parsed.repository,
                &push_scope,
                reqwest::Method::PUT,
                &manifest_url,
                headers,
                Some(manifest_bytes),
            )
            .await?;

        if !matches!(resp.status(), StatusCode::CREATED | StatusCode::OK) {
            let status = resp.status();
            let body = read_bounded_body(resp, 16 * 1024).await.unwrap_or_default();
            return Err(DriftError::OciRegistry(format!(
                "OCI manifest PUT `{manifest_url}` failed with HTTP {status}: {}",
                String::from_utf8_lossy(&body)
            )));
        }

        if let Some(srv_digest) = resp
            .headers()
            .get("Docker-Content-Digest")
            .and_then(|v| v.to_str().ok())
        {
            if !srv_digest.eq_ignore_ascii_case(&manifest_digest) {
                return Err(DriftError::OciRegistry(format!(
                    "registry returned unexpected Docker-Content-Digest `{srv_digest}` (expected `{manifest_digest}`)"
                )));
            }
        }

        Ok(manifest_digest)
    }

    /// Pulls an OCI v1.1 Wasm extension artifact, enforces strict `<= 32 MiB` size bounds,
    /// cryptographically verifies manifest/config/layer SHA-256 digests and capability policy,
    /// and returns `(manifest, wasm_bytes)`.
    pub async fn pull_wasm_extension(
        &self,
        oci_ref: &str,
        expected_manifest: Option<&WasmExtensionManifest>,
    ) -> Result<(WasmExtensionManifest, Vec<u8>), DriftError> {
        let parsed = parse_oci_reference(oci_ref)?;
        let manifest_url = format!(
            "{}://{}/v2/{}/manifests/{}",
            self.scheme(),
            parsed.registry,
            parsed.repository,
            parsed.reference
        );

        let mut headers = HeaderMap::new();
        headers.insert(
            ACCEPT,
            HeaderValue::from_str(&format!(
                "{OCI_MANIFEST_MEDIA_TYPE}, {OCI_INDEX_MEDIA_TYPE}"
            ))
            .map_err(|e| DriftError::OciRegistry(e.to_string()))?,
        );

        let pull_scope = format!("repository:{}:pull", parsed.repository);
        let resp = self
            .send_with_bearer_challenge(
                &parsed.registry,
                &parsed.repository,
                &pull_scope,
                reqwest::Method::GET,
                &manifest_url,
                headers,
                None,
            )
            .await?;

        if resp.status() != StatusCode::OK {
            return Err(DriftError::OciRegistry(format!(
                "OCI manifest GET `{manifest_url}` failed with HTTP {}",
                resp.status()
            )));
        }

        let manifest_bytes = read_bounded_body(resp, MAX_OCI_BLOB_BYTES).await?;
        if let Some(ref expected_hex) = parsed.pinned_sha256 {
            let actual_hex = sha256_hex(&manifest_bytes);
            if &actual_hex != expected_hex {
                return Err(DriftError::OciRegistry(format!(
                    "OCI manifest digest mismatch for `{oci_ref}`: expected `sha256:{expected_hex}`, computed `sha256:{actual_hex}`"
                )));
            }
        }

        let oci_manifest: Value = serde_json::from_slice(&manifest_bytes)
            .map_err(|e| DriftError::OciRegistry(format!("invalid OCI manifest JSON: {e}")))?;

        let config_desc = oci_manifest
            .get("config")
            .ok_or_else(|| DriftError::OciRegistry("OCI manifest missing `config`".to_string()))?;
        let config_digest = config_desc
            .get("digest")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                DriftError::OciRegistry("OCI manifest missing `config.digest`".to_string())
            })?;
        if let Some(sz) = config_desc.get("size").and_then(Value::as_u64) {
            if sz > MAX_OCI_BLOB_BYTES as u64 {
                return Err(DriftError::OciRegistry(format!(
                    "OCI config descriptor size {sz} exceeds 32 MiB cap"
                )));
            }
        }

        let config_bytes = self.fetch_verified_blob(&parsed, config_digest).await?;
        let ext_manifest: WasmExtensionManifest =
            serde_json::from_slice(&config_bytes).map_err(|e| {
                DriftError::OciRegistry(format!("invalid WasmExtensionManifest config blob: {e}"))
            })?;

        let layer_desc = oci_manifest
            .get("layers")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .ok_or_else(|| {
                DriftError::OciRegistry("OCI manifest contains zero layers".to_string())
            })?;
        let layer_digest = layer_desc
            .get("digest")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                DriftError::OciRegistry("OCI layer descriptor missing `digest`".to_string())
            })?;
        if let Some(sz) = layer_desc.get("size").and_then(Value::as_u64) {
            if sz > MAX_OCI_BLOB_BYTES as u64 {
                return Err(DriftError::OciRegistry(format!(
                    "OCI Wasm layer descriptor size {sz} exceeds 32 MiB cap"
                )));
            }
        }
        let layer_media_type = layer_desc
            .get("mediaType")
            .and_then(Value::as_str)
            .unwrap_or(OCI_WASM_LAYER_MEDIA_TYPE);

        let raw_layer_bytes = self.fetch_verified_blob(&parsed, layer_digest).await?;
        let wasm_bytes = if layer_media_type.ends_with("+gzip") {
            gunzip_bounded(&raw_layer_bytes, MAX_OCI_BLOB_BYTES)?
        } else {
            raw_layer_bytes
        };

        if let Some(expected) = expected_manifest {
            if expected.name != ext_manifest.name {
                return Err(DriftError::WasmVerificationFailed {
                    extension: expected.name.clone(),
                    reason: format!(
                        "pulled extension name `{}` does not match expected `{}`",
                        ext_manifest.name, expected.name
                    ),
                });
            }
            verify_wasm_extension_bytes(expected, &wasm_bytes)?;
        }

        verify_wasm_extension_bytes(&ext_manifest, &wasm_bytes)?;
        Ok((ext_manifest, wasm_bytes))
    }

    async fn upload_blob(
        &self,
        parsed: &OciImageReference,
        digest: &str,
        bytes: &[u8],
    ) -> Result<(), DriftError> {
        if bytes.len() > MAX_OCI_BLOB_BYTES {
            return Err(DriftError::OciRegistry(format!(
                "blob `{digest}` size {} exceeds 32 MiB limit",
                bytes.len()
            )));
        }

        let initiate_url = format!(
            "{}://{}/v2/{}/blobs/uploads/",
            self.scheme(),
            parsed.registry,
            parsed.repository
        );
        let push_scope = format!("repository:{}:pull,push", parsed.repository);
        let init_resp = self
            .send_with_bearer_challenge(
                &parsed.registry,
                &parsed.repository,
                &push_scope,
                reqwest::Method::POST,
                &initiate_url,
                HeaderMap::new(),
                Some(Vec::new()),
            )
            .await?;

        // Some registries support single-POST or return 202 Accepted with `Location`.
        if init_resp.status() != StatusCode::ACCEPTED {
            let status = init_resp.status();
            let body = read_bounded_body(init_resp, 16 * 1024)
                .await
                .unwrap_or_default();
            return Err(DriftError::OciRegistry(format!(
                "OCI blob upload initiation `{initiate_url}` failed with HTTP {status}: {}",
                String::from_utf8_lossy(&body)
            )));
        }

        let location = init_resp
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| {
                DriftError::OciRegistry(
                    "OCI registry 202 Accepted missing `Location` upload URL header".to_string(),
                )
            })?;

        let base_upload_url = if location.starts_with("https://") || location.starts_with("http://")
        {
            if !self.allow_insecure_http && location.starts_with("http://") {
                return Err(DriftError::OciRegistry(format!(
                    "refusing insecure HTTP upload Location `{location}`"
                )));
            }
            location.to_string()
        } else if location.starts_with('/') {
            format!("{}://{}{}", self.scheme(), parsed.registry, location)
        } else {
            format!("{}://{}/{}", self.scheme(), parsed.registry, location)
        };

        let separator = if base_upload_url.contains('?') {
            '&'
        } else {
            '?'
        };
        let put_url = format!("{base_upload_url}{separator}digest={digest}");
        let init_parsed_url = self.validate_target_url(&initiate_url).await?;
        let put_parsed_url = self.validate_target_url(&put_url).await?;

        let mut put_headers = HeaderMap::new();
        put_headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );

        let put_resp = if urls_same_origin(&init_parsed_url, &put_parsed_url) {
            self.send_with_bearer_challenge(
                &parsed.registry,
                &parsed.repository,
                &push_scope,
                reqwest::Method::PUT,
                &put_url,
                put_headers,
                Some(bytes.to_vec()),
            )
            .await?
        } else {
            // Cross-origin 202 Location: strip Authorization and never forward Basic/Bearer credentials.
            put_headers.remove(AUTHORIZATION);
            self.http
                .request(reqwest::Method::PUT, &put_url)
                .headers(put_headers)
                .body(bytes.to_vec())
                .send()
                .await
                .map_err(|e| {
                    DriftError::OciRegistry(format!("OCI cross-origin blob PUT `{put_url}` failed: {e}"))
                })?
        };

        if !matches!(put_resp.status(), StatusCode::CREATED | StatusCode::OK) {
            let status = put_resp.status();
            let body = read_bounded_body(put_resp, 16 * 1024)
                .await
                .unwrap_or_default();
            return Err(DriftError::OciRegistry(format!(
                "OCI blob PUT `{put_url}` failed with HTTP {status}: {}",
                String::from_utf8_lossy(&body)
            )));
        }

        Ok(())
    }

    async fn fetch_verified_blob(
        &self,
        parsed: &OciImageReference,
        digest: &str,
    ) -> Result<Vec<u8>, DriftError> {
        let expected_hex = digest.strip_prefix("sha256:").ok_or_else(|| {
            DriftError::OciRegistry(format!(
                "OCI blob digest `{digest}` must start with `sha256:`"
            ))
        })?;
        if expected_hex.len() != 64 || !expected_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(DriftError::OciRegistry(format!(
                "invalid sha256 blob digest `{digest}`"
            )));
        }
        let expected_lower = expected_hex.to_ascii_lowercase();

        let blob_url = format!(
            "{}://{}/v2/{}/blobs/sha256:{}",
            self.scheme(),
            parsed.registry,
            parsed.repository,
            expected_lower
        );
        let pull_scope = format!("repository:{}:pull", parsed.repository);
        let resp = self
            .send_with_bearer_challenge(
                &parsed.registry,
                &parsed.repository,
                &pull_scope,
                reqwest::Method::GET,
                &blob_url,
                HeaderMap::new(),
                None,
            )
            .await?;

        if resp.status() != StatusCode::OK {
            return Err(DriftError::OciRegistry(format!(
                "OCI blob GET `{blob_url}` failed with HTTP {}",
                resp.status()
            )));
        }

        let bytes = read_bounded_body(resp, MAX_OCI_BLOB_BYTES).await?;
        let actual_hex = sha256_hex(&bytes);
        if actual_hex != expected_lower {
            return Err(DriftError::OciRegistry(format!(
                "OCI blob SHA-256 mismatch: expected `sha256:{expected_lower}`, computed `sha256:{actual_hex}`"
            )));
        }

        Ok(bytes)
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_with_bearer_challenge(
        &self,
        registry: &str,
        repository: &str,
        scope: &str,
        method: reqwest::Method,
        url: &str,
        headers: HeaderMap,
        body: Option<Vec<u8>>,
    ) -> Result<reqwest::Response, DriftError> {
        let origin_url = self.validate_target_url(url).await?;
        let cache_key: TokenCacheKey = (
            registry.to_ascii_lowercase(),
            repository.to_string(),
            scope.to_string(),
        );

        let cached_token = {
            let guard = self
                .token_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.get(&cache_key).cloned()
        };

        let first_resp = self
            .dispatch_once(
                method.clone(),
                url,
                headers.clone(),
                body.clone(),
                cached_token.as_deref(),
            )
            .await?;

        if first_resp.status() != StatusCode::UNAUTHORIZED {
            return Ok(first_resp);
        }

        let Some(www_auth_raw) = first_resp
            .headers()
            .get(WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned)
        else {
            return Ok(first_resp);
        };

        let challenge = parse_www_authenticate_bearer(&www_auth_raw)?;
        let fresh_token = self.exchange_bearer_token(&origin_url, &challenge).await?;

        {
            let mut guard = self
                .token_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.len() >= MAX_TOKEN_CACHE_ENTRIES {
                guard.clear();
            }
            guard.insert(cache_key, fresh_token.clone());
        }

        self.dispatch_once(method, url, headers, body, Some(fresh_token.as_str()))
            .await
    }

    async fn dispatch_once(
        &self,
        method: reqwest::Method,
        url: &str,
        mut headers: HeaderMap,
        body: Option<Vec<u8>>,
        override_bearer: Option<&str>,
    ) -> Result<reqwest::Response, DriftError> {
        if let Some(token) = override_bearer {
            let hv = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|e| {
                DriftError::OciRegistry(format!("invalid Bearer token header: {e}"))
            })?;
            headers.insert(AUTHORIZATION, hv);
        } else {
            match &self.auth {
                OciAuthConfig::None => {}
                OciAuthConfig::Bearer(token) => {
                    let hv = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|e| {
                        DriftError::OciRegistry(format!("invalid Bearer token header: {e}"))
                    })?;
                    headers.insert(AUTHORIZATION, hv);
                }
                OciAuthConfig::Basic { username, password } => {
                    let encoded = BASE64_STANDARD.encode(format!("{username}:{password}"));
                    let hv = HeaderValue::from_str(&format!("Basic {encoded}")).map_err(|e| {
                        DriftError::OciRegistry(format!("invalid Basic auth header: {e}"))
                    })?;
                    headers.insert(AUTHORIZATION, hv);
                }
            }
        }

        let mut req = self.http.request(method, url).headers(headers);
        if let Some(payload) = body {
            req = req.body(payload);
        }
        req.send()
            .await
            .map_err(|e| DriftError::OciRegistry(format!("OCI HTTP request `{url}` failed: {e}")))
    }

    async fn exchange_bearer_token(
        &self,
        registry_origin: &reqwest::Url,
        challenge: &BearerChallenge,
    ) -> Result<String, DriftError> {
        let realm_url = self.validate_target_url(&challenge.realm).await?;

        let mut query_pairs: Vec<(&str, &str)> = Vec::new();
        if let Some(ref svc) = challenge.service {
            query_pairs.push(("service", svc.as_str()));
        }
        if let Some(ref scope) = challenge.scope {
            query_pairs.push(("scope", scope.as_str()));
        }

        let mut req = self.http.get(realm_url.clone()).query(&query_pairs);
        // Only forward Basic credentials when the token realm is strictly same-origin
        // (`scheme + host + port`) with the target registry. Cross-origin realms never receive
        // Basic credentials, preventing credential theft via malicious `WWW-Authenticate` challenges.
        if urls_same_origin(registry_origin, &realm_url) {
            if let OciAuthConfig::Basic { username, password } = &self.auth {
                req = req.basic_auth(username, Some(password));
            }
        }

        let resp = req.send().await.map_err(|e| {
            DriftError::OciRegistry(format!(
                "OCI Bearer token exchange with `{}` failed: {e}",
                challenge.realm
            ))
        })?;

        if resp.status() != StatusCode::OK {
            return Err(DriftError::OciRegistry(format!(
                "OCI Bearer token endpoint `{}` returned HTTP {}",
                challenge.realm,
                resp.status()
            )));
        }

        let body_bytes = read_bounded_body(resp, 64 * 1024).await?;
        let token_json: Value = serde_json::from_slice(&body_bytes).map_err(|e| {
            DriftError::OciRegistry(format!("invalid JSON from OCI token endpoint: {e}"))
        })?;

        let token = token_json
            .get("token")
            .or_else(|| token_json.get("access_token"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                DriftError::OciRegistry(
                    "OCI Bearer token response missing non-empty `token` or `access_token`"
                        .to_string(),
                )
            })?;

        Ok(token.to_string())
    }
}

fn urls_same_origin(a: &reqwest::Url, b: &reqwest::Url) -> bool {
    a.scheme().eq_ignore_ascii_case(b.scheme())
        && a.host_str()
            .zip(b.host_str())
            .is_some_and(|(ha, hb)| ha.eq_ignore_ascii_case(hb))
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Validates an OCI registry, token realm, or upload location URL against SSRF rules:
/// - Requires `https://` unless `allow_insecure_http` is enabled,
/// - Rejects embedded URL credentials (`user:pass@host`),
/// - Blocks cloud metadata endpoints ALWAYS (`169.254.169.254`, `fd00:ec2::254`,
///   `metadata.google.internal`, `100.100.100.200`),
/// - Blocks RFC 1918, link-local, ULA, CGNAT, unspecified, multicast, and reserved IPs ALWAYS,
/// - Blocks loopback (`127.0.0.0/8`, `::1`, `localhost`) unless `allow_loopback` is true,
/// - Resolves hostnames via DNS and validates every returned IP address.
pub(crate) async fn validate_oci_target_url(
    raw_url: &str,
    allow_insecure_http: bool,
    allow_loopback: bool,
) -> Result<reqwest::Url, DriftError> {
    let url = reqwest::Url::parse(raw_url)
        .map_err(|e| DriftError::OciRegistry(format!("invalid OCI URL `{raw_url}`: {e}")))?;

    match url.scheme() {
        "https" => {}
        "http" if allow_insecure_http => {}
        "http" => {
            return Err(DriftError::OciRegistry(format!(
                "refusing insecure HTTP OCI URL `{raw_url}` (https:// required)"
            )));
        }
        other => {
            return Err(DriftError::OciRegistry(format!(
                "unsupported URL scheme `{other}` in OCI URL `{raw_url}`"
            )));
        }
    }

    if !url.username().is_empty() || url.password().is_some() {
        return Err(DriftError::OciRegistry(format!(
            "OCI URL `{raw_url}` must not embed userinfo credentials"
        )));
    }

    let raw_host = url.host_str().ok_or_else(|| {
        DriftError::OciRegistry(format!("OCI URL `{raw_url}` is missing a host"))
    })?;
    let host_norm = raw_host
        .trim_matches(|c| c == '[' || c == ']')
        .trim_end_matches('.')
        .to_ascii_lowercase();

    if host_norm.is_empty() {
        return Err(DriftError::OciRegistry(format!(
            "OCI URL `{raw_url}` has an empty host"
        )));
    }

    if matches!(
        host_norm.as_str(),
        "metadata.google.internal"
            | "metadata"
            | "instance-data"
            | "169.254.169.254"
            | "fd00:ec2::254"
            | "100.100.100.200"
    ) {
        return Err(DriftError::OciRegistry(format!(
            "blocked cloud instance metadata host `{host_norm}`"
        )));
    }

    if let Ok(ip) = IpAddr::from_str(&host_norm) {
        validate_ssrf_ip(ip, allow_loopback)?;
        return Ok(url);
    }

    if host_norm == "localhost" || host_norm.ends_with(".localhost") {
        if !allow_loopback {
            return Err(DriftError::OciRegistry(format!(
                "blocked loopback host `{host_norm}`"
            )));
        }
        return Ok(url);
    }

    let port = url.port_or_known_default().unwrap_or(443);
    let resolved = tokio::net::lookup_host((host_norm.as_str(), port))
        .await
        .map_err(|e| {
            DriftError::OciRegistry(format!(
                "DNS lookup failed for OCI host `{host_norm}`: {e}"
            ))
        })?;

    let mut saw_any = false;
    for sock_addr in resolved {
        saw_any = true;
        validate_ssrf_ip(sock_addr.ip(), allow_loopback)?;
    }
    if !saw_any {
        return Err(DriftError::OciRegistry(format!(
            "DNS lookup returned no addresses for OCI host `{host_norm}`"
        )));
    }

    Ok(url)
}

/// Validates an IP address against SSRF protections.
///
/// Always blocks metadata IPs, unspecified, RFC 1918 private ranges, link-local,
/// ULA (`fc00::/7`), CGNAT (`100.64.0.0/10`), multicast, broadcast, and reserved ranges.
/// Blocks loopback (`127.0.0.0/8`, `::1`) unless `allow_loopback` is true.
pub fn validate_ssrf_ip(ip: IpAddr, allow_loopback: bool) -> Result<(), DriftError> {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, d] = v4.octets();
            if (a == 169 && b == 254 && c == 169 && d == 254)
                || (a == 100 && b == 100 && c == 100 && d == 200)
            {
                return Err(DriftError::OciRegistry(format!(
                    "blocked cloud instance metadata IP `{v4}`"
                )));
            }
            if a == 0 {
                return Err(DriftError::OciRegistry(format!(
                    "blocked unspecified IPv4 address `{v4}`"
                )));
            }
            if a == 127 {
                if !allow_loopback {
                    return Err(DriftError::OciRegistry(format!(
                        "blocked loopback IPv4 address `{v4}`"
                    )));
                }
                return Ok(());
            }
            if a == 10
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && b == 168)
            {
                return Err(DriftError::OciRegistry(format!(
                    "blocked RFC 1918 private IPv4 address `{v4}`"
                )));
            }
            if a == 169 && b == 254 {
                return Err(DriftError::OciRegistry(format!(
                    "blocked link-local IPv4 address `{v4}`"
                )));
            }
            if a == 100 && (64..=127).contains(&b) {
                return Err(DriftError::OciRegistry(format!(
                    "blocked CGNAT IPv4 address `{v4}`"
                )));
            }
            if v4.is_broadcast() || v4.is_multicast() || a >= 240 {
                return Err(DriftError::OciRegistry(format!(
                    "blocked reserved/multicast IPv4 address `{v4}`"
                )));
            }
            Ok(())
        }
        IpAddr::V6(v6) => {
            if let Some(mapped_v4) = v6.to_ipv4_mapped() {
                return validate_ssrf_ip(IpAddr::V4(mapped_v4), allow_loopback);
            }
            if v6 == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254) {
                return Err(DriftError::OciRegistry(format!(
                    "blocked cloud instance metadata IPv6 address `{v6}`"
                )));
            }
            if v6.is_unspecified() {
                return Err(DriftError::OciRegistry(format!(
                    "blocked unspecified IPv6 address `{v6}`"
                )));
            }
            if v6.is_loopback() {
                if !allow_loopback {
                    return Err(DriftError::OciRegistry(format!(
                        "blocked loopback IPv6 address `{v6}`"
                    )));
                }
                return Ok(());
            }
            let seg0 = v6.segments()[0];
            if (seg0 & 0xffc0) == 0xfe80 {
                return Err(DriftError::OciRegistry(format!(
                    "blocked link-local IPv6 address `{v6}`"
                )));
            }
            if (seg0 & 0xfe00) == 0xfc00 {
                return Err(DriftError::OciRegistry(format!(
                    "blocked ULA private IPv6 address `{v6}`"
                )));
            }
            if v6.is_multicast() {
                return Err(DriftError::OciRegistry(format!(
                    "blocked multicast IPv6 address `{v6}`"
                )));
            }
            Ok(())
        }
    }
}

pub(crate) fn build_rustls_client(
    root_certs_pem: &[Vec<u8>],
) -> Result<reqwest::Client, DriftError> {
    build_rustls_client_with_policy(root_certs_pem, false)
}

pub(crate) fn build_rustls_client_with_policy(
    root_certs_pem: &[Vec<u8>],
    _allow_insecure_http: bool,
) -> Result<reqwest::Client, DriftError> {
    let _ = rustls::crypto::ring::default_provider().install_default();

    // Disable automatic HTTP redirects to prevent redirect-based SSRF and
    // cross-origin Authorization header leakage.
    let mut builder = reqwest::Client::builder()
        .use_rustls_tls()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30));

    for pem in root_certs_pem {
        let certs = match reqwest::Certificate::from_pem_bundle(pem) {
            Ok(list) if !list.is_empty() => list,
            _ => vec![reqwest::Certificate::from_pem(pem).map_err(|e| {
                DriftError::OciRegistry(format!("invalid root certificate PEM: {e}"))
            })?],
        };
        for cert in certs {
            builder = builder.add_root_certificate(cert);
        }
    }

    builder.build().map_err(|e| {
        DriftError::OciRegistry(format!("failed to construct rustls HTTP client: {e}"))
    })
}

async fn read_bounded_body(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, DriftError> {
    if let Some(cl) = resp.content_length() {
        if cl > max_bytes as u64 {
            return Err(DriftError::OciRegistry(format!(
                "response Content-Length {cl} exceeds maximum permitted {max_bytes} bytes"
            )));
        }
    }

    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| DriftError::OciRegistry(format!("error reading HTTP response stream: {e}")))?
    {
        let next_len = buf.len().saturating_add(chunk.len());
        if next_len > max_bytes {
            return Err(DriftError::OciRegistry(format!(
                "response body exceeded maximum permitted {max_bytes} bytes"
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

fn gunzip_bounded(compressed: &[u8], max_bytes: usize) -> Result<Vec<u8>, DriftError> {
    let decoder = GzDecoder::new(compressed);
    let mut limited = decoder.take((max_bytes as u64) + 1);
    let mut out = Vec::new();
    limited
        .read_to_end(&mut out)
        .map_err(|e| DriftError::OciRegistry(format!("invalid gzipped OCI layer: {e}")))?;
    if out.len() > max_bytes {
        return Err(DriftError::OciRegistry(format!(
            "decompressed OCI layer exceeds {max_bytes} byte limit"
        )));
    }
    Ok(out)
}

/// Parses `WWW-Authenticate: Bearer realm="...",service="...",scope="..."` headers.
fn parse_www_authenticate_bearer(header_val: &str) -> Result<BearerChallenge, DriftError> {
    let trimmed = header_val.trim();
    let rest = if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("bearer ") {
        trimmed[7..].trim()
    } else {
        return Err(DriftError::OciRegistry(format!(
            "unsupported WWW-Authenticate scheme in `{header_val}` (expected `Bearer`)"
        )));
    };

    let params = parse_auth_kv_params(rest);
    let realm = params
        .get("realm")
        .cloned()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            DriftError::OciRegistry(format!(
                "WWW-Authenticate Bearer challenge missing `realm`: `{header_val}`"
            ))
        })?;

    Ok(BearerChallenge {
        realm,
        service: params.get("service").cloned().filter(|s| !s.is_empty()),
        scope: params.get("scope").cloned().filter(|s| !s.is_empty()),
    })
}

fn parse_auth_kv_params(raw: &str) -> BTreeMap<String, String> {
    let chars: Vec<char> = raw.chars().collect();
    let len = chars.len();
    let mut i = 0usize;
    let mut out = BTreeMap::new();

    while i < len {
        while i < len && (chars[i].is_whitespace() || chars[i] == ',') {
            i += 1;
        }
        if i >= len {
            break;
        }
        let key_start = i;
        while i < len && chars[i] != '=' && chars[i] != ',' && !chars[i].is_whitespace() {
            i += 1;
        }
        let key: String = chars[key_start..i]
            .iter()
            .collect::<String>()
            .to_ascii_lowercase();
        while i < len && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= len || chars[i] != '=' {
            while i < len && chars[i] != ',' {
                i += 1;
            }
            continue;
        }
        i += 1; // skip `=`
        while i < len && chars[i].is_whitespace() {
            i += 1;
        }
        let mut val = String::new();
        if i < len && chars[i] == '"' {
            i += 1;
            while i < len {
                if chars[i] == '\\' && i + 1 < len {
                    i += 1;
                    val.push(chars[i]);
                    i += 1;
                    continue;
                }
                if chars[i] == '"' {
                    i += 1;
                    break;
                }
                val.push(chars[i]);
                i += 1;
            }
        } else {
            let val_start = i;
            while i < len && chars[i] != ',' && !chars[i].is_whitespace() {
                i += 1;
            }
            val = chars[val_start..i].iter().collect();
        }
        if !key.is_empty() {
            out.insert(key, val);
        }
    }

    out
}

// ===========================================================================
// Air-Gapped `.tar.gz` OCI Image Layout v1.0 Bundle Exporter & Importer
// ===========================================================================

/// Exports a verified Wasm extension into a self-contained, air-gapped POSIX ustar `.tar.gz`
/// archive containing the complete OCI Image Layout v1.0 (`oci-layout`, `index.json`, and
/// `blobs/sha256/*`).
pub fn export_airgapped_oci_bundle(
    staging_dir: &Path,
    archive_path: &Path,
    manifest: &WasmExtensionManifest,
    wasm_bytes: &[u8],
) -> Result<OciWasmBundleMetadata, DriftError> {
    let meta = package_wasm_oci_layout(staging_dir, manifest, wasm_bytes)?;

    let config_hex = meta
        .config_digest
        .strip_prefix("sha256:")
        .unwrap_or(&meta.config_digest);
    let wasm_hex = meta
        .wasm_layer_digest
        .strip_prefix("sha256:")
        .unwrap_or(&meta.wasm_layer_digest);
    let manifest_hex = meta
        .manifest_digest
        .strip_prefix("sha256:")
        .unwrap_or(&meta.manifest_digest);

    let relative_files = [
        "oci-layout".to_string(),
        "index.json".to_string(),
        format!("blobs/sha256/{config_hex}"),
        format!("blobs/sha256/{wasm_hex}"),
        format!("blobs/sha256/{manifest_hex}"),
    ];

    let mut tar_stream = Vec::new();
    for rel in &relative_files {
        let content = fs::read(staging_dir.join(rel))
            .map_err(|e| DriftError::OciLayout(format!("failed reading `{rel}`: {e}")))?;
        append_ustar_file(&mut tar_stream, rel, &content)?;
    }
    // Standard 2 x 512-byte zero EOF blocks
    tar_stream.extend_from_slice(&[0u8; 1024]);

    let out_file = fs::File::create(archive_path).map_err(|e| {
        DriftError::OciLayout(format!(
            "failed to create air-gapped archive `{}`: {e}",
            archive_path.display()
        ))
    })?;
    let mut gz = GzEncoder::new(out_file, Compression::default());
    gz.write_all(&tar_stream)
        .and_then(|_| gz.finish().map(|_| ()))
        .map_err(|e| DriftError::OciLayout(format!("failed writing `.tar.gz` bundle: {e}")))?;

    Ok(meta)
}

/// Imports and cryptographically verifies an air-gapped `.tar.gz` OCI Image Layout v1.0
/// Wasm extension bundle into `extract_dir`.
///
/// Security guarantees:
/// - Caps both compressed archive read size and total decompressed/extracted size,
/// - Verifies POSIX/ustar tar header checksums on every entry,
/// - Rejects symlinks, hardlinks, device/FIFO/PAX special entries, backslashes, `..`,
///   and absolute paths,
/// - Cryptographically verifies `oci-layout`, `index.json`, manifest, config, and Wasm layer
///   SHA-256 digests and capability policy completely in memory BEFORE writing any file
///   to `extract_dir` (so invalid or tampered bundles never leave partial files behind).
pub fn import_airgapped_oci_bundle(
    archive_path: &Path,
    extract_dir: &Path,
) -> Result<(WasmExtensionManifest, Vec<u8>), DriftError> {
    let file = fs::File::open(archive_path).map_err(|e| {
        DriftError::OciLayout(format!(
            "failed to open air-gapped archive `{}`: {e}",
            archive_path.display()
        ))
    })?;
    let mut compressed = Vec::new();
    file.take((MAX_AIRGAPPED_ARCHIVE_BYTES as u64) + 1)
        .read_to_end(&mut compressed)
        .map_err(|e| {
            DriftError::OciLayout(format!(
                "failed to read air-gapped archive `{}`: {e}",
                archive_path.display()
            ))
        })?;
    if compressed.len() > MAX_AIRGAPPED_ARCHIVE_BYTES {
        return Err(DriftError::OciLayout(format!(
            "air-gapped archive exceeds maximum compressed size of {MAX_AIRGAPPED_ARCHIVE_BYTES} bytes"
        )));
    }

    let tar_bytes = gunzip_bounded(&compressed, MAX_AIRGAPPED_EXTRACTED_BYTES)?;
    let parsed_entries = parse_ustar_archive_in_memory(&tar_bytes)?;
    let (ext_manifest, wasm_bytes) = verify_oci_layout_in_memory(&parsed_entries)?;

    write_verified_oci_entries(extract_dir, &parsed_entries)?;
    Ok((ext_manifest, wasm_bytes))
}

fn append_ustar_file(out: &mut Vec<u8>, rel_path: &str, content: &[u8]) -> Result<(), DriftError> {
    let path_bytes = rel_path.as_bytes();
    if path_bytes.is_empty() || path_bytes.len() > 100 {
        return Err(DriftError::OciLayout(format!(
            "ustar path `{rel_path}` exceeds 100-byte header name field"
        )));
    }

    let mut header = [0u8; 512];
    header[..path_bytes.len()].copy_from_slice(path_bytes);
    write_octal_field(&mut header[100..108], 0o644, 7);
    write_octal_field(&mut header[108..116], 0, 7);
    write_octal_field(&mut header[116..124], 0, 7);
    write_octal_field(&mut header[124..136], content.len() as u64, 11);
    write_octal_field(&mut header[136..148], 0, 11);
    header[148..156].fill(b' ');
    header[156] = b'0'; // regular file
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");

    let checksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    write_octal_field(&mut header[148..155], u64::from(checksum), 6);
    header[155] = b' ';

    out.extend_from_slice(&header);
    out.extend_from_slice(content);
    let rem = content.len() % 512;
    if rem != 0 {
        let pad = 512 - rem;
        out.resize(out.len() + pad, 0);
    }
    Ok(())
}

fn write_octal_field(slot: &mut [u8], val: u64, digits: usize) {
    let formatted = format!("{val:0width$o}", width = digits);
    let bytes = formatted.as_bytes();
    let copy_len = bytes.len().min(digits);
    slot[..copy_len].copy_from_slice(&bytes[bytes.len() - copy_len..]);
    if slot.len() > copy_len {
        slot[copy_len] = 0;
    }
}

fn parse_ustar_archive_in_memory(
    tar_bytes: &[u8],
) -> Result<BTreeMap<String, Vec<u8>>, DriftError> {
    let mut entries: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut offset = 0usize;
    let mut entry_count = 0usize;
    let mut total_extracted_bytes = 0usize;

    while offset + 512 <= tar_bytes.len() {
        let header = &tar_bytes[offset..offset + 512];
        offset += 512;
        if header.iter().all(|&b| b == 0) {
            break;
        }

        entry_count += 1;
        if entry_count > MAX_AIRGAPPED_TAR_ENTRIES {
            return Err(DriftError::OciLayout(format!(
                "OCI tar bundle exceeds maximum of {MAX_AIRGAPPED_TAR_ENTRIES} entries"
            )));
        }

        // 1. Verify POSIX/ustar header checksum.
        verify_ustar_header_checksum(header)?;

        // 2. Strictly validate tar entry typeflag: allow ONLY regular files (`b'0'`/`0`)
        //    and directories (`b'5'`). Reject symlinks (`b'2'`), hardlinks (`b'1'`),
        //    device nodes, FIFOs, PAX headers, GNU extensions, etc.
        let typeflag = header[156];
        match typeflag {
            b'0' | 0 | b'5' => {}
            b'1' => {
                return Err(DriftError::OciLayout(
                    "hardlink entries are forbidden in OCI tar bundle".to_string(),
                ));
            }
            b'2' => {
                return Err(DriftError::OciLayout(
                    "symlink entries are forbidden in OCI tar bundle".to_string(),
                ));
            }
            other => {
                return Err(DriftError::OciLayout(format!(
                    "unsupported tar entry typeflag 0x{other:02x} in OCI tar bundle"
                )));
            }
        }

        // 3. Reconstruct relative path (supporting ustar `prefix` + `name`) and validate strictly.
        let name_end = header[..100].iter().position(|&b| b == 0).unwrap_or(100);
        let name_part = std::str::from_utf8(&header[..name_end])
            .map_err(|e| DriftError::OciLayout(format!("invalid UTF-8 tar entry name: {e}")))?;

        let prefix_end = header[345..500]
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(155);
        let prefix_part = std::str::from_utf8(&header[345..345 + prefix_end])
            .map_err(|e| DriftError::OciLayout(format!("invalid UTF-8 tar entry prefix: {e}")))?;

        let raw_rel_name = if prefix_part.is_empty() {
            name_part.to_string()
        } else {
            format!("{prefix_part}/{name_part}")
        };
        let normalized_name = if typeflag == b'5' {
            raw_rel_name.trim_end_matches('/')
        } else {
            raw_rel_name.as_str()
        };
        validate_safe_tar_rel_path(normalized_name)?;

        // 4. Parse & validate octal size field.
        let size_str = std::str::from_utf8(&header[124..136])
            .map_err(|e| DriftError::OciLayout(format!("invalid UTF-8 tar size field: {e}")))?
            .trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
        let file_size = if size_str.is_empty() {
            0usize
        } else {
            usize::from_str_radix(size_str, 8).map_err(|e| {
                DriftError::OciLayout(format!("invalid tar octal size `{size_str}`: {e}"))
            })?
        };

        if typeflag == b'5' && file_size != 0 {
            return Err(DriftError::OciLayout(format!(
                "directory entry `{normalized_name}` in OCI tar bundle must have zero size"
            )));
        }

        total_extracted_bytes = total_extracted_bytes
            .checked_add(file_size)
            .ok_or_else(|| DriftError::OciLayout("tar total extracted size overflow".to_string()))?;
        if total_extracted_bytes > MAX_AIRGAPPED_EXTRACTED_BYTES {
            return Err(DriftError::OciLayout(format!(
                "OCI tar bundle extracted size exceeds {MAX_AIRGAPPED_EXTRACTED_BYTES} byte cap"
            )));
        }

        let content_end = offset
            .checked_add(file_size)
            .ok_or_else(|| DriftError::OciLayout("tar entry size overflow".to_string()))?;
        if content_end > tar_bytes.len() {
            return Err(DriftError::OciLayout(
                "truncated tar archive entry payload".to_string(),
            ));
        }

        if typeflag == b'0' || typeflag == 0 {
            if entries.contains_key(normalized_name) {
                return Err(DriftError::OciLayout(format!(
                    "duplicate tar entry `{normalized_name}` in OCI tar bundle"
                )));
            }
            entries.insert(
                normalized_name.to_string(),
                tar_bytes[offset..content_end].to_vec(),
            );
        }

        let blocks = file_size.div_ceil(512);
        let advance = blocks
            .checked_mul(512)
            .ok_or_else(|| DriftError::OciLayout("tar block offset overflow".to_string()))?;
        offset = offset
            .checked_add(advance)
            .ok_or_else(|| DriftError::OciLayout("tar stream offset overflow".to_string()))?;
    }

    if entries.is_empty() {
        return Err(DriftError::OciLayout(
            "OCI tar bundle contains zero regular files".to_string(),
        ));
    }

    Ok(entries)
}

fn verify_ustar_header_checksum(header: &[u8]) -> Result<(), DriftError> {
    let raw_cksum = std::str::from_utf8(&header[148..156])
        .map_err(|e| DriftError::OciLayout(format!("invalid UTF-8 tar header checksum: {e}")))?
        .trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
    if raw_cksum.is_empty() {
        return Err(DriftError::OciLayout(
            "tar header missing checksum field".to_string(),
        ));
    }
    let expected = u32::from_str_radix(raw_cksum, 8).map_err(|e| {
        DriftError::OciLayout(format!("invalid octal tar header checksum `{raw_cksum}`: {e}"))
    })?;

    let computed: u32 = header
        .iter()
        .enumerate()
        .map(|(idx, &b)| {
            if (148..156).contains(&idx) {
                u32::from(b' ')
            } else {
                u32::from(b)
            }
        })
        .sum();

    if computed != expected {
        return Err(DriftError::OciLayout(format!(
            "tar header checksum mismatch: header declares 0o{expected:o}, computed 0o{computed:o}"
        )));
    }
    Ok(())
}

fn validate_safe_tar_rel_path(rel_path: &str) -> Result<(), DriftError> {
    if rel_path.is_empty()
        || rel_path.starts_with('/')
        || rel_path.contains('\\')
        || rel_path.contains(':')
        || rel_path.chars().any(|c| c.is_control())
        || rel_path
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(DriftError::OciLayout(format!(
            "unsafe path `{rel_path}` in OCI tar bundle"
        )));
    }
    Ok(())
}

fn verify_oci_layout_in_memory(
    entries: &BTreeMap<String, Vec<u8>>,
) -> Result<(WasmExtensionManifest, Vec<u8>), DriftError> {
    // Verify every blob placed under `blobs/sha256/<hex>` matches its own digest name.
    for (rel_path, content) in entries {
        if let Some(hex_name) = rel_path.strip_prefix("blobs/sha256/") {
            if hex_name.len() != 64 || !hex_name.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(DriftError::OciLayout(format!(
                    "invalid OCI blob filename `{rel_path}` in bundle"
                )));
            }
            if content.len() > MAX_OCI_BLOB_BYTES {
                return Err(DriftError::OciLayout(format!(
                    "OCI blob `{rel_path}` exceeds {MAX_OCI_BLOB_BYTES} byte limit"
                )));
            }
            let actual = sha256_hex(content);
            if !actual.eq_ignore_ascii_case(hex_name) {
                return Err(DriftError::OciLayout(format!(
                    "OCI blob digest mismatch for `{rel_path}`: computed `sha256:{actual}`"
                )));
            }
        }
    }

    let layout_bytes = entries
        .get("oci-layout")
        .ok_or_else(|| DriftError::OciLayout("OCI bundle missing `oci-layout`".to_string()))?;
    let layout_json: Value = serde_json::from_slice(layout_bytes)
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

    let index_bytes = entries
        .get("index.json")
        .ok_or_else(|| DriftError::OciLayout("OCI bundle missing `index.json`".to_string()))?;
    let index_json: Value = serde_json::from_slice(index_bytes)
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
    let manifest_bytes = read_verified_memory_blob(entries, manifest_digest)?;
    let oci_manifest: Value = serde_json::from_slice(manifest_bytes)
        .map_err(|e| DriftError::OciLayout(format!("invalid OCI manifest JSON: {e}")))?;

    let config_digest = oci_manifest
        .get("config")
        .and_then(|c| c.get("digest"))
        .and_then(Value::as_str)
        .ok_or_else(|| DriftError::OciLayout("OCI manifest missing `config.digest`".to_string()))?;
    let config_bytes = read_verified_memory_blob(entries, config_digest)?;
    let ext_manifest: WasmExtensionManifest = serde_json::from_slice(config_bytes)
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
    let wasm_bytes = read_verified_memory_blob(entries, layer_digest)?.to_vec();

    verify_wasm_extension_bytes(&ext_manifest, &wasm_bytes)?;
    Ok((ext_manifest, wasm_bytes))
}

fn read_verified_memory_blob<'a>(
    entries: &'a BTreeMap<String, Vec<u8>>,
    digest: &str,
) -> Result<&'a [u8], DriftError> {
    let hex = digest.strip_prefix("sha256:").ok_or_else(|| {
        DriftError::OciLayout(format!("OCI digest `{digest}` must begin with `sha256:`"))
    })?;
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DriftError::OciLayout(format!(
            "invalid sha256 hex digest `{digest}`"
        )));
    }
    let hex_lower = hex.to_ascii_lowercase();
    let rel_key = format!("blobs/sha256/{hex_lower}");
    let bytes = entries
        .get(&rel_key)
        .ok_or_else(|| DriftError::OciLayout(format!("OCI bundle missing blob `{rel_key}`")))?;
    let actual_hex = sha256_hex(bytes);
    if actual_hex != hex_lower {
        return Err(DriftError::OciLayout(format!(
            "OCI blob digest mismatch: expected `sha256:{hex_lower}`, computed `sha256:{actual_hex}`"
        )));
    }
    Ok(bytes.as_slice())
}

fn write_verified_oci_entries(
    dest_dir: &Path,
    entries: &BTreeMap<String, Vec<u8>>,
) -> Result<(), DriftError> {
    create_dir_all_private(dest_dir)?;
    for (rel_name, bytes) in entries {
        let out_path = dest_dir.join(rel_name);
        if let Some(parent) = out_path.parent() {
            create_dir_all_private(parent)?;
        }
        fs::write(&out_path, bytes)
            .map_err(|e| DriftError::OciLayout(format!("failed writing `{rel_name}`: {e}")))?;
    }
    Ok(())
}

fn create_dir_all_private(dir: &Path) -> Result<(), DriftError> {
    fs::create_dir_all(dir)
        .map_err(|e| DriftError::OciLayout(format!("failed creating directory: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}
