//! Live Forge REST Adapter interface, HTTPS/TLS 1.3 (`rustls`) clients for GitHub REST v3
//! and GitLab REST v4, and GitHub App RS256 JWT installation token authentication
//! (`product-plan.md §2, §3.4, §7 Slice 1 & 6`).

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use bytes::{Bytes, BytesMut};
use chrono::{DateTime, Utc};
use http::header::{HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use http::{Method, Uri};
use mf_protocol::{GateAction, GateDecision, ProofBundleInput, RiskLevel};
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs1v15::SigningKey as RsaPkcs1v15SigningKey;
use rsa::pkcs8::DecodePrivateKey;
use rsa::signature::{SignatureEncoding, Signer};
use rsa::RsaPrivateKey;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;

use crate::error::ForgeMcpError;
use crate::github::{
    build_check_run_payload, plan_marked_comment_upsert_for_author, CommentUpsertPlan,
    PROOF_COMMENT_MARKER,
};

/// Maximum HTTP response payload read from upstream forge or webhook endpoints (16 MiB).
pub const MAX_FORGE_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_IDEMPOTENT_MAX_RETRIES: usize = 3;

/// Boxed `Send` future returned by [`ForgeAdapter`] trait methods so `Arc<dyn ForgeAdapter>`
/// works natively alongside concrete `.await` calls without external proc-macro crates.
pub type ForgeBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Supported Git hosting forge backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ForgeKind {
    GitHub,
    GitLab,
}

/// Outcome of upserting Makefast's single idempotent PR/MR Proof Comment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentUpsertOutcome {
    pub comment_id: u64,
    pub created: bool,
    #[serde(default)]
    pub html_url: Option<String>,
}

impl CommentUpsertOutcome {
    /// Returns `true` when an existing Makefast proof comment was updated in place (`PATCH`/`PUT`).
    pub fn updated(&self) -> bool {
        !self.created
    }
}

/// Summary of a newly opened Pull Request (GitHub) or Merge Request (GitLab).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenedPullRequest {
    pub number: u64,
    pub url: String,
    #[serde(default)]
    pub head_sha: Option<String>,
}

/// Common forge adapter contract across GitHub (`GitHubRestAdapter`) and GitLab (`GitLabRestAdapter`).
pub trait ForgeAdapter: Send + Sync {
    /// Identifies which forge backend this adapter targets.
    fn forge_kind(&self) -> ForgeKind;

    /// Fetches existing PR/MR comments, locates [`crate::PROOF_COMMENT_MARKER`], and either
    /// creates a single proof comment (`POST`) or updates the existing comment in place (`PATCH`/`PUT`).
    fn upsert_pr_proof_comment<'a>(
        &'a self,
        repo: &'a str,
        pr_number: u64,
        rendered_body: &'a str,
    ) -> ForgeBoxFuture<'a, Result<CommentUpsertOutcome, ForgeMcpError>>;

    /// Publishes a required status check (`POST .../check-runs` on GitHub, `POST .../statuses/{sha}` on GitLab).
    fn publish_check_run<'a>(
        &'a self,
        repo: &'a str,
        input: &'a ProofBundleInput,
        decision: &'a GateDecision,
        rendered_body: &'a str,
    ) -> ForgeBoxFuture<'a, Result<u64, ForgeMcpError>>;

    /// Opens a Pull Request / Merge Request from `head_branch` into `base_branch`.
    fn open_pull_request<'a>(
        &'a self,
        repo: &'a str,
        head_branch: &'a str,
        base_branch: &'a str,
        title: &'a str,
        body: &'a str,
    ) -> ForgeBoxFuture<'a, Result<OpenedPullRequest, ForgeMcpError>>;

    /// Merges the Pull Request / Merge Request if and only if
    /// `decision.action == GateAction::AutoMergeAllowed`; returns `Ok(false)` without
    /// making an HTTP merge call for any other gate action.
    fn merge_pull_request_if_allowed<'a>(
        &'a self,
        repo: &'a str,
        pr_number: u64,
        commit_title: &'a str,
        decision: &'a GateDecision,
    ) -> ForgeBoxFuture<'a, Result<bool, ForgeMcpError>>;
}

pub(crate) fn ensure_rustls_ring_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Builds a `rustls`-backed [`reqwest::Client`] with standard Makefast connect/request timeouts
/// and an optional PEM-encoded custom enterprise or test root CA certificate.
pub fn build_forge_http_client(
    root_cert_pem: Option<&[u8]>,
) -> Result<reqwest::Client, ForgeMcpError> {
    build_forge_http_client_with_timeouts(
        root_cert_pem,
        DEFAULT_CONNECT_TIMEOUT,
        DEFAULT_REQUEST_TIMEOUT,
    )
}

pub(crate) fn build_forge_http_client_with_timeouts(
    root_cert_pem: Option<&[u8]>,
    connect_timeout: Duration,
    request_timeout: Duration,
) -> Result<reqwest::Client, ForgeMcpError> {
    ensure_rustls_ring_provider();
    let mut builder = reqwest::Client::builder()
        .use_rustls_tls()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(connect_timeout)
        .timeout(request_timeout);

    if let Some(pem_bytes) = root_cert_pem {
        if pem_bytes.is_empty() {
            return Err(ForgeMcpError::InvalidInput(
                "root certificate PEM must not be empty".to_string(),
            ));
        }
        let certs = reqwest::Certificate::from_pem_bundle(pem_bytes)
            .or_else(|_| reqwest::Certificate::from_pem(pem_bytes).map(|c| vec![c]))
            .map_err(|e| {
                ForgeMcpError::InvalidInput(format!("invalid root certificate PEM: {e}"))
            })?;
        for cert in certs {
            builder = builder.add_root_certificate(cert);
        }
    }

    builder
        .build()
        .map_err(|e| ForgeMcpError::Http(format!("failed building HTTPS client: {e}")))
}

pub(crate) fn is_loopback_host(host: &str) -> bool {
    let clean = host.trim_matches(|c| c == '[' || c == ']');
    clean.eq_ignore_ascii_case("localhost")
        || clean
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

#[derive(Debug, Clone)]
pub(crate) struct ParsedHttpOrigin {
    pub(crate) raw: String,
    pub(crate) origin_base: String,
    pub(crate) base_path: String,
}

impl ParsedHttpOrigin {
    pub(crate) fn parse(raw: &str) -> Result<Self, ForgeMcpError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ForgeMcpError::InvalidInput(
                "api_base_url must not be empty".to_string(),
            ));
        }

        if !trimmed.starts_with("https://") && !trimmed.starts_with("http://") {
            return Err(ForgeMcpError::InvalidInput(format!(
                "api_base_url `{raw}` must start with `https://` or `http://`"
            )));
        }

        let uri: Uri = trimmed.parse().map_err(|e: http::uri::InvalidUri| {
            ForgeMcpError::InvalidInput(format!("invalid HTTP origin `{raw}`: {e}"))
        })?;

        let scheme = match uri.scheme_str() {
            Some("https") => "https",
            Some("http") => "http",
            Some(other) => {
                return Err(ForgeMcpError::InvalidInput(format!(
                    "unsupported URI scheme `{other}` in `{raw}` (expected `https` or `http`)"
                )));
            }
            None => {
                return Err(ForgeMcpError::InvalidInput(format!(
                    "api_base_url `{raw}` must start with `https://` or `http://`"
                )));
            }
        };

        let authority = uri
            .authority()
            .ok_or_else(|| {
                ForgeMcpError::InvalidInput(format!("missing host authority in `{raw}`"))
            })?
            .as_str()
            .to_string();

        let host_raw = uri
            .host()
            .ok_or_else(|| ForgeMcpError::InvalidInput(format!("missing host in `{raw}`")))?;
        let connect_host = host_raw
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host_raw);
        if connect_host.is_empty() {
            return Err(ForgeMcpError::InvalidInput(
                "host must not be empty".to_string(),
            ));
        }
        if scheme == "http" && !is_loopback_host(connect_host) {
            return Err(ForgeMcpError::InvalidInput(format!(
                "cleartext `http://` forge origin `{raw}` is only permitted for loopback hosts; use `https://`"
            )));
        }

        let path = uri.path().trim_end_matches('/');
        let base_path = if path.is_empty() || path == "/" {
            String::new()
        } else {
            path.to_string()
        };

        Ok(Self {
            raw: trimmed.to_string(),
            origin_base: format!("{scheme}://{authority}"),
            base_path,
        })
    }

    pub(crate) fn resolve_path(&self, endpoint_path: &str) -> String {
        let ep = if endpoint_path.is_empty() {
            "/".to_string()
        } else if endpoint_path.starts_with('/') {
            endpoint_path.to_string()
        } else {
            format!("/{endpoint_path}")
        };

        if self.base_path.is_empty() {
            ep
        } else if self.base_path.ends_with("/api/v4") && ep.starts_with("/api/v4/") {
            format!("{}{}", self.base_path, &ep["/api/v4".len()..])
        } else if ep == "/" {
            self.base_path.clone()
        } else {
            format!("{}{}", self.base_path, ep)
        }
    }

    pub(crate) fn resolve_url(&self, endpoint_path: &str) -> (String, String) {
        let resolved_path = self.resolve_path(endpoint_path);
        let full_url = format!("{}{}", self.origin_base, resolved_path);
        (full_url, resolved_path)
    }
}

