//! Live Forge REST Adapter interface and HTTP/1.1 clients for GitHub REST v3
//! and GitLab REST v4 (`product-plan.md §2, §3.4, §7 Slice 1 & 6`).

use std::future::Future;
use std::pin::Pin;

use bytes::Bytes;
use http::header::{
    HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONNECTION, CONTENT_TYPE, HOST, USER_AGENT,
};
use http::{Method, Request, Uri};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper_util::rt::TokioIo;
use mf_protocol::{GateAction, GateDecision, ProofBundleInput, RiskLevel};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::net::TcpStream;

use crate::error::ForgeMcpError;
use crate::github::{build_check_run_payload, plan_pr_comment_upsert, CommentUpsertPlan};

/// Maximum HTTP response payload read from upstream forge or webhook endpoints (16 MiB).
pub const MAX_FORGE_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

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

#[derive(Debug, Clone)]
pub(crate) struct ParsedHttpOrigin {
    pub(crate) raw: String,
    pub(crate) connect_host: String,
    pub(crate) port: u16,
    pub(crate) authority: String,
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

        let normalized = if trimmed.contains("://") {
            trimmed.to_string()
        } else {
            format!("http://{trimmed}")
        };

        let uri: Uri = normalized.parse().map_err(|e: http::uri::InvalidUri| {
            ForgeMcpError::InvalidInput(format!("invalid HTTP origin `{raw}`: {e}"))
        })?;

        match uri.scheme_str() {
            Some("http") | None => {}
            Some(other) => {
                return Err(ForgeMcpError::InvalidInput(format!(
                    "unsupported URI scheme `{other}` in `{raw}` (expected `http`)"
                )));
            }
        }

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
            .unwrap_or(host_raw)
            .to_string();
        if connect_host.is_empty() {
            return Err(ForgeMcpError::InvalidInput(
                "host must not be empty".to_string(),
            ));
        }

        let port = uri.port_u16().unwrap_or(80);
        let path = uri.path().trim_end_matches('/');
        let base_path = if path.is_empty() || path == "/" {
            String::new()
        } else {
            path.to_string()
        };

