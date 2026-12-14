//! Sandboxed `git` branch/commit/diff/push driver (`GitBranchDriver`) and HTTPS
//! GitHub REST v3 `ForgeAdapter` (`HttpsGitHubForgeAdapter`) for production
//! Fork-Fix-Prove-PR remediation (`product-plan.md §1 Rule 2, §3.3, §3.4`).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use bytes::BytesMut;
use http::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT,
};
use http::Uri;
use mf_forge_mcp::{
    build_check_run_payload, plan_pr_comment_upsert, redact_forge_error, CommentUpsertOutcome,
    CommentUpsertPlan, ForgeAdapter, ForgeBoxFuture, ForgeKind, ForgeMcpError, OpenedPullRequest,
    GITHUB_DEFAULT_PAGE_SIZE, MAX_FORGE_RESPONSE_BYTES, MAX_GITHUB_COMMENT_PAGES,
    PROOF_COMMENT_MARKER,
};
use mf_protocol::{GateAction, GateDecision, ProofBundleInput};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::process::Command;

use crate::gateway::{ensure_rustls_ring_provider, is_loopback_host, strip_url_userinfo};
use crate::sandbox::validate_and_canonicalize_worktree;
use crate::tools::AgentToolGuard;
use crate::AgentError;

const DEFAULT_GIT_TIMEOUT: Duration = Duration::from_secs(30);
const SAFE_GIT_PATH: &str = "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin";
const GIT_HARDENING_ARGS: &[&str] = &[
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.untrackedCache=false",
    "-c",
    "core.sshCommand=/bin/false",
    "-c",
    "core.pager=cat",
    "-c",
    "core.editor=false",
    "-c",
    "protocol.allow=user",
    "-c",
    "protocol.ext.allow=never",
    "-c",
    "commit.gpgsign=false",
    "-c",
    "tag.gpgSign=false",
    "-c",
    "diff.external=",
    "-c",
    "credential.helper=",
];

/// Strips any accidental `Co-Authored-By:` or `Generated with ...` attribution trailer lines.
pub fn strip_attribution_trailers(raw: &str) -> String {
    let kept: Vec<&str> = raw
        .lines()
        .filter(|line| {
            let trimmed_lower = line.trim().to_ascii_lowercase();
            !trimmed_lower.starts_with("co-authored-by:")
                && !trimmed_lower.starts_with("generated with ")
                && !trimmed_lower.starts_with("🤖 generated with")
        })
        .collect();
    kept.join("\n").trim().to_string()
}

/// Executes real `/usr/bin/git` (`git`) subprocesses with a scrubbed environment
/// (`env_clear()`, safe `PATH`/`HOME`, `GIT_TERMINAL_PROMPT=0`, `GIT_CONFIG_NOSYSTEM=1`,
/// `GIT_CONFIG_GLOBAL=/dev/null`) while enforcing [`AgentToolGuard`] PR-only branch and
/// file-write boundaries so `main`, `master`, `production`, and `release/*` are never
/// checked out for writing or pushed to.
#[derive(Debug, Clone)]
pub struct GitBranchDriver {
    guard: AgentToolGuard,
    git_binary: PathBuf,
}

/// Alias for [`GitBranchDriver`].
pub type GitWorktreeDriver = GitBranchDriver;

impl GitBranchDriver {
    /// Creates a new [`GitBranchDriver`] protecting `default_branch` (plus `main`/`master`/`production`/`release/*`).
    pub fn new(default_branch: impl Into<String>) -> Self {
        Self::from_guard(AgentToolGuard::new(default_branch))
    }

    /// Creates a new [`GitBranchDriver`] backed by an existing [`AgentToolGuard`].
    pub fn from_guard(guard: AgentToolGuard) -> Self {
        let git_binary = if Path::new("/usr/bin/git").exists() {
            PathBuf::from("/usr/bin/git")
        } else {
            PathBuf::from("git")
        };
        Self { guard, git_binary }
    }