pub(crate) fn redact_secrets_in_text(raw: &str, secrets: &[&str]) -> String {
    let mut sanitized = raw.to_string();
    for secret in secrets {
        if !secret.is_empty() {
            sanitized = sanitized.replace(secret, "[REDACTED]");
        }
    }
    sanitized
}

/// Redacts every non-empty secret in `secrets` from a [`ForgeMcpError`], covering both
/// `Display` and `Debug` representations across HTTP, JSON deserialization, I/O, and input errors.
pub fn redact_forge_error(err: ForgeMcpError, secrets: &[&str]) -> ForgeMcpError {
    if secrets.iter().all(|s| s.is_empty()) {
        return err;
    }
    match err {
        ForgeMcpError::Http(msg) => ForgeMcpError::Http(redact_secrets_in_text(&msg, secrets)),
        ForgeMcpError::InvalidInput(msg) => {
            ForgeMcpError::InvalidInput(redact_secrets_in_text(&msg, secrets))
        }
        ForgeMcpError::LockPoisoned(msg) => {
            ForgeMcpError::LockPoisoned(redact_secrets_in_text(&msg, secrets))
        }
        ForgeMcpError::Json(json_err) => {
            let msg = redact_secrets_in_text(&json_err.to_string(), secrets);
            ForgeMcpError::Json(serde::de::Error::custom(msg))
        }
        ForgeMcpError::Io(io_err) => {
            let msg = redact_secrets_in_text(&io_err.to_string(), secrets);
            ForgeMcpError::Io(std::io::Error::new(io_err.kind(), msg))
        }
        other => {
            let shown = format!("{other} {other:?}");
            if secrets.iter().any(|s| !s.is_empty() && shown.contains(s)) {
                ForgeMcpError::Http(redact_secrets_in_text(&other.to_string(), secrets))
            } else {
                other
            }
        }
    }
}

fn is_idempotent_method(method: &Method) -> bool {
    matches!(
        *method,
        Method::GET | Method::HEAD | Method::PUT | Method::DELETE | Method::OPTIONS
    )
}

fn is_retryable_status(status_code: u16) -> bool {
    matches!(status_code, 429 | 502 | 503)
}

fn bounded_retry_backoff(attempt: usize, retry_after_header: Option<&HeaderValue>) -> Duration {
    if let Some(secs) = retry_after_header
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
    {
        return Duration::from_millis((secs.saturating_mul(1_000)).clamp(50, 1_000));
    }
    let shift = attempt.min(4) as u32;
    Duration::from_millis((50_u64 << shift).min(800))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn send_reqwest_bytes(
    client: &reqwest::Client,
    method: Method,
    full_url: &str,
    display_target: &str,
    extra_headers: &[(HeaderName, HeaderValue)],
    json_body: Option<&Bytes>,
    max_retries: usize,
    redact_secrets: &[&str],
) -> Result<Bytes, ForgeMcpError> {
    let safe_target = redact_secrets_in_text(display_target, redact_secrets);
    let _: Uri = full_url.parse().map_err(|e: http::uri::InvalidUri| {
        ForgeMcpError::InvalidInput(redact_secrets_in_text(
            &format!("invalid request URL `{safe_target}`: {e}"),
            redact_secrets,
        ))
    })?;

    let attempts_allowed = if is_idempotent_method(&method) {
        max_retries
    } else {
        0
    };

    for attempt in 0..=attempts_allowed {
        let mut req_builder = client.request(method.clone(), full_url);
        let mut has_content_type = false;
        for (name, val) in extra_headers {
            if name == CONTENT_TYPE {
                has_content_type = true;
            }
            req_builder = req_builder.header(name.clone(), val.clone());
        }
        if let Some(body) = json_body {
            if !has_content_type {
                req_builder =
                    req_builder.header(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            }
            req_builder = req_builder.body(body.clone());
        }

        let mut resp = match req_builder.send().await {
            Ok(r) => r,
            Err(err) => {
                if attempt < attempts_allowed && (err.is_connect() || err.is_timeout()) {
                    tokio::time::sleep(bounded_retry_backoff(attempt, None)).await;
                    continue;
                }
                let sanitized = redact_secrets_in_text(&err.to_string(), redact_secrets);
                return Err(ForgeMcpError::Http(format!(
                    "HTTP request to `{safe_target}` failed: {sanitized}"
                )));
            }
        };

        let status = resp.status();
        if is_retryable_status(status.as_u16()) && attempt < attempts_allowed {
            let delay = bounded_retry_backoff(attempt, resp.headers().get("retry-after"));
            tokio::time::sleep(delay).await;
            continue;
        }

        if let Some(cl) = resp.content_length() {
            if cl > MAX_FORGE_RESPONSE_BYTES as u64 {
                return Err(ForgeMcpError::Http(format!(
                    "HTTP response exceeded {} byte limit",
                    MAX_FORGE_RESPONSE_BYTES
                )));
            }
        }

        let mut buf = BytesMut::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| {
            let sanitized = redact_secrets_in_text(&e.to_string(), redact_secrets);
            ForgeMcpError::Http(format!("failed reading HTTP response body: {sanitized}"))
        })? {
            if buf.len().saturating_add(chunk.len()) > MAX_FORGE_RESPONSE_BYTES {
                return Err(ForgeMcpError::Http(format!(
                    "HTTP response exceeded {} byte limit",
                    MAX_FORGE_RESPONSE_BYTES
                )));
            }
            buf.extend_from_slice(&chunk);
        }

        let collected = buf.freeze();
        if !status.is_success() {
            let body_text = String::from_utf8_lossy(&collected);
            let msg = redact_secrets_in_text(&body_text, redact_secrets);
            return Err(ForgeMcpError::Http(format!(
                "HTTP {} on `{safe_target}`: {msg}",
                status.as_u16()
            )));
        }

        return Ok(collected);
    }

    Err(ForgeMcpError::Http(format!(
        "HTTP request to `{safe_target}` exhausted retry budget"
    )))
}

fn validate_github_repo(repo: &str) -> Result<(&str, &str), ForgeMcpError> {
    let trimmed = repo.trim();
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() != 2 {
        return Err(ForgeMcpError::InvalidInput(format!(
            "GitHub repo `{repo}` must be in `owner/repo` format"
        )));
    }
    for seg in &parts {
        if seg.is_empty()
            || *seg == "."
            || *seg == ".."
            || !seg
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return Err(ForgeMcpError::InvalidInput(format!(
                "invalid GitHub repository segment `{seg}` in `{repo}`"
            )));
        }
    }
    Ok((parts[0], parts[1]))
}