        Ok(Self {
            raw: trimmed.to_string(),
            connect_host,
            port,
            authority,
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
}

pub(crate) struct HttpTarget<'a> {
    pub(crate) connect_host: &'a str,
    pub(crate) port: u16,
    pub(crate) authority: &'a str,
}

pub(crate) async fn send_http1_request(
    target: HttpTarget<'_>,
    method: Method,
    path_and_query: &str,
    extra_headers: &[(HeaderName, HeaderValue)],
    json_body: Option<Bytes>,
    redact_secret: Option<&str>,
) -> Result<Bytes, ForgeMcpError> {
    let uri: Uri = path_and_query.parse().map_err(|e: http::uri::InvalidUri| {
        ForgeMcpError::InvalidInput(format!("invalid request path `{path_and_query}`: {e}"))
    })?;

    let stream = TcpStream::connect((target.connect_host, target.port))
        .await
        .map_err(|e| {
            ForgeMcpError::Http(format!(
                "connect {}:{} failed: {e}",
                target.connect_host, target.port
            ))
        })?;
    let _ = stream.set_nodelay(true);

    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(|e| ForgeMcpError::Http(format!("HTTP/1.1 handshake failed: {e}")))?;

    tokio::spawn(async move {
        let _ = conn.await;
    });

    let host_val = HeaderValue::from_str(target.authority)
        .map_err(|e| ForgeMcpError::InvalidInput(format!("invalid Host header: {e}")))?;

    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(HOST, host_val)
        .header(CONNECTION, HeaderValue::from_static("close"));

    if let Some(hdrs) = builder.headers_mut() {
        for (name, val) in extra_headers {
            hdrs.insert(name.clone(), val.clone());
        }
        if json_body.is_some() && !hdrs.contains_key(CONTENT_TYPE) {
            hdrs.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        }
    }

    let body_bytes = json_body.unwrap_or_default();
    let req = builder
        .body(Full::new(body_bytes))
        .map_err(|e| ForgeMcpError::Http(format!("HTTP request build failed: {e}")))?;

    let resp = sender
        .send_request(req)
        .await
        .map_err(|e| ForgeMcpError::Http(format!("HTTP send_request failed: {e}")))?;

    let status = resp.status();
    let collected = Limited::new(resp.into_body(), MAX_FORGE_RESPONSE_BYTES)
        .collect()
        .await
        .map_err(|err| {
            if err.downcast_ref::<LengthLimitError>().is_some() {
                ForgeMcpError::Http(format!(
                    "HTTP response exceeded {} byte limit",
                    MAX_FORGE_RESPONSE_BYTES
                ))
            } else {
                ForgeMcpError::Http(format!("failed reading HTTP response body: {err}"))
            }
        })?
        .to_bytes();

    if !status.is_success() {
        let mut msg = String::from_utf8_lossy(&collected).into_owned();
        if let Some(sec) = redact_secret.filter(|s| !s.is_empty()) {
            msg = msg.replace(sec, "[REDACTED]");
        }
        return Err(ForgeMcpError::Http(format!(
            "HTTP {} on `{path_and_query}`: {msg}",
            status.as_u16()
        )));
    }

    Ok(collected)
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

#[derive(Debug, Deserialize)]
struct RawCommentItem {
    id: u64,
    #[serde(default)]
    body: String,
    #[serde(default)]
    html_url: Option<String>,
}

// ---------------------------------------------------------------------------
// 1. Live GitHub REST v3 Adapter (`GitHubRestAdapter`)
// ---------------------------------------------------------------------------

/// Live HTTP/1.1 GitHub REST v3 client implementing single-comment PR proof upserts,
/// Check-Run publishing, Pull Request creation, and policy-gated squash merges.
#[derive(Clone)]
pub struct GitHubRestAdapter {
    origin: ParsedHttpOrigin,
    token: String,
    user_agent: String,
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
    /// Creates a new [`GitHubRestAdapter`] targeting `api_base_url` (e.g. `http://127.0.0.1:<port>`).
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

        Ok(Self {
            origin,
            token: tok,
            user_agent: ua,
        })
    }

    /// Configured GitHub API base URL.
    pub fn api_base_url(&self) -> &str {
        &self.origin.raw
    }

    fn request_headers(&self) -> Result<Vec<(HeaderName, HeaderValue)>, ForgeMcpError> {
        let mut auth = HeaderValue::from_str(&format!("Bearer {}", self.token))
            .map_err(|e| ForgeMcpError::InvalidInput(format!("invalid GitHub token header: {e}")))?;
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

    async fn call_json(
        &self,
        method: Method,
        endpoint_path: &str,
        payload: Option<&Value>,
    ) -> Result<Value, ForgeMcpError> {
        let headers = self.request_headers()?;
        let resolved = self.origin.resolve_path(endpoint_path);
        let body_bytes = match payload {
            Some(v) => Some(Bytes::from(serde_json::to_vec(v)?)),
            None => None,
        };
        let resp = send_http1_request(
            HttpTarget {
                connect_host: &self.origin.connect_host,
                port: self.origin.port,
                authority: &self.origin.authority,
            },
            method,
            &resolved,
            &headers,
            body_bytes,
            Some(&self.token),
        )
        .await?;

        if resp.is_empty() {
            Ok(Value::Null)
        } else {
            Ok(serde_json::from_slice(&resp)?)
        }
    }

    /// Lists issue/PR comments and creates (`POST`) or updates (`PATCH`) the single Makefast
    /// proof comment in place.
    pub async fn upsert_pr_proof_comment(
        &self,
        repo: &str,
        pr_number: u64,
        rendered_body: &str,
    ) -> Result<CommentUpsertOutcome, ForgeMcpError> {
        let (owner, name) = validate_github_repo(repo)?;
        let list_path = format!("/repos/{owner}/{name}/issues/{pr_number}/comments");
        let list_val = self.call_json(Method::GET, &list_path, None).await?;
        let raw_comments: Vec<RawCommentItem> = serde_json::from_value(list_val)?;

        let pairs: Vec<(u64, String)> = raw_comments
            .into_iter()
            .map(|c| (c.id, c.body))
            .collect();

        match plan_pr_comment_upsert(&pairs, rendered_body) {
            CommentUpsertPlan::Create { body } => {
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

    /// Publishes a GitHub Check-Run (`POST /repos/{owner}/{repo}/check-runs`) and returns its `id`.
    pub async fn publish_check_run(
        &self,
        repo: &str,
        input: &ProofBundleInput,
        decision: &GateDecision,
        rendered_body: &str,
    ) -> Result<u64, ForgeMcpError> {
        let (owner, name) = validate_github_repo(repo)?;
        let payload = build_check_run_payload(input, decision, rendered_body);
        let path = format!("/repos/{owner}/{name}/check-runs");
        let resp = self.call_json(Method::POST, &path, Some(&payload)).await?;
        resp.get("id").and_then(Value::as_u64).ok_or_else(|| {
            ForgeMcpError::Http("GitHub check-runs response missing numeric `id`".to_string())
        })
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

    /// Squash-merges `pr_number` (`PUT /repos/{owner}/{repo}/pulls/{pr}/merge`) if and only if
    /// `decision.action == GateAction::AutoMergeAllowed`.
    pub async fn merge_pull_request_if_allowed(
        &self,
        repo: &str,
        pr_number: u64,
        commit_title: &str,
        decision: &GateDecision,
    ) -> Result<bool, ForgeMcpError> {
        let (owner, name) = validate_github_repo(repo)?;
        if decision.action != GateAction::AutoMergeAllowed {
            return Ok(false);
        }

        let path = format!("/repos/{owner}/{name}/pulls/{pr_number}/merge");
        let payload = json!({
            "commit_title": commit_title,
            "merge_method": "squash",
        });
        let resp = self.call_json(Method::PUT, &path, Some(&payload)).await?;
        let merged = resp.get("merged").and_then(Value::as_bool).unwrap_or(true);
        Ok(merged)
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
// 2. Live GitLab REST v4 Adapter (`GitLabRestAdapter`)
// ---------------------------------------------------------------------------

/// Live HTTP/1.1 GitLab REST v4 client implementing single-note MR proof upserts,
/// commit status checks, Merge Request creation, and policy-gated squash merges.
#[derive(Clone)]
pub struct GitLabRestAdapter {
    origin: ParsedHttpOrigin,
    token: String,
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
    /// Creates a new [`GitLabRestAdapter`] targeting `api_base_url` (e.g. `http://127.0.0.1:<port>`).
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

        Ok(Self { origin, token: tok })
    }

    /// Configured GitLab API base URL.
    pub fn api_base_url(&self) -> &str {
        &self.origin.raw
    }

    fn request_headers(&self) -> Result<Vec<(HeaderName, HeaderValue)>, ForgeMcpError> {
        let mut priv_tok = HeaderValue::from_str(&self.token)
            .map_err(|e| ForgeMcpError::InvalidInput(format!("invalid GitLab token header: {e}")))?;
        priv_tok.set_sensitive(true);

        let mut bearer = HeaderValue::from_str(&format!("Bearer {}", self.token))
            .map_err(|e| ForgeMcpError::InvalidInput(format!("invalid GitLab Bearer header: {e}")))?;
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
        let headers = self.request_headers()?;
        let resolved = self.origin.resolve_path(endpoint_path);
        let body_bytes = match payload {
            Some(v) => Some(Bytes::from(serde_json::to_vec(v)?)),
            None => None,
        };
        let resp = send_http1_request(
            HttpTarget {
                connect_host: &self.origin.connect_host,
                port: self.origin.port,
                authority: &self.origin.authority,
            },
            method,
            &resolved,
            &headers,
            body_bytes,
            Some(&self.token),
        )
        .await?;

        if resp.is_empty() {
            Ok(Value::Null)
        } else {
            Ok(serde_json::from_slice(&resp)?)
        }
    }

    /// Lists MR notes (`GET /api/v4/projects/{id}/merge_requests/{iid}/notes`) and either
    /// creates (`POST`) or updates (`PUT .../notes/{note_id}`) the single Makefast proof note.
    pub async fn upsert_pr_proof_comment(
        &self,
        repo: &str,
        pr_number: u64,
        rendered_body: &str,
    ) -> Result<CommentUpsertOutcome, ForgeMcpError> {
        let encoded_project = url_encode_gitlab_project(repo)?;
        let notes_path =
            format!("/api/v4/projects/{encoded_project}/merge_requests/{pr_number}/notes");
        let list_val = self.call_json(Method::GET, &notes_path, None).await?;
        let raw_notes: Vec<RawCommentItem> = serde_json::from_value(list_val)?;

        let pairs: Vec<(u64, String)> = raw_notes.into_iter().map(|n| (n.id, n.body)).collect();

        match plan_pr_comment_upsert(&pairs, rendered_body) {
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

    /// Publishes a GitLab commit status (`POST /api/v4/projects/{id}/statuses/{sha}`).
    pub async fn publish_check_run(
        &self,
        repo: &str,
        input: &ProofBundleInput,
        decision: &GateDecision,
        rendered_body: &str,
    ) -> Result<u64, ForgeMcpError> {
        let encoded_project = url_encode_gitlab_project(repo)?;
        let sha = validate_commit_sha_segment(&input.candidate_commit)?;
        let payload = build_gitlab_commit_status_payload(input, decision, rendered_body);
        let path = format!("/api/v4/projects/{encoded_project}/statuses/{sha}");
        let resp = self.call_json(Method::POST, &path, Some(&payload)).await?;
        resp.get("id").and_then(Value::as_u64).ok_or_else(|| {
            ForgeMcpError::Http("GitLab commit status response missing numeric `id`".to_string())
        })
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
        let head_sha = resp
            .get("sha")
            .and_then(Value::as_str)
            .map(str::to_owned);

        Ok(OpenedPullRequest {
            number: iid,
            url,
            head_sha,
        })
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
        let encoded_project = url_encode_gitlab_project(repo)?;
        if decision.action != GateAction::AutoMergeAllowed {
            return Ok(false);
        }

        let path = format!("/api/v4/projects/{encoded_project}/merge_requests/{pr_number}/merge");
        let payload = json!({
            "squash": true,
            "squash_commit_message": commit_title,
            "merge_commit_message": commit_title,
        });
        let resp = self.call_json(Method::PUT, &path, Some(&payload)).await?;
        let merged = match resp.get("state").and_then(Value::as_str) {
            Some(st) => st == "merged",
            None => resp.get("merged").and_then(Value::as_bool).unwrap_or(true),
        };
        Ok(merged)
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