    /// Underlying [`AgentToolGuard`] enforced by this driver.
    pub fn guard(&self) -> &AgentToolGuard {
        &self.guard
    }

    /// Validates `branch_name` via [`AgentToolGuard`] (blocking `main`, `master`,
    /// `production`, `release/*`, refspec `:`, and `..`) and checks out `<branch_name>`
    /// via `git checkout -B <branch_name>`.
    pub async fn prepare_feature_branch(
        &self,
        worktree: &Path,
        branch_name: &str,
    ) -> Result<String, AgentError> {
        ensure_not_protected_or_release_branch(branch_name, self.guard.default_branch())?;
        let validated_branch = self.guard.validate_proposed_branch(branch_name)?;
        let canonical_wt = validate_and_canonicalize_worktree(worktree)?;

        self.run_git(
            Path::new(&canonical_wt),
            &["checkout", "-B", &validated_branch],
            &[],
        )
        .await?;

        Ok(validated_branch)
    }

    /// Validates every relative path in `paths` with [`AgentToolGuard::validate_edit_path`],
    /// verifies the checked-out branch is an allowed feature branch, strips any accidental
    /// `Co-Authored-By` lines from `message`, stages and commits the changes, and returns
    /// the 40-char commit SHA via `git rev-parse HEAD`.
    pub async fn stage_and_commit(
        &self,
        worktree: &Path,
        paths: &[String],
        author_name: &str,
        author_email: &str,
        message: &str,
    ) -> Result<String, AgentError> {
        if paths.is_empty() {
            return Err(AgentError::InvalidRemediationPlan(
                "stage_and_commit requires at least one modified path".to_string(),
            ));
        }

        let clean_author = author_name.trim();
        let clean_email = author_email.trim();
        if clean_author.is_empty()
            || clean_email.is_empty()
            || clean_author.chars().any(|c| c.is_control())
            || clean_email.chars().any(|c| c.is_control())
        {
            return Err(AgentError::InvalidRemediationPlan(
                "git author_name and author_email must be non-empty and free of control characters"
                    .to_string(),
            ));
        }

        let clean_msg = strip_attribution_trailers(message);
        if clean_msg.is_empty() {
            return Err(AgentError::InvalidRemediationPlan(
                "git commit message must not be empty".to_string(),
            ));
        }

        let canonical_wt = validate_and_canonicalize_worktree(worktree)?;
        let wt_path = Path::new(&canonical_wt);

        // Verify the active branch inside `worktree` is an authorized non-default feature branch.
        let current_branch = self
            .run_git(wt_path, &["symbolic-ref", "--short", "HEAD"], &[])
            .await?
            .trim()
            .to_string();
        ensure_not_protected_or_release_branch(&current_branch, self.guard.default_branch())?;
        self.guard
            .authorize_tool("commit_fork_branch", Some(&current_branch))?;

        let mut normalized_paths = Vec::with_capacity(paths.len());
        for rel_path in paths {
            let abs_target = self.guard.validate_edit_path(wt_path, rel_path)?;
            let rel_clean = abs_target
                .strip_prefix(wt_path)
                .map_err(|_| {
                    AgentError::ForbiddenWriteBoundary(format!(
                        "validated path `{}` escaped worktree `{canonical_wt}`",
                        abs_target.display()
                    ))
                })?
                .to_str()
                .ok_or_else(|| {
                    AgentError::ForbiddenWriteBoundary(
                        "non-UTF8 path inside git worktree".to_string(),
                    )
                })?
                .to_string();
            normalized_paths.push(rel_clean);
        }

        let mut add_args: Vec<&str> = Vec::with_capacity(2 + normalized_paths.len());
        add_args.push("add");
        add_args.push("--");
        for p in &normalized_paths {
            add_args.push(p.as_str());
        }
        self.run_git(wt_path, &add_args, &[]).await?;

        let author_envs = [
            ("GIT_AUTHOR_NAME", clean_author),
            ("GIT_AUTHOR_EMAIL", clean_email),
            ("GIT_COMMITTER_NAME", clean_author),
            ("GIT_COMMITTER_EMAIL", clean_email),
        ];
        self.run_git(
            wt_path,
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--no-verify",
                "-m",
                &clean_msg,
            ],
            &author_envs,
        )
        .await?;