/// Validates and RFC-3986 percent-encodes a GitLab project path (e.g. `acme/payments` -> `acme%2Fpayments`).
pub fn url_encode_gitlab_project(repo: &str) -> Result<String, ForgeMcpError> {
    let trimmed = repo.trim().trim_matches('/');
    let segments: Vec<&str> = trimmed.split('/').collect();
    if segments.len() < 2 {
        return Err(ForgeMcpError::InvalidInput(format!(
            "GitLab project `{repo}` must contain at least `namespace/project`"
        )));
    }
    for seg in &segments {
        if seg.is_empty()
            || *seg == "."
            || *seg == ".."
            || seg.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(ForgeMcpError::InvalidInput(format!(
                "invalid GitLab project segment `{seg}` in `{repo}`"
            )));
        }
    }

    let mut encoded = String::with_capacity(trimmed.len() + 8);
    for b in trimmed.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(b));
        } else {
            encoded.push('%');
            encoded.push_str(&format!("{b:02X}"));
        }
    }
    Ok(encoded)
}

fn validate_commit_sha_segment(sha: &str) -> Result<&str, ForgeMcpError> {
    let trimmed = sha.trim();
    if trimmed.is_empty()
        || trimmed.contains("..")
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(ForgeMcpError::InvalidInput(format!(
            "invalid commit SHA `{sha}`"
        )));
    }
    Ok(trimmed)
}

/// Builds a GitLab REST v4 commit status payload (`POST /api/v4/projects/:id/statuses/:sha`).
pub fn build_gitlab_commit_status_payload(
    input: &ProofBundleInput,
    decision: &GateDecision,
    rendered_body: &str,
) -> Value {
    let state = match decision.action {
        GateAction::ShadowReportOnly | GateAction::AutoMergeAllowed => "success",
        GateAction::BlockedFailedChecks | GateAction::BlockedSelfApproval => "failed",
        GateAction::AwaitHumanApproval | GateAction::ProposeOnly => {
            if decision.checks_passed {
                "success"
            } else {
                "failed"
            }
        }
    };

    let risk = match decision.computed_risk {
        RiskLevel::Low => "low",
        RiskLevel::Medium => "medium",
        RiskLevel::High => "high",
        RiskLevel::Critical => "critical",
    };

    let description = match decision.action {
        GateAction::ShadowReportOnly => {
            format!("SHADOW: calibration proof recorded (risk: {risk})")
        }
        GateAction::AutoMergeAllowed => {
            format!("PASS: all proof checks passed — auto-merge allowed (risk: {risk})")
        }
        GateAction::AwaitHumanApproval => {
            if decision.checks_passed {
                format!("AWAITING HUMAN APPROVAL: proof passed (risk: {risk})")
            } else {
                format!("BLOCKED: proof checks failed (risk: {risk})")
            }
        }
        GateAction::ProposeOnly => {
            if decision.checks_passed {
                format!("PASS (propose-only): proof checks passed (risk: {risk})")
            } else {
                format!("BLOCKED (propose-only): proof checks failed (risk: {risk})")
            }
        }
        GateAction::BlockedFailedChecks => {
            format!("BLOCKED: proof checks failed (risk: {risk})")
        }
        GateAction::BlockedSelfApproval => {
            format!("BLOCKED: distinct human approver required (risk: {risk})")
        }
    };

    let _ = rendered_body;
    json!({
        "sha": input.candidate_commit,
        "state": state,
        "name": "makefast/proof",
        "context": "makefast/proof",
        "description": description,
    })
}

/// GitHub's page size when a list request names none.
pub const GITHUB_DEFAULT_PAGE_SIZE: usize = 30;

/// GitLab's default page size when a list request names none.
pub const GITLAB_DEFAULT_PAGE_SIZE: usize = 20;

/// Most comment pages read when looking for a marked comment (3,000 comments).
pub const MAX_GITHUB_COMMENT_PAGES: usize = 100;

/// A pull request as read from GitHub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestInfo {
    pub number: u64,
    pub title: String,
    /// `open` or `closed`.
    pub state: String,
    pub head_sha: String,
    pub head_ref: String,
    pub base_ref: String,
    pub html_url: String,
}

#[derive(Debug, Deserialize)]
struct RawPullRequest {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    html_url: String,
    head: RawBranchRef,
    base: RawBranchRef,
}

#[derive(Debug, Deserialize)]
struct RawBranchRef {
    #[serde(rename = "ref")]
    name: String,
    #[serde(default)]
    sha: String,
}

#[derive(Debug, Deserialize)]
struct RawCommentAuthor {
    #[serde(default)]
    login: Option<String>,
    #[serde(default)]
    username: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawCommentItem {
    id: u64,
    #[serde(default)]
    body: String,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    user: Option<RawCommentAuthor>,
    #[serde(default)]
    author: Option<RawCommentAuthor>,
}

impl RawCommentItem {
    fn author_login(&self) -> Option<String> {
        self.user
            .as_ref()
            .and_then(|u| u.login.as_deref().or(u.username.as_deref()))
            .or_else(|| {
                self.author
                    .as_ref()
                    .and_then(|a| a.username.as_deref().or(a.login.as_deref()))
            })
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }
}

// ---------------------------------------------------------------------------
// 1. Live GitHub REST v3 Adapter (`GitHubRestAdapter`)
// ---------------------------------------------------------------------------

/// Live HTTPS/TLS 1.3 (`rustls`) GitHub REST v3 client implementing single-comment PR proof upserts,
/// Check-Run publishing, Pull Request creation, and policy-gated squash merges.
#[derive(Clone)]
pub struct GitHubRestAdapter {
    origin: ParsedHttpOrigin,
    token: String,
    token_expires_at: Option<DateTime<Utc>>,
    expected_bot_login: Option<String>,
    user_agent: String,
    client: reqwest::Client,
    root_cert_pem: Option<Vec<u8>>,
    connect_timeout: Duration,
    request_timeout: Duration,
    max_retries: usize,
}

impl std::fmt::Debug for GitHubRestAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubRestAdapter")
            .field("api_base_url", &self.origin.raw)
            .field("user_agent", &self.user_agent)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

impl GitHubRestAdapter {
    /// Creates a new [`GitHubRestAdapter`] targeting `api_base_url` (e.g. `https://api.github.com`
    /// or `http://127.0.0.1:<port>`).
    pub fn new(
        api_base_url: impl Into<String>,
        token: impl Into<String>,
        user_agent: impl Into<String>,
    ) -> Result<Self, ForgeMcpError> {
        let origin = ParsedHttpOrigin::parse(&api_base_url.into())?;
        let tok = token.into().trim().to_string();
        if tok.is_empty() || tok.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) {
            return Err(ForgeMcpError::InvalidInput(
                "GitHub token must be non-empty and free of control characters".to_string(),
            ));
        }
        let ua_raw = user_agent.into();
        let ua_trimmed = ua_raw.trim();
        let ua = if ua_trimmed.is_empty() {
            "makefast/1.0".to_string()
        } else {
            if ua_trimmed.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) {
                return Err(ForgeMcpError::InvalidInput(
                    "GitHub user_agent must not contain control characters".to_string(),
                ));
            }
            ua_trimmed.to_string()
        };

        let client = build_forge_http_client_with_timeouts(
            None,
            DEFAULT_CONNECT_TIMEOUT,
            DEFAULT_REQUEST_TIMEOUT,
        )?;

        Ok(Self {
            origin,
            token: tok,
            token_expires_at: None,
            expected_bot_login: None,
            user_agent: ua,
            client,
            root_cert_pem: None,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_retries: DEFAULT_IDEMPOTENT_MAX_RETRIES,
        })
    }

    /// Restricts marked-comment updates to comments authored by `login` (case-insensitive).
    pub fn with_expected_bot_login(mut self, login: impl Into<String>) -> Self {
        let trimmed = login.into().trim().to_string();
        if !trimmed.is_empty() {
            self.expected_bot_login = Some(trimmed);
        }
        self
    }

    /// Sets an explicit UTC expiration timestamp for the adapter's bearer token.
    pub fn with_token_expires_at(mut self, expires_at: DateTime<Utc>) -> Self {
        self.token_expires_at = Some(expires_at);
        self
    }

    /// Returns the tracked installation token expiration timestamp, if known.
    pub fn token_expires_at(&self) -> Option<DateTime<Utc>> {
        self.token_expires_at
    }

    /// Returns `true` if a tracked installation token has expired at the current UTC time.
    pub fn is_token_expired(&self) -> bool {
        self.token_expires_at.is_some_and(|exp| Utc::now() >= exp)
    }

    /// Configures a custom PEM-encoded root CA certificate for self-hosted GitHub Enterprise
    /// Server or TLS 1.3 integration testing.
    pub fn with_root_certificate_pem(mut self, cert_pem: &[u8]) -> Result<Self, ForgeMcpError> {
        self.client = build_forge_http_client_with_timeouts(
            Some(cert_pem),
            self.connect_timeout,
            self.request_timeout,
        )?;
        self.root_cert_pem = Some(cert_pem.to_vec());
        Ok(self)
    }

    /// Configures connect and overall request timeouts.
    pub fn with_timeouts(
        mut self,
        connect_timeout: Duration,
        request_timeout: Duration,
    ) -> Result<Self, ForgeMcpError> {
        self.connect_timeout = connect_timeout;
        self.request_timeout = request_timeout;
        self.client = build_forge_http_client_with_timeouts(
            self.root_cert_pem.as_deref(),
            connect_timeout,
            request_timeout,
        )?;
        Ok(self)
    }

    /// Configures the maximum retry count for idempotent (`GET`/`PUT`/`DELETE`) requests
    /// on transient `429`/`502`/`503` responses.
    pub fn with_max_retries(mut self, max_retries: usize) -> Self {
        self.max_retries = max_retries;
        self
    }

    /// Configured GitHub API base URL.
    pub fn api_base_url(&self) -> &str {
        &self.origin.raw
    }

    fn request_headers(&self) -> Result<Vec<(HeaderName, HeaderValue)>, ForgeMcpError> {
        let mut auth = HeaderValue::from_str(&format!("Bearer {}", self.token)).map_err(|_| {
            ForgeMcpError::InvalidInput("invalid GitHub token header value".to_string())
        })?;
        auth.set_sensitive(true);

        let ua = HeaderValue::from_str(&self.user_agent).map_err(|e| {
            ForgeMcpError::InvalidInput(format!("invalid GitHub User-Agent header: {e}"))
        })?;

        Ok(vec![
            (AUTHORIZATION, auth),
            (USER_AGENT, ua),
            (
                ACCEPT,
                HeaderValue::from_static("application/vnd.github+json"),
            ),
            (
                HeaderName::from_static("x-github-api-version"),
                HeaderValue::from_static("2022-11-28"),
            ),
        ])
    }

    fn redact_err(&self, err: ForgeMcpError) -> ForgeMcpError {
        redact_forge_error(err, &[self.token.as_str()])
    }

    async fn call_json(
        &self,
        method: Method,
        endpoint_path: &str,
        payload: Option<&Value>,
    ) -> Result<Value, ForgeMcpError> {
        self.call_json_with_retries(method, endpoint_path, payload, self.max_retries)
            .await
    }

    async fn call_json_no_retry(
        &self,
        method: Method,
        endpoint_path: &str,
        payload: Option<&Value>,
    ) -> Result<Value, ForgeMcpError> {
        self.call_json_with_retries(method, endpoint_path, payload, 0)
            .await
    }

    async fn call_json_with_retries(
        &self,
        method: Method,
        endpoint_path: &str,
        payload: Option<&Value>,
        max_retries: usize,
    ) -> Result<Value, ForgeMcpError> {
        if self.is_token_expired() {
            return Err(ForgeMcpError::Http(
                "GitHub installation access token has expired; refresh token before calling API"
                    .to_string(),
            ));
        }
        let headers = self.request_headers().map_err(|e| self.redact_err(e))?;
        let (full_url, resolved_path) = self.origin.resolve_url(endpoint_path);
        let body_bytes = match payload {
            Some(v) => Some(Bytes::from(
                serde_json::to_vec(v).map_err(|e| self.redact_err(ForgeMcpError::Json(e)))?,
            )),
            None => None,
        };
        let secrets = [self.token.as_str()];
        let resp = send_reqwest_bytes(
            &self.client,
            method,
            &full_url,
            &resolved_path,
            &headers,
            body_bytes.as_ref(),
            max_retries,
            &secrets,
        )
        .await
        .map_err(|e| self.redact_err(e))?;

        if resp.is_empty() {
            Ok(Value::Null)
        } else {
            serde_json::from_slice(&resp).map_err(|e| self.redact_err(ForgeMcpError::Json(e)))
        }
    }

    /// Reads a pull request (`GET /repos/{owner}/{repo}/pulls/{number}`).
    pub async fn get_pull_request(
        &self,
        repo: &str,
        pr_number: u64,
    ) -> Result<PullRequestInfo, ForgeMcpError> {
        let res: Result<PullRequestInfo, ForgeMcpError> = async {
            let (owner, name) = validate_github_repo(repo)?;
            let path = format!("/repos/{owner}/{name}/pulls/{pr_number}");
            let resp = self.call_json(Method::GET, &path, None).await?;
            let raw: RawPullRequest = serde_json::from_value(resp).map_err(|e| {
                ForgeMcpError::Http(format!("unexpected GitHub pull request response: {e}"))
            })?;
            Ok(PullRequestInfo {
                number: raw.number,
                title: raw.title,
                state: raw.state,
                head_sha: raw.head.sha,
                head_ref: raw.head.name,
                base_ref: raw.base.name,
                html_url: raw.html_url,
            })
        }
        .await;
        res.map_err(|e| self.redact_err(e))
    }

    /// Lists the comments on an issue or pull request. Pages are requested until one comes
    /// back shorter than GitHub's default page size, up to [`MAX_GITHUB_COMMENT_PAGES`].
    /// When `stop_at_marker` is set, listing stops after the first page holding a comment
    /// that starts with it.
    async fn list_issue_comments(
        &self,
        owner: &str,
        name: &str,
        number: u64,
        stop_at_marker: Option<&str>,
    ) -> Result<Vec<RawCommentItem>, ForgeMcpError> {
        let res: Result<Vec<RawCommentItem>, ForgeMcpError> = async {
            let list_path = format!("/repos/{owner}/{name}/issues/{number}/comments");
            let mut all = Vec::new();
            for page in 1..=MAX_GITHUB_COMMENT_PAGES {
                let path = if page == 1 {
                    list_path.clone()
                } else {
                    format!("{list_path}?page={page}")
                };
                let items: Vec<RawCommentItem> =
                    serde_json::from_value(self.call_json(Method::GET, &path, None).await?)?;
                let full_page = items.len() >= GITHUB_DEFAULT_PAGE_SIZE;
                let expected_author = self.expected_bot_login.as_deref();
                let has_marker = stop_at_marker.is_some_and(|marker| {
                    items.iter().any(|c| {
                        c.body.trim_start().starts_with(marker)
                            && expected_author.is_none_or(|exp| {
                                c.author_login()
                                    .is_some_and(|a| a.eq_ignore_ascii_case(exp))
                            })
                    })
                });
                all.extend(items);
                if !full_page || has_marker {
                    break;
                }
            }
            Ok(all)
        }
        .await;
        res.map_err(|e| self.redact_err(e))
    }

    /// Creates or updates the one comment on a pull request that starts with `marker`, so a
    /// re-run posts no duplicate. `marker` must be a single-line HTML comment (`<!-- ... -->`);
    /// it is put at the start of `body` when `body` does not already start with it.
    pub async fn upsert_marked_comment(
        &self,
        repo: &str,
        pr_number: u64,
        marker: &str,
        body: &str,
    ) -> Result<CommentUpsertOutcome, ForgeMcpError> {
        let res: Result<CommentUpsertOutcome, ForgeMcpError> = async {
            let (owner, name) = validate_github_repo(repo)?;
            if !(marker.starts_with("<!--") && marker.ends_with("-->")) || marker.contains('\n') {
                return Err(ForgeMcpError::InvalidInput(
                    "comment marker must be a single-line HTML comment".to_string(),
                ));
            }
            let body = if body.trim_start().starts_with(marker) {
                body.to_string()
            } else {
                format!("{marker}\n{body}")
            };

            let existing: Vec<(u64, Option<String>, String)> = self
                .list_issue_comments(owner, name, pr_number, Some(marker))
                .await?
                .into_iter()
                .map(|c| {
                    let author = c.author_login();
                    (c.id, author, c.body)
                })
                .collect();

            match plan_marked_comment_upsert_for_author(
                &existing,
                marker,
                self.expected_bot_login.as_deref(),
                &body,
            ) {
                CommentUpsertPlan::Create { body } => {
                    let list_path = format!("/repos/{owner}/{name}/issues/{pr_number}/comments");
                    let create_val = self
                        .call_json(Method::POST, &list_path, Some(&json!({ "body": body })))
                        .await?;
                    let created_item: RawCommentItem = serde_json::from_value(create_val)?;
                    Ok(CommentUpsertOutcome {
                        comment_id: created_item.id,
                        created: true,
                        html_url: created_item.html_url,
                    })
                }
                CommentUpsertPlan::Update { comment_id, body } => {
                    let patch_path = format!("/repos/{owner}/{name}/issues/comments/{comment_id}");
                    let patch_val = self
                        .call_json(Method::PATCH, &patch_path, Some(&json!({ "body": body })))
                        .await?;
                    let updated_id = patch_val
                        .get("id")
                        .and_then(Value::as_u64)
                        .unwrap_or(comment_id);
                    let html_url = patch_val
                        .get("html_url")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    Ok(CommentUpsertOutcome {
                        comment_id: updated_id,
                        created: false,
                        html_url,
                    })
                }
            }
        }
        .await;
        res.map_err(|e| self.redact_err(e))
    }

    /// Creates or updates the single proof comment ([`PROOF_COMMENT_MARKER`]).
    pub async fn upsert_pr_proof_comment(
        &self,
        repo: &str,
        pr_number: u64,
        rendered_body: &str,
    ) -> Result<CommentUpsertOutcome, ForgeMcpError> {
        self.upsert_marked_comment(repo, pr_number, PROOF_COMMENT_MARKER, rendered_body)
            .await
            .map_err(|e| self.redact_err(e))
    }

    /// Publishes a GitHub Check-Run (`POST /repos/{owner}/{repo}/check-runs`) and returns its `id`.
    pub async fn publish_check_run(
        &self,
        repo: &str,
        input: &ProofBundleInput,
        decision: &GateDecision,
        rendered_body: &str,
    ) -> Result<u64, ForgeMcpError> {
        let res: Result<u64, ForgeMcpError> = async {
            let (owner, name) = validate_github_repo(repo)?;
            let payload = build_check_run_payload(input, decision, rendered_body);
            let path = format!("/repos/{owner}/{name}/check-runs");
            let resp = self.call_json(Method::POST, &path, Some(&payload)).await?;
            resp.get("id").and_then(Value::as_u64).ok_or_else(|| {
                ForgeMcpError::Http("GitHub check-runs response missing numeric `id`".to_string())
            })
        }
        .await;
        res.map_err(|e| self.redact_err(e))
    }

    /// Opens a GitHub Pull Request (`POST /repos/{owner}/{repo}/pulls`).
    pub async fn open_pull_request(
        &self,
        repo: &str,
        head_branch: &str,
        base_branch: &str,
        title: &str,
        body: &str,
    ) -> Result<OpenedPullRequest, ForgeMcpError> {
        let res: Result<OpenedPullRequest, ForgeMcpError> = async {
            let (owner, name) = validate_github_repo(repo)?;
            let path = format!("/repos/{owner}/{name}/pulls");
            let payload = json!({
                "title": title,
                "head": head_branch,
                "base": base_branch,
                "body": body,
            });
            let resp = self.call_json(Method::POST, &path, Some(&payload)).await?;
            let number = resp.get("number").and_then(Value::as_u64).ok_or_else(|| {
                ForgeMcpError::Http("GitHub pulls response missing numeric `number`".to_string())
            })?;
            let url = resp
                .get("html_url")
                .or_else(|| resp.get("url"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let head_sha = resp
                .pointer("/head/sha")
                .and_then(Value::as_str)
                .map(str::to_owned);

            Ok(OpenedPullRequest {
                number,
                url,
                head_sha,
            })
        }
        .await;
        res.map_err(|e| self.redact_err(e))
    }

    /// Squash-merges `pr_number` (`PUT /repos/{owner}/{repo}/pulls/{pr}/merge`) if and only if
    /// `decision.action == GateAction::AutoMergeAllowed`.
    pub async fn merge_pull_request_if_allowed(
        &self,
        repo: &str,
        pr_number: u64,
        commit_title: &str,
        decision: &GateDecision,
    ) -> Result<bool, ForgeMcpError> {
        let res: Result<bool, ForgeMcpError> = async {
            let (owner, name) = validate_github_repo(repo)?;
            if decision.action != GateAction::AutoMergeAllowed {
                return Ok(false);
            }

            let path = format!("/repos/{owner}/{name}/pulls/{pr_number}/merge");
            let payload = json!({
                "commit_title": commit_title,
                "merge_method": "squash",
            });
            let resp = self
                .call_json_no_retry(Method::PUT, &path, Some(&payload))
                .await?;
            let merged = resp.get("merged").and_then(Value::as_bool).unwrap_or(false);
            Ok(merged)
        }
        .await;
        res.map_err(|e| self.redact_err(e))
    }
}

impl ForgeAdapter for GitHubRestAdapter {
    fn forge_kind(&self) -> ForgeKind {
        ForgeKind::GitHub
    }

    fn upsert_pr_proof_comment<'a>(
        &'a self,
        repo: &'a str,
        pr_number: u64,
        rendered_body: &'a str,
    ) -> ForgeBoxFuture<'a, Result<CommentUpsertOutcome, ForgeMcpError>> {
        Box::pin(Self::upsert_pr_proof_comment(
            self,
            repo,
            pr_number,
            rendered_body,
        ))
    }

    fn publish_check_run<'a>(
        &'a self,
        repo: &'a str,
        input: &'a ProofBundleInput,
        decision: &'a GateDecision,
        rendered_body: &'a str,
    ) -> ForgeBoxFuture<'a, Result<u64, ForgeMcpError>> {
        Box::pin(Self::publish_check_run(
            self,
            repo,
            input,
            decision,
            rendered_body,
        ))
    }

    fn open_pull_request<'a>(
        &'a self,
        repo: &'a str,
        head_branch: &'a str,
        base_branch: &'a str,
        title: &'a str,
        body: &'a str,
    ) -> ForgeBoxFuture<'a, Result<OpenedPullRequest, ForgeMcpError>> {
        Box::pin(Self::open_pull_request(
            self,
            repo,
            head_branch,
            base_branch,
            title,
            body,
        ))
    }

    fn merge_pull_request_if_allowed<'a>(
        &'a self,
        repo: &'a str,
        pr_number: u64,
        commit_title: &'a str,
        decision: &'a GateDecision,
    ) -> ForgeBoxFuture<'a, Result<bool, ForgeMcpError>> {
        Box::pin(Self::merge_pull_request_if_allowed(
            self,
            repo,
            pr_number,
            commit_title,
            decision,
        ))
    }
}