        let sha = self
            .run_git(wt_path, &["rev-parse", "HEAD"], &[])
            .await?
            .trim()
            .to_string();

        if sha.len() != 40 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(AgentError::InvalidRemediationPlan(format!(
                "expected 40-char hex SHA from `git rev-parse HEAD`, got `{sha}`"
            )));
        }

        Ok(sha)
    }

    /// Returns the unified git diff between `base_ref` and `HEAD` (`git diff <base_ref>..HEAD --`).
    pub async fn diff_from_base(
        &self,
        worktree: &Path,
        base_ref: &str,
    ) -> Result<String, AgentError> {
        let clean_base = base_ref.trim();
        if clean_base.is_empty()
            || clean_base.starts_with('-')
            || clean_base.contains("..")
            || clean_base
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(AgentError::InvalidBasePolicy(format!(
                "invalid git base_ref `{base_ref}`"
            )));
        }

        let canonical_wt = validate_and_canonicalize_worktree(worktree)?;
        let range = format!("{clean_base}..HEAD");
        self.run_git(
            Path::new(&canonical_wt),
            &["diff", "--no-ext-diff", "--no-textconv", &range, "--"],
            &[],
        )
        .await
    }

    /// Pushes `branch_name` to `remote` (`git push <remote> refs/heads/<branch>:refs/heads/<branch>`),
    /// unconditionally blocking `main`, `master`, `production`, `release/*`, and refspec injection.
    pub async fn push_feature_branch(
        &self,
        worktree: &Path,
        remote: &str,
        branch_name: &str,
    ) -> Result<(), AgentError> {
        let clean_remote = remote.trim();
        if clean_remote.is_empty()
            || clean_remote.starts_with('-')
            || clean_remote.chars().any(|c| c.is_control())
        {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "invalid or unsafe git remote `{remote}`"
            )));
        }

        let trimmed_branch = branch_name.trim();
        if trimmed_branch.starts_with('+') || trimmed_branch.contains(':') {
            return Err(AgentError::ForbiddenWriteBoundary(format!(
                "git push refspec or force-push syntax in `{branch_name}` is forbidden"
            )));
        }

        ensure_not_protected_or_release_branch(trimmed_branch, self.guard.default_branch())?;
        let validated_branch = self.guard.validate_proposed_branch(trimmed_branch)?;

        // Require explicit feature namespace (`makefast/*`, `fix/*`, `feat/*`) without auto-prefixing `main`.
        let canonical_wt = validate_and_canonicalize_worktree(worktree)?;
        let refspec = format!("refs/heads/{validated_branch}:refs/heads/{validated_branch}");
        self.run_git(
            Path::new(&canonical_wt),
            &["push", clean_remote, &refspec],
            &[],
        )
        .await?;

        Ok(())
    }

    async fn run_git(
        &self,
        canonical_wt: &Path,
        args: &[&str],
        extra_env: &[(&str, &str)],
    ) -> Result<String, AgentError> {
        let private_home = tempfile::Builder::new()
            .prefix("mf-git-home-")
            .tempdir()
            .map_err(AgentError::Io)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(private_home.path(), std::fs::Permissions::from_mode(0o700))?;
        }

        let mut cmd = Command::new(&self.git_binary);
        cmd.args(GIT_HARDENING_ARGS)
            .args(args)
            .current_dir(canonical_wt)
            .env_clear()
            .env("PATH", SAFE_GIT_PATH)
            .env("HOME", private_home.path())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("LC_ALL", "C.UTF-8")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        for (k, v) in extra_env {
            cmd.env(k, v);
        }

        let output = tokio::time::timeout(DEFAULT_GIT_TIMEOUT, cmd.output())
            .await
            .map_err(|_| {
                AgentError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("git {:?} timed out after {:?}", args, DEFAULT_GIT_TIMEOUT),
                ))
            })?
            .map_err(|e| {
                AgentError::Io(std::io::Error::new(
                    e.kind(),
                    format!("failed spawning `{}`: {e}", self.git_binary.display()),
                ))
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            return Err(AgentError::Io(std::io::Error::other(format!(
                "git {} exited with {:?}: {detail}",
                args.first().copied().unwrap_or(""),
                output.status.code()
            ))));
        }

        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

fn ensure_not_protected_or_release_branch(
    raw_branch: &str,
    default_branch: &str,
) -> Result<(), AgentError> {
    let stripped = raw_branch
        .trim()
        .strip_prefix("refs/heads/")
        .unwrap_or_else(|| raw_branch.trim());
    let lower = stripped.to_ascii_lowercase();
    let default_lower = default_branch
        .trim()
        .strip_prefix("refs/heads/")
        .unwrap_or_else(|| default_branch.trim())
        .to_ascii_lowercase();

    if lower.is_empty()
        || lower == default_lower
        || matches!(
            lower.as_str(),
            "main" | "master" | "production" | "prod" | "trunk" | "head"
        )
        || lower.starts_with("release/")
    {
        return Err(AgentError::ForbiddenWriteBoundary(format!(
            "checking out or pushing protected branch `{stripped}` is forbidden"
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// TLS-capable GitHub REST v3 `ForgeAdapter` (`HttpsGitHubForgeAdapter`)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct RawIssueComment {
    id: u64,
    #[serde(default)]
    body: String,
    #[serde(default)]
    html_url: Option<String>,
}

/// Production HTTPS/HTTP GitHub REST v3 [`ForgeAdapter`] backed by `reqwest` + `rustls-tls`,
/// supporting custom enterprise/test CA roots via [`HttpsGitHubForgeAdapter::with_root_certificate_pem`].
#[derive(Clone)]
pub struct HttpsGitHubForgeAdapter {
    api_base_url: String,
    token: String,
    user_agent: String,
    root_certs_pem: Vec<Vec<u8>>,
    client: reqwest::Client,
}

impl std::fmt::Debug for HttpsGitHubForgeAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpsGitHubForgeAdapter")
            .field("api_base_url", &strip_url_userinfo(&self.api_base_url))
            .field("user_agent", &self.user_agent)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

impl HttpsGitHubForgeAdapter {
    /// Creates a new [`HttpsGitHubForgeAdapter`] targeting `api_base_url` (`https://`, or `http://` strictly for loopback hosts).
    pub fn new(
        api_base_url: impl Into<String>,
        token: impl Into<String>,
        user_agent: impl Into<String>,
    ) -> Result<Self, AgentError> {
        let base_raw = api_base_url.into();
        let base_trimmed = base_raw.trim().trim_end_matches('/');
        let safe_base = strip_url_userinfo(base_trimmed);
        if base_trimmed.is_empty()
            || (!base_trimmed.starts_with("https://") && !base_trimmed.starts_with("http://"))
        {
            return Err(AgentError::InvalidGatewayConfig(format!(
                "GitHub api_base_url `{safe_base}` must start with `https://` (or loopback `http://`)"
            )));
        }
        let parsed_uri: Uri = base_trimmed.parse().map_err(|e| {
            AgentError::InvalidGatewayConfig(format!(
                "invalid GitHub api_base_url `{safe_base}`: {e}"
            ))
        })?;
        let Some(host) = parsed_uri.host().filter(|h| !h.is_empty()) else {
            return Err(AgentError::InvalidGatewayConfig(format!(
                "GitHub api_base_url `{safe_base}` missing host"
            )));
        };
        if parsed_uri.scheme_str() == Some("http") && !is_loopback_host(host) {
            return Err(AgentError::InvalidGatewayConfig(format!(
                "plaintext `http://` GitHub api_base_url `{safe_base}` is forbidden for non-loopback hosts; use `https://`"
            )));
        }

        let tok = token.into().trim().to_string();
        if tok.is_empty() || tok.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) {
            return Err(AgentError::InvalidGatewayConfig(
                "GitHub token must be non-empty and free of control characters".to_string(),
            ));
        }

        let ua_raw = user_agent.into();
        let ua = if ua_raw.trim().is_empty() {
            "makefast-agent/1.0".to_string()
        } else {
            ua_raw.trim().to_string()
        };

        let client = build_github_reqwest_client(&[])?;
        Ok(Self {
            api_base_url: base_trimmed.to_string(),
            token: tok,
            user_agent: ua,
            root_certs_pem: Vec::new(),
            client,
        })
    }

    /// Trusts an additional PEM-encoded root CA certificate for GitHub Enterprise / TLS 1.3 tests.
    pub fn with_root_certificate_pem(mut self, cert_pem: &[u8]) -> Result<Self, AgentError> {
        self.root_certs_pem.push(cert_pem.to_vec());
        self.client = build_github_reqwest_client(&self.root_certs_pem)?;
        Ok(self)
    }

    fn redact_err(&self, err: ForgeMcpError) -> ForgeMcpError {
        redact_forge_error(err, &[self.token.as_str()])
    }

    fn headers(&self) -> Result<HeaderMap, ForgeMcpError> {
        let mut map = HeaderMap::new();
        let mut auth = HeaderValue::from_str(&format!("Bearer {}", self.token)).map_err(|_| {
            ForgeMcpError::InvalidInput("invalid GitHub token header value".to_string())
        })?;
        auth.set_sensitive(true);
        map.insert(AUTHORIZATION, auth);
        map.insert(
            USER_AGENT,
            HeaderValue::from_str(&self.user_agent).map_err(|e| {
                self.redact_err(ForgeMcpError::InvalidInput(format!(
                    "invalid User-Agent: {e}"
                )))
            })?,
        );
        map.insert(
            ACCEPT,
            HeaderValue::from_static("application/vnd.github+json"),
        );
        map.insert(
            HeaderName::from_static("x-github-api-version"),
            HeaderValue::from_static("2022-11-28"),
        );
        Ok(map)
    }

    async fn send_json(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, ForgeMcpError> {
        if !path.starts_with('/')
            || path.starts_with("//")
            || path
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || c == '@')
        {
            return Err(self.redact_err(ForgeMcpError::InvalidInput(format!(
                "invalid GitHub API request path `{path}`"
            ))));
        }
        let url = format!("{}{}", self.api_base_url, path);
        let mut hdrs = self.headers()?;
        let mut rb = self.client.request(method, &url);
        if let Some(payload) = body {
            hdrs.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            let encoded =
                serde_json::to_vec(payload).map_err(|e| self.redact_err(ForgeMcpError::Json(e)))?;
            rb = rb.body(encoded);
        }
        let mut resp = rb.headers(hdrs).send().await.map_err(|e| {
            let safe_err = strip_url_userinfo(&e.to_string());
            self.redact_err(ForgeMcpError::Http(format!(
                "GitHub HTTPS request failed: {safe_err}"
            )))
        })?;

        let status = resp.status();
        if let Some(cl) = resp.content_length() {
            if cl > MAX_FORGE_RESPONSE_BYTES as u64 {
                return Err(ForgeMcpError::Http(format!(
                    "GitHub HTTP response exceeded {} byte limit",
                    MAX_FORGE_RESPONSE_BYTES
                )));
            }
        }

        let mut buf = BytesMut::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| {
            let safe_err = strip_url_userinfo(&e.to_string());
            self.redact_err(ForgeMcpError::Http(format!(
                "reading GitHub response failed: {safe_err}"
            )))
        })? {
            if buf.len().saturating_add(chunk.len()) > MAX_FORGE_RESPONSE_BYTES {
                return Err(ForgeMcpError::Http(format!(
                    "GitHub HTTP response exceeded {} byte limit",
                    MAX_FORGE_RESPONSE_BYTES
                )));
            }
            buf.extend_from_slice(&chunk);
        }

        let bytes = buf.freeze();
        if !status.is_success() {
            let msg = strip_url_userinfo(&String::from_utf8_lossy(&bytes));
            return Err(self.redact_err(ForgeMcpError::Http(format!(
                "GitHub HTTP {} on `{path}`: {msg}",
                status.as_u16()
            ))));
        }
        if bytes.is_empty() {
            Ok(Value::Null)
        } else {
            serde_json::from_slice(&bytes).map_err(|e| self.redact_err(ForgeMcpError::Json(e)))
        }
    }
}

fn build_github_reqwest_client(root_pems: &[Vec<u8>]) -> Result<reqwest::Client, AgentError> {
    ensure_rustls_ring_provider();
    let mut builder = reqwest::Client::builder()
        .use_rustls_tls()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30));
    for pem in root_pems {
        let certs = reqwest::Certificate::from_pem_bundle(pem)
            .or_else(|_| reqwest::Certificate::from_pem(pem).map(|c| vec![c]))
            .map_err(|e| AgentError::InvalidGatewayConfig(format!("invalid GitHub CA PEM: {e}")))?;
        for cert in certs {
            builder = builder.add_root_certificate(cert);
        }
    }
    builder.build().map_err(|e| {
        AgentError::InvalidGatewayConfig(format!("failed building GitHub client: {e}"))
    })
}

fn split_owner_repo(repo: &str) -> Result<(&str, &str), ForgeMcpError> {
    let trimmed = repo.trim();
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() != 2
        || parts.iter().any(|s| {
            s.is_empty()
                || *s == "."
                || *s == ".."
                || !s
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        })
    {
        return Err(ForgeMcpError::InvalidInput(format!(
            "GitHub repo `{repo}` must be in `owner/repo` format"
        )));
    }
    Ok((parts[0], parts[1]))
}

impl ForgeAdapter for HttpsGitHubForgeAdapter {
    fn forge_kind(&self) -> ForgeKind {
        ForgeKind::GitHub
    }

    fn upsert_pr_proof_comment<'a>(
        &'a self,
        repo: &'a str,
        pr_number: u64,
        rendered_body: &'a str,
    ) -> ForgeBoxFuture<'a, Result<CommentUpsertOutcome, ForgeMcpError>> {
        Box::pin(async move {
            let res: Result<CommentUpsertOutcome, ForgeMcpError> = async {
                let (owner, name) = split_owner_repo(repo)?;
                let body = if rendered_body.trim_start().starts_with(PROOF_COMMENT_MARKER) {
                    rendered_body.to_string()
                } else {
                    format!("{PROOF_COMMENT_MARKER}\n{rendered_body}")
                };
                let list_path = format!("/repos/{owner}/{name}/issues/{pr_number}/comments");
                let mut pairs: Vec<(u64, String)> = Vec::new();
                // Read pages until a short page, or the page holding the marked comment, as
                // `GitHubRestAdapter::list_issue_comments` does.
                for page in 1..=MAX_GITHUB_COMMENT_PAGES {
                    let path = if page == 1 {
                        list_path.clone()
                    } else {
                        format!("{list_path}?page={page}")
                    };
                    let list_val = self.send_json(reqwest::Method::GET, &path, None).await?;
                    let items: Vec<RawIssueComment> = serde_json::from_value(list_val)?;
                    let full_page = items.len() >= GITHUB_DEFAULT_PAGE_SIZE;
                    let has_marker = items
                        .iter()
                        .any(|c| c.body.trim_start().starts_with(PROOF_COMMENT_MARKER));
                    pairs.extend(items.into_iter().map(|c| (c.id, c.body)));
                    if !full_page || has_marker {
                        break;
                    }
                }
                match plan_pr_comment_upsert(&pairs, &body) {
                    CommentUpsertPlan::Create { body } => {
                        let val = self
                            .send_json(
                                reqwest::Method::POST,
                                &list_path,
                                Some(&json!({ "body": body })),
                            )
                            .await?;
                        let created: RawIssueComment = serde_json::from_value(val)?;
                        Ok(CommentUpsertOutcome {
                            comment_id: created.id,
                            created: true,
                            html_url: created.html_url,
                        })
                    }
                    CommentUpsertPlan::Update { comment_id, body } => {
                        let patch_path =
                            format!("/repos/{owner}/{name}/issues/comments/{comment_id}");
                        let val = self
                            .send_json(
                                reqwest::Method::PATCH,
                                &patch_path,
                                Some(&json!({ "body": body })),
                            )
                            .await?;
                        Ok(CommentUpsertOutcome {
                            comment_id: val.get("id").and_then(Value::as_u64).unwrap_or(comment_id),
                            created: false,
                            html_url: val
                                .get("html_url")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                        })
                    }
                }
            }
            .await;
            res.map_err(|e| self.redact_err(e))
        })
    }

    fn publish_check_run<'a>(
        &'a self,
        repo: &'a str,
        input: &'a ProofBundleInput,
        decision: &'a GateDecision,
        rendered_body: &'a str,
    ) -> ForgeBoxFuture<'a, Result<u64, ForgeMcpError>> {
        Box::pin(async move {
            let res: Result<u64, ForgeMcpError> = async {
                let (owner, name) = split_owner_repo(repo)?;
                let payload = build_check_run_payload(input, decision, rendered_body);
                let path = format!("/repos/{owner}/{name}/check-runs");
                let resp = self
                    .send_json(reqwest::Method::POST, &path, Some(&payload))
                    .await?;
                resp.get("id").and_then(Value::as_u64).ok_or_else(|| {
                    ForgeMcpError::Http(
                        "GitHub check-runs response missing numeric `id`".to_string(),
                    )
                })
            }
            .await;
            res.map_err(|e| self.redact_err(e))
        })
    }

    fn open_pull_request<'a>(
        &'a self,
        repo: &'a str,
        head_branch: &'a str,
        base_branch: &'a str,
        title: &'a str,
        body: &'a str,
    ) -> ForgeBoxFuture<'a, Result<OpenedPullRequest, ForgeMcpError>> {
        Box::pin(async move {
            let res: Result<OpenedPullRequest, ForgeMcpError> = async {
                let (owner, name) = split_owner_repo(repo)?;
                let path = format!("/repos/{owner}/{name}/pulls");
                let payload = json!({
                    "title": title,
                    "head": head_branch,
                    "base": base_branch,
                    "body": body,
                });
                let resp = self
                    .send_json(reqwest::Method::POST, &path, Some(&payload))
                    .await?;
                let number = resp.get("number").and_then(Value::as_u64).ok_or_else(|| {
                    ForgeMcpError::Http(
                        "GitHub pulls response missing numeric `number`".to_string(),
                    )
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
        })
    }

    fn merge_pull_request_if_allowed<'a>(
        &'a self,
        repo: &'a str,
        pr_number: u64,
        commit_title: &'a str,
        decision: &'a GateDecision,
    ) -> ForgeBoxFuture<'a, Result<bool, ForgeMcpError>> {
        Box::pin(async move {
            let res: Result<bool, ForgeMcpError> = async {
                let (owner, name) = split_owner_repo(repo)?;
                if decision.action != GateAction::AutoMergeAllowed {
                    return Ok(false);
                }
                let path = format!("/repos/{owner}/{name}/pulls/{pr_number}/merge");
                let payload = json!({
                    "commit_title": commit_title,
                    "merge_method": "squash",
                });
                let resp = self
                    .send_json(reqwest::Method::PUT, &path, Some(&payload))
                    .await?;
                Ok(resp.get("merged").and_then(Value::as_bool).unwrap_or(true))
            }
            .await;
            res.map_err(|e| self.redact_err(e))
        })
    }
}