// ---------------------------------------------------------------------------
// 2. GitHub App RS256 JWT & Installation Token Exchange (`GitHubAppCredentials`)
// ---------------------------------------------------------------------------

fn parse_rsa_private_key_pem(pem_str: &str) -> Result<RsaPrivateKey, ForgeMcpError> {
    let trimmed = pem_str.trim();
    if trimmed.is_empty() {
        return Err(ForgeMcpError::InvalidInput(
            "GitHub App RSA private_key_pem must not be empty".to_string(),
        ));
    }
    if trimmed.contains("BEGIN RSA PRIVATE KEY") {
        RsaPrivateKey::from_pkcs1_pem(trimmed).map_err(|_| {
            ForgeMcpError::InvalidInput("invalid RSA PKCS#1 private key PEM".to_string())
        })
    } else if trimmed.contains("BEGIN PRIVATE KEY") {
        RsaPrivateKey::from_pkcs8_pem(trimmed).map_err(|_| {
            ForgeMcpError::InvalidInput("invalid RSA PKCS#8 private key PEM".to_string())
        })
    } else {
        RsaPrivateKey::from_pkcs8_pem(trimmed)
            .or_else(|_| RsaPrivateKey::from_pkcs1_pem(trimmed))
            .map_err(|_| {
                ForgeMcpError::InvalidInput(
                    "invalid GitHub App RSA private key PEM (expected PKCS#1 or PKCS#8)"
                        .to_string(),
                )
            })
    }
}

/// GitHub App credentials capable of minting short-lived RFC 7515 `RS256` App JWTs
/// and exchanging them over HTTPS for scoped installation access tokens.
#[derive(Clone)]
pub struct GitHubAppCredentials {
    app_id: String,
    private_key: RsaPrivateKey,
    origin: ParsedHttpOrigin,
    user_agent: String,
    client: reqwest::Client,
    root_cert_pem: Option<Vec<u8>>,
    connect_timeout: Duration,
    request_timeout: Duration,
    max_retries: usize,
}

impl std::fmt::Debug for GitHubAppCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubAppCredentials")
            .field("app_id", &self.app_id)
            .field("api_origin", &self.origin.raw)
            .field("user_agent", &self.user_agent)
            .field("private_key_pem", &"[REDACTED]")
            .finish()
    }
}

impl GitHubAppCredentials {
    /// Creates [`GitHubAppCredentials`] from `app_id`, an RSA PKCS#1 or PKCS#8 `private_key_pem`,
    /// and `api_origin` (e.g. `https://api.github.com`).
    pub fn new(
        app_id: impl Into<String>,
        private_key_pem: impl Into<String>,
        api_origin: impl Into<String>,
    ) -> Result<Self, ForgeMcpError> {
        let app_id_clean = app_id.into().trim().to_string();
        if app_id_clean.is_empty()
            || app_id_clean
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(ForgeMcpError::InvalidInput(
                "GitHub App app_id must be non-empty and free of whitespace/control characters"
                    .to_string(),
            ));
        }

        let pem_raw = private_key_pem.into();
        let private_key = parse_rsa_private_key_pem(&pem_raw)?;
        let origin = ParsedHttpOrigin::parse(&api_origin.into())?;
        let client = build_forge_http_client_with_timeouts(
            None,
            DEFAULT_CONNECT_TIMEOUT,
            DEFAULT_REQUEST_TIMEOUT,
        )?;

        Ok(Self {
            app_id: app_id_clean,
            private_key,
            origin,
            user_agent: "makefast/1.0".to_string(),
            client,
            root_cert_pem: None,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_retries: DEFAULT_IDEMPOTENT_MAX_RETRIES,
        })
    }

    /// Configures a custom PEM-encoded root CA certificate for GitHub Enterprise Server
    /// or TLS 1.3 integration tests; also propagated to exchanged [`GitHubRestAdapter`] instances.
    pub fn with_root_certificate_pem(mut self, cert_pem: &[u8]) -> Result<Self, ForgeMcpError> {
        self.client = build_forge_http_client_with_timeouts(
            Some(cert_pem),
            self.connect_timeout,
            self.request_timeout,
        )?;
        self.root_cert_pem = Some(cert_pem.to_vec());
        Ok(self)
    }

    /// Overrides the `User-Agent` header sent during token exchange and inherited by
    /// the resulting [`GitHubRestAdapter`].
    pub fn with_user_agent(mut self, user_agent: impl Into<String>) -> Result<Self, ForgeMcpError> {
        let ua = user_agent.into().trim().to_string();
        if ua.is_empty() || ua.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) {
            return Err(ForgeMcpError::InvalidInput(
                "GitHub App user_agent must be non-empty and free of control characters"
                    .to_string(),
            ));
        }
        self.user_agent = ua;
        Ok(self)
    }

    /// Configured GitHub App identifier (`iss` claim).
    pub fn app_id(&self) -> &str {
        &self.app_id
    }

    /// Configured GitHub API origin.
    pub fn api_origin(&self) -> &str {
        &self.origin.raw
    }

    /// Mints an RFC 7515 `RS256` GitHub App JWT with `iat = now_epoch_secs - 60`,
    /// `exp = now_epoch_secs + 540`, and `iss = app_id`.
    pub fn mint_app_jwt(&self, now_epoch_secs: i64) -> Result<String, ForgeMcpError> {
        let header_bytes = serde_json::to_vec(&json!({
            "alg": "RS256",
            "typ": "JWT",
        }))?;
        let payload_bytes = serde_json::to_vec(&json!({
            "iat": now_epoch_secs.saturating_sub(60),
            "exp": now_epoch_secs.saturating_add(540),
            "iss": self.app_id,
        }))?;

        let header_b64 = URL_SAFE_NO_PAD.encode(&header_bytes);
        let payload_b64 = URL_SAFE_NO_PAD.encode(&payload_bytes);
        let signing_input = format!("{header_b64}.{payload_b64}");

        let signing_key = RsaPkcs1v15SigningKey::<Sha256>::new(self.private_key.clone());
        let sig = signing_key.sign(signing_input.as_bytes());
        let sig_b64 = URL_SAFE_NO_PAD.encode(sig.to_bytes());

        Ok(format!("{signing_input}.{sig_b64}"))
    }

    /// Exchanges a freshly minted `RS256` App JWT at
    /// `POST {api_origin}/app/installations/{installation_id}/access_tokens` and returns an
    /// authenticated [`GitHubRestAdapter`] inheriting TLS root certificates and timeouts.
    pub async fn exchange_installation_token(
        &self,
        installation_id: u64,
    ) -> Result<GitHubRestAdapter, ForgeMcpError> {
        if installation_id == 0 {
            return Err(ForgeMcpError::InvalidInput(
                "GitHub App installation_id must be > 0".to_string(),
            ));
        }

        let app_jwt = self.mint_app_jwt(Utc::now().timestamp())?;
        let mut auth = HeaderValue::from_str(&format!("Bearer {app_jwt}"))
            .map_err(|_| ForgeMcpError::InvalidInput("invalid App JWT header value".to_string()))?;
        auth.set_sensitive(true);

        let ua = HeaderValue::from_str(&self.user_agent).map_err(|e| {
            ForgeMcpError::InvalidInput(format!("invalid GitHub User-Agent header: {e}"))
        })?;

        let headers = vec![
            (AUTHORIZATION, auth),
            (USER_AGENT, ua),
            (
                ACCEPT,
                HeaderValue::from_static("application/vnd.github+json"),
            ),
            (
                HeaderName::from_static("x-github-api-version"),
                HeaderValue::from_static("2022-11-28"),
            ),
        ];

        let endpoint = format!("/app/installations/{installation_id}/access_tokens");
        let (full_url, resolved_path) = self.origin.resolve_url(&endpoint);
        let empty_json = Bytes::from_static(b"{}");
        let secrets = [app_jwt.as_str()];

        let resp_bytes = send_reqwest_bytes(
            &self.client,
            Method::POST,
            &full_url,
            &resolved_path,
            &headers,
            Some(&empty_json),
            0,
            &secrets,
        )
        .await?;

        let parsed: Value = serde_json::from_slice(&resp_bytes)
            .map_err(|e| redact_forge_error(ForgeMcpError::Json(e), &secrets))?;
        let inst_token = parsed
            .get("token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ForgeMcpError::Http(
                    "GitHub installation access_tokens response missing non-empty `token`"
                        .to_string(),
                )
            })?;

        let token_expires_at = parsed
            .get("expires_at")
            .and_then(Value::as_str)
            .and_then(|raw| DateTime::parse_from_rfc3339(raw.trim()).ok())
            .map(|dt| dt.with_timezone(&Utc));

        let mut adapter =
            GitHubRestAdapter::new(self.origin.raw.clone(), inst_token, self.user_agent.clone())
                .map_err(|e| redact_forge_error(e, &[app_jwt.as_str(), inst_token]))?
                .with_max_retries(self.max_retries);
        adapter.token_expires_at = token_expires_at;
        adapter.connect_timeout = self.connect_timeout;
        adapter.request_timeout = self.request_timeout;
        adapter.root_cert_pem = self.root_cert_pem.clone();
        adapter.client = self.client.clone();
        Ok(adapter)
    }
}

// ---------------------------------------------------------------------------
// 3. Live GitLab REST v4 Adapter (`GitLabRestAdapter`)
// ---------------------------------------------------------------------------

/// Live HTTPS/TLS 1.3 (`rustls`) GitLab REST v4 client implementing single-note MR proof upserts,
/// commit status checks, Merge Request creation, and policy-gated squash merges.
#[derive(Clone)]
pub struct GitLabRestAdapter {
    origin: ParsedHttpOrigin,
    token: String,
    expected_bot_login: Option<String>,
    client: reqwest::Client,
    root_cert_pem: Option<Vec<u8>>,
    connect_timeout: Duration,
    request_timeout: Duration,
    max_retries: usize,
}

impl std::fmt::Debug for GitLabRestAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitLabRestAdapter")
            .field("api_base_url", &self.origin.raw)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

impl GitLabRestAdapter {
    /// Creates a new [`GitLabRestAdapter`] targeting `api_base_url` (e.g. `https://gitlab.com`
    /// or `http://127.0.0.1:<port>`).
    pub fn new(
        api_base_url: impl Into<String>,
        token: impl Into<String>,
    ) -> Result<Self, ForgeMcpError> {
        let origin = ParsedHttpOrigin::parse(&api_base_url.into())?;
        let tok = token.into().trim().to_string();
        if tok.is_empty() || tok.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) {
            return Err(ForgeMcpError::InvalidInput(
                "GitLab token must be non-empty and free of control characters".to_string(),
            ));
        }

        let client = build_forge_http_client_with_timeouts(
            None,
            DEFAULT_CONNECT_TIMEOUT,
            DEFAULT_REQUEST_TIMEOUT,
        )?;

        Ok(Self {
            origin,
            token: tok,
            expected_bot_login: None,
            client,
            root_cert_pem: None,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_retries: DEFAULT_IDEMPOTENT_MAX_RETRIES,
        })
    }

    /// Restricts marked-note updates to notes authored by `username` (case-insensitive).
    pub fn with_expected_bot_login(mut self, username: impl Into<String>) -> Self {
        let trimmed = username.into().trim().to_string();
        if !trimmed.is_empty() {
            self.expected_bot_login = Some(trimmed);
        }
        self
    }

    /// Configures a custom PEM-encoded root CA certificate for self-hosted GitLab instances
    /// or TLS 1.3 integration tests.
    pub fn with_root_certificate_pem(mut self, cert_pem: &[u8]) -> Result<Self, ForgeMcpError> {
        self.client = build_forge_http_client_with_timeouts(
            Some(cert_pem),
            self.connect_timeout,
            self.request_timeout,
        )?;
        self.root_cert_pem = Some(cert_pem.to_vec());
        Ok(self)
    }

    /// Configures connect and overall request timeouts.
    pub fn with_timeouts(
        mut self,
        connect_timeout: Duration,
        request_timeout: Duration,
    ) -> Result<Self, ForgeMcpError> {
        self.connect_timeout = connect_timeout;
        self.request_timeout = request_timeout;
        self.client = build_forge_http_client_with_timeouts(
            self.root_cert_pem.as_deref(),
            connect_timeout,
            request_timeout,
        )?;
        Ok(self)
    }

    /// Configures the maximum retry count for idempotent (`GET`/`PUT`/`DELETE`) requests
    /// on transient `429`/`502`/`503` responses.
    pub fn with_max_retries(mut self, max_retries: usize) -> Self {
        self.max_retries = max_retries;
        self
    }

    /// Configured GitLab API base URL.
    pub fn api_base_url(&self) -> &str {
        &self.origin.raw
    }

    fn redact_err(&self, err: ForgeMcpError) -> ForgeMcpError {
        redact_forge_error(err, &[self.token.as_str()])
    }

    fn request_headers(&self) -> Result<Vec<(HeaderName, HeaderValue)>, ForgeMcpError> {
        let mut priv_tok = HeaderValue::from_str(&self.token).map_err(|_| {
            ForgeMcpError::InvalidInput("invalid GitLab token header value".to_string())
        })?;
        priv_tok.set_sensitive(true);

        let mut bearer =
            HeaderValue::from_str(&format!("Bearer {}", self.token)).map_err(|_| {
                ForgeMcpError::InvalidInput("invalid GitLab Bearer header value".to_string())
            })?;
        bearer.set_sensitive(true);

        Ok(vec![
            (HeaderName::from_static("private-token"), priv_tok),
            (AUTHORIZATION, bearer),
            (ACCEPT, HeaderValue::from_static("application/json")),
            (USER_AGENT, HeaderValue::from_static("makefast/1.0")),
        ])
    }

    async fn call_json(
        &self,
        method: Method,
        endpoint_path: &str,
        payload: Option<&Value>,
    ) -> Result<Value, ForgeMcpError> {
        self.call_json_with_retries(method, endpoint_path, payload, self.max_retries)
            .await
    }

    async fn call_json_no_retry(
        &self,
        method: Method,
        endpoint_path: &str,
        payload: Option<&Value>,
    ) -> Result<Value, ForgeMcpError> {
        self.call_json_with_retries(method, endpoint_path, payload, 0)
            .await
    }

    async fn call_json_with_retries(
        &self,
        method: Method,
        endpoint_path: &str,
        payload: Option<&Value>,
        max_retries: usize,
    ) -> Result<Value, ForgeMcpError> {
        let headers = self.request_headers().map_err(|e| self.redact_err(e))?;
        let (full_url, resolved_path) = self.origin.resolve_url(endpoint_path);
        let body_bytes = match payload {
            Some(v) => Some(Bytes::from(
                serde_json::to_vec(v).map_err(|e| self.redact_err(ForgeMcpError::Json(e)))?,
            )),
            None => None,
        };
        let secrets = [self.token.as_str()];
        let resp = send_reqwest_bytes(
            &self.client,
            method,
            &full_url,
            &resolved_path,
            &headers,
            body_bytes.as_ref(),
            max_retries,
            &secrets,
        )
        .await
        .map_err(|e| self.redact_err(e))?;

        if resp.is_empty() {
            Ok(Value::Null)
        } else {
            serde_json::from_slice(&resp).map_err(|e| self.redact_err(ForgeMcpError::Json(e)))
        }
    }

    async fn list_mr_notes(
        &self,
        encoded_project: &str,
        pr_number: u64,
        stop_at_marker: Option<&str>,
    ) -> Result<Vec<RawCommentItem>, ForgeMcpError> {
        let notes_path =
            format!("/api/v4/projects/{encoded_project}/merge_requests/{pr_number}/notes");
        let mut all = Vec::new();
        let expected_author = self.expected_bot_login.as_deref();
        for page in 1..=MAX_GITHUB_COMMENT_PAGES {
            let path = if page == 1 {
                notes_path.clone()
            } else {
                format!("{notes_path}?page={page}")
            };
            let list_val = self.call_json(Method::GET, &path, None).await?;
            let items: Vec<RawCommentItem> = serde_json::from_value(list_val)?;
            let full_page = items.len() >= GITLAB_DEFAULT_PAGE_SIZE;
            let has_marker = stop_at_marker.is_some_and(|marker| {
                items.iter().any(|c| {
                    c.body.trim_start().starts_with(marker)
                        && expected_author.is_none_or(|exp| {
                            c.author_login()
                                .is_some_and(|a| a.eq_ignore_ascii_case(exp))
                        })
                })
            });
            all.extend(items);
            if !full_page || has_marker {
                break;
            }
        }
        Ok(all)
    }

    /// Lists MR notes (`GET /api/v4/projects/{id}/merge_requests/{iid}/notes`) across pages and either
    /// creates (`POST`) or updates (`PUT .../notes/{note_id}`) the single Makefast proof note.
    pub async fn upsert_pr_proof_comment(
        &self,
        repo: &str,
        pr_number: u64,
        rendered_body: &str,
    ) -> Result<CommentUpsertOutcome, ForgeMcpError> {
        let res: Result<CommentUpsertOutcome, ForgeMcpError> = async {
            let encoded_project = url_encode_gitlab_project(repo)?;
            let body = if rendered_body.trim_start().starts_with(PROOF_COMMENT_MARKER) {
                rendered_body.to_string()
            } else {
                format!("{PROOF_COMMENT_MARKER}\n{rendered_body}")
            };
            let notes_path =
                format!("/api/v4/projects/{encoded_project}/merge_requests/{pr_number}/notes");
            let raw_notes = self
                .list_mr_notes(&encoded_project, pr_number, Some(PROOF_COMMENT_MARKER))
                .await?;

            let existing: Vec<(u64, Option<String>, String)> = raw_notes
                .into_iter()
                .map(|n| {
                    let author = n.author_login();
                    (n.id, author, n.body)
                })
                .collect();

            match plan_marked_comment_upsert_for_author(
                &existing,
                PROOF_COMMENT_MARKER,
                self.expected_bot_login.as_deref(),
                &body,
            ) {
                CommentUpsertPlan::Create { body } => {
                    let create_val = self
                        .call_json(Method::POST, &notes_path, Some(&json!({ "body": body })))
                        .await?;
                    let created_note: RawCommentItem = serde_json::from_value(create_val)?;
                    Ok(CommentUpsertOutcome {
                        comment_id: created_note.id,
                        created: true,
                        html_url: created_note.html_url,
                    })
                }
                CommentUpsertPlan::Update { comment_id, body } => {
                    let put_path = format!(
                        "/api/v4/projects/{encoded_project}/merge_requests/{pr_number}/notes/{comment_id}"
                    );
                    let put_val = self
                        .call_json(Method::PUT, &put_path, Some(&json!({ "body": body })))
                        .await?;
                    let updated_id = put_val
                        .get("id")
                        .and_then(Value::as_u64)
                        .unwrap_or(comment_id);
                    let html_url = put_val
                        .get("web_url")
                        .or_else(|| put_val.get("html_url"))
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    Ok(CommentUpsertOutcome {
                        comment_id: updated_id,
                        created: false,
                        html_url,
                    })
                }
            }
        }
        .await;
        res.map_err(|e| self.redact_err(e))
    }

    /// Publishes a GitLab commit status (`POST /api/v4/projects/{id}/statuses/{sha}`).
    pub async fn publish_check_run(
        &self,
        repo: &str,
        input: &ProofBundleInput,
        decision: &GateDecision,
        rendered_body: &str,
    ) -> Result<u64, ForgeMcpError> {
        let res: Result<u64, ForgeMcpError> = async {
            let encoded_project = url_encode_gitlab_project(repo)?;
            let sha = validate_commit_sha_segment(&input.candidate_commit)?;
            let payload = build_gitlab_commit_status_payload(input, decision, rendered_body);
            let path = format!("/api/v4/projects/{encoded_project}/statuses/{sha}");
            let resp = self.call_json(Method::POST, &path, Some(&payload)).await?;
            resp.get("id").and_then(Value::as_u64).ok_or_else(|| {
                ForgeMcpError::Http(
                    "GitLab commit status response missing numeric `id`".to_string(),
                )
            })
        }
        .await;
        res.map_err(|e| self.redact_err(e))
    }

    /// Opens a GitLab Merge Request (`POST /api/v4/projects/{id}/merge_requests`).
    pub async fn open_pull_request(
        &self,
        repo: &str,
        head_branch: &str,
        base_branch: &str,
        title: &str,
        body: &str,
    ) -> Result<OpenedPullRequest, ForgeMcpError> {
        let res: Result<OpenedPullRequest, ForgeMcpError> = async {
            let encoded_project = url_encode_gitlab_project(repo)?;
            let path = format!("/api/v4/projects/{encoded_project}/merge_requests");
            let payload = json!({
                "source_branch": head_branch,
                "target_branch": base_branch,
                "title": title,
                "description": body,
            });
            let resp = self.call_json(Method::POST, &path, Some(&payload)).await?;
            let iid = resp
                .get("iid")
                .or_else(|| resp.get("number"))
                .or_else(|| resp.get("id"))
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    ForgeMcpError::Http(
                        "GitLab merge_requests response missing numeric `iid`".to_string(),
                    )
                })?;
            let url = resp
                .get("web_url")
                .or_else(|| resp.get("url"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let head_sha = resp.get("sha").and_then(Value::as_str).map(str::to_owned);

            Ok(OpenedPullRequest {
                number: iid,
                url,
                head_sha,
            })
        }
        .await;
        res.map_err(|e| self.redact_err(e))
    }

    /// Squash-merges MR `pr_number` (`PUT /api/v4/projects/{id}/merge_requests/{iid}/merge`)
    /// if and only if `decision.action == GateAction::AutoMergeAllowed`.
    pub async fn merge_pull_request_if_allowed(
        &self,
        repo: &str,
        pr_number: u64,
        commit_title: &str,
        decision: &GateDecision,
    ) -> Result<bool, ForgeMcpError> {
        let res: Result<bool, ForgeMcpError> = async {
            let encoded_project = url_encode_gitlab_project(repo)?;
            if decision.action != GateAction::AutoMergeAllowed {
                return Ok(false);
            }

            let path =
                format!("/api/v4/projects/{encoded_project}/merge_requests/{pr_number}/merge");
            let payload = json!({
                "squash": true,
                "squash_commit_message": commit_title,
                "merge_commit_message": commit_title,
            });
            let resp = self
                .call_json_no_retry(Method::PUT, &path, Some(&payload))
                .await?;
            let merged = match resp.get("state").and_then(Value::as_str) {
                Some(st) => st == "merged",
                None => resp.get("merged").and_then(Value::as_bool).unwrap_or(false),
            };
            Ok(merged)
        }
        .await;
        res.map_err(|e| self.redact_err(e))
    }
}

impl ForgeAdapter for GitLabRestAdapter {
    fn forge_kind(&self) -> ForgeKind {
        ForgeKind::GitLab
    }

    fn upsert_pr_proof_comment<'a>(
        &'a self,
        repo: &'a str,
        pr_number: u64,
        rendered_body: &'a str,
    ) -> ForgeBoxFuture<'a, Result<CommentUpsertOutcome, ForgeMcpError>> {
        Box::pin(Self::upsert_pr_proof_comment(
            self,
            repo,
            pr_number,
            rendered_body,
        ))
    }

    fn publish_check_run<'a>(
        &'a self,
        repo: &'a str,
        input: &'a ProofBundleInput,
        decision: &'a GateDecision,
        rendered_body: &'a str,
    ) -> ForgeBoxFuture<'a, Result<u64, ForgeMcpError>> {
        Box::pin(Self::publish_check_run(
            self,
            repo,
            input,
            decision,
            rendered_body,
        ))
    }

    fn open_pull_request<'a>(
        &'a self,
        repo: &'a str,
        head_branch: &'a str,
        base_branch: &'a str,
        title: &'a str,
        body: &'a str,
    ) -> ForgeBoxFuture<'a, Result<OpenedPullRequest, ForgeMcpError>> {
        Box::pin(Self::open_pull_request(
            self,
            repo,
            head_branch,
            base_branch,
            title,
            body,
        ))
    }

    fn merge_pull_request_if_allowed<'a>(
        &'a self,
        repo: &'a str,
        pr_number: u64,
        commit_title: &'a str,
        decision: &'a GateDecision,
    ) -> ForgeBoxFuture<'a, Result<bool, ForgeMcpError>> {
        Box::pin(Self::merge_pull_request_if_allowed(
            self,
            repo,
            pr_number,
            commit_title,
            decision,
        ))
    }
}
