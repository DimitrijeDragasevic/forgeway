//! Outbound-only HTTPS/HTTP control-plane client (`product-plan.md §3.6`).
//!
//! VPC cluster runners open **zero** inbound ports: all job claiming and lease
//! completion calls dial outbound via `reqwest::Client` (`rustls-tls`, supporting
//! both `https://` and `http://` origins plus custom PEM root certificates) with
//! `Authorization: Bearer <token>` and strict 16 MiB streaming response body caps.

use std::net::IpAddr;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use fw_control::{ClaimJobRequest, CompleteJobRequest, CompleteJobResponse, SignedJobEnvelope};
use http::header::{HeaderValue, ACCEPT, AUTHORIZATION, CONNECTION, CONTENT_TYPE, HOST};
use http::{Method, Request, StatusCode, Uri};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;

use crate::WorkerError;

/// Maximum permitted HTTP response body size read by the worker client (16 MiB).
pub const MAX_CLIENT_BODY_BYTES: usize = 16 * 1024 * 1024;

const DEFAULT_CONTROL_PLANE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub(crate) struct ParsedHttpOrigin {
    pub(crate) raw: String,
    pub(crate) scheme: String,
    pub(crate) connect_host: String,
    pub(crate) port: u16,
    pub(crate) authority: String,
    pub(crate) base_path: String,
}

impl ParsedHttpOrigin {
    pub(crate) fn parse(raw: &str) -> Result<Self, WorkerError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(WorkerError::InvalidUri {
                uri: raw.to_string(),
                reason: "origin must not be empty".to_string(),
            });
        }

        let normalized = if trimmed.contains("://") {
            trimmed.to_string()
        } else {
            format!("http://{trimmed}")
        };

        let uri: Uri =
            normalized
                .parse()
                .map_err(|e: http::uri::InvalidUri| WorkerError::InvalidUri {
                    uri: raw.to_string(),
                    reason: e.to_string(),
                })?;

        let scheme = match uri.scheme_str() {
            Some("https") => "https".to_string(),
            Some("http") | None => "http".to_string(),
            Some(other) => {
                return Err(WorkerError::InvalidUri {
                    uri: raw.to_string(),
                    reason: format!(
                        "unsupported URI scheme `{other}` (expected `https` or `http`)"
                    ),
                });
            }
        };

        let authority = uri
            .authority()
            .ok_or_else(|| WorkerError::InvalidUri {
                uri: raw.to_string(),
                reason: "missing host authority".to_string(),
            })?
            .as_str()
            .to_string();

        let host_raw = uri.host().ok_or_else(|| WorkerError::InvalidUri {
            uri: raw.to_string(),
            reason: "missing host".to_string(),
        })?;
        let connect_host = host_raw
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host_raw)
            .to_string();

        if connect_host.is_empty() {
            return Err(WorkerError::InvalidUri {
                uri: raw.to_string(),
                reason: "host must not be empty".to_string(),
            });
        }

        if scheme == "http" && !host_is_loopback(&connect_host) {
            return Err(WorkerError::InvalidUri {
                uri: raw.to_string(),
                reason: format!(
                    "cleartext `http://` control-plane origin is forbidden for non-loopback host `{connect_host}`; use `https://`"
                ),
            });
        }

        let default_port = if scheme == "https" { 443 } else { 80 };
        let port = uri.port_u16().unwrap_or(default_port);
        let path = uri.path().trim_end_matches('/');
        let base_path = if path.is_empty() || path == "/" {
            String::new()
        } else {
            path.to_string()
        };

        Ok(Self {
            raw: raw.to_string(),
            scheme,
            connect_host,
            port,
            authority,
            base_path,
        })
    }

    pub(crate) fn resolve_path(&self, endpoint_path: &str) -> String {
        let normalized_ep = if endpoint_path.is_empty() {
            "/".to_string()
        } else if endpoint_path.starts_with('/') {
            endpoint_path.to_string()
        } else {
            format!("/{endpoint_path}")
        };

        if self.base_path.is_empty() {
            normalized_ep
        } else if normalized_ep == "/" {
            self.base_path.clone()
        } else {
            format!("{}{}", self.base_path, normalized_ep)
        }
    }

    pub(crate) fn resolve_url(&self, endpoint_path: &str) -> String {
        format!(
            "{}://{}{}",
            self.scheme,
            self.authority,
            self.resolve_path(endpoint_path)
        )
    }
}

pub(crate) struct BoundedHttpResponse {
    pub(crate) status: StatusCode,
    pub(crate) body: Bytes,
}

/// Loopback HTTP/1.1 probe helper used by [`crate::ManagedServiceProcess`].
pub(crate) async fn send_outbound_http1(
    origin: &ParsedHttpOrigin,
    method: Method,
    endpoint_path: &str,
    auth_header: Option<&HeaderValue>,
    json_body: Option<Bytes>,
    max_response_bytes: usize,
) -> Result<BoundedHttpResponse, WorkerError> {
    let resolved_path = origin.resolve_path(endpoint_path);
    let uri: Uri =
        resolved_path
            .parse()
            .map_err(|e: http::uri::InvalidUri| WorkerError::InvalidUri {
                uri: resolved_path.clone(),
                reason: e.to_string(),
            })?;

    let stream = TcpStream::connect((origin.connect_host.as_str(), origin.port))
        .await
        .map_err(|e| WorkerError::HttpTransport {
            target: origin.raw.clone(),
            reason: e.to_string(),
        })?;
    let _ = stream.set_nodelay(true);

    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(|e| WorkerError::HttpTransport {
            target: origin.raw.clone(),
            reason: e.to_string(),
        })?;

    tokio::spawn(async move {
        let _ = conn.await;
    });

    let host_val = HeaderValue::from_str(&origin.authority).map_err(|e| {
        WorkerError::HttpBuild(format!("invalid Host header `{}`: {e}", origin.authority))
    })?;

    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(HOST, host_val)
        .header(ACCEPT, HeaderValue::from_static("application/json"))
        .header(CONNECTION, HeaderValue::from_static("close"));

    if let Some(auth) = auth_header {
        builder = builder.header(AUTHORIZATION, auth.clone());
    }

    let body_bytes = if let Some(payload) = json_body {
        builder = builder.header(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        payload
    } else {
        Bytes::new()
    };

    let req = builder
        .body(Full::new(body_bytes))
        .map_err(|e| WorkerError::HttpBuild(e.to_string()))?;

    let resp = sender
        .send_request(req)
        .await
        .map_err(|e| WorkerError::HttpTransport {
            target: origin.raw.clone(),
            reason: e.to_string(),
        })?;

    let status = resp.status();
    let collected = Limited::new(resp.into_body(), max_response_bytes)
        .collect()
        .await
        .map_err(|err| {
            if err.downcast_ref::<LengthLimitError>().is_some() {
                WorkerError::ResponseTooLarge {
                    max_bytes: max_response_bytes,
                }
            } else {
                WorkerError::HttpTransport {
                    target: origin.raw.clone(),
                    reason: format!("failed reading HTTP response body: {err}"),
                }
            }
        })?;

    Ok(BoundedHttpResponse {
        status,
        body: collected.to_bytes(),
    })
}

/// Outbound-only HTTPS/HTTP client (`reqwest` + `rustls-tls`) for claiming signed jobs
/// and reporting lease completion to a Forgeway `ControlPlaneServer`.
#[derive(Clone)]
pub struct ControlPlaneClient {
    origin: ParsedHttpOrigin,
    auth_header: Option<HeaderValue>,
    extra_root_certs_pem: Vec<Vec<u8>>,
    http_client: reqwest::Client,
}

impl std::fmt::Debug for ControlPlaneClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlPlaneClient")
            .field("control_plane_origin", &self.origin.raw)
            .field("scheme", &self.origin.scheme)
            .field(
                "agent_token",
                &self.auth_header.as_ref().map(|_| "[REDACTED]"),
            )
            .field("extra_root_certs", &self.extra_root_certs_pem.len())
            .finish()
    }
}

impl ControlPlaneClient {
    /// Creates an outbound HTTPS/HTTP (`rustls-tls`) client targeting `control_plane_origin`
    /// with `Authorization: Bearer <agent_token>` (when `agent_token` is non-empty).
    pub fn new(
        control_plane_origin: impl Into<String>,
        agent_token: impl Into<String>,
    ) -> Result<Self, WorkerError> {
        let raw_origin = control_plane_origin.into();
        let origin = ParsedHttpOrigin::parse(&raw_origin)?;

        let token_raw = agent_token.into();
        let trimmed_token = token_raw.trim();
        let auth_header = if trimmed_token.is_empty() {
            None
        } else {
            let formatted = format!("Bearer {trimmed_token}");
            let mut hv = HeaderValue::from_str(&formatted).map_err(|e| {
                WorkerError::InvalidConfig(format!("invalid agent bearer token characters: {e}"))
            })?;
            hv.set_sensitive(true);
            Some(hv)
        };

        let http_client = build_control_plane_reqwest_client(&[])?;

        Ok(Self {
            origin,
            auth_header,
            extra_root_certs_pem: Vec::new(),
            http_client,
        })
    }

    /// Trusts an additional PEM-encoded root CA certificate (or PEM bundle) in `rustls`
    /// for self-hosted or VPC-internal `https://` `ControlPlaneServer` deployments.
    pub fn with_root_certificate_pem(mut self, cert_pem: &[u8]) -> Result<Self, WorkerError> {
        self.extra_root_certs_pem.push(cert_pem.to_vec());
        self.http_client = build_control_plane_reqwest_client(&self.extra_root_certs_pem)?;
        Ok(self)
    }

    /// Returns the configured control-plane origin string.
    pub fn control_plane_origin(&self) -> &str {
        &self.origin.raw
    }

    /// Returns `"https"` or `"http"` for the configured control-plane origin.
    pub fn scheme(&self) -> &str {
        &self.origin.scheme
    }

    /// Dials `POST /api/v1/jobs/claim` for `worker_id`.
    ///
    /// - `204 No Content` -> `Ok(None)` (queue empty)
    /// - `200 OK` -> deserializes and returns `Ok(Some(SignedJobEnvelope))`
    pub async fn claim_signed_job(
        &self,
        worker_id: &str,
    ) -> Result<Option<SignedJobEnvelope>, WorkerError> {
        let trimmed_worker = worker_id.trim();
        if trimmed_worker.is_empty() {
            return Err(WorkerError::InvalidConfig(
                "worker_id must not be empty".to_string(),
            ));
        }

        let payload = serde_json::to_vec(&ClaimJobRequest {
            worker_id: trimmed_worker.to_string(),
        })?;

        let resp = self
            .send_json_post("/api/v1/jobs/claim", Bytes::from(payload))
            .await?;

        match resp.status {
            StatusCode::NO_CONTENT => Ok(None),
            StatusCode::OK => {
                let envelope: SignedJobEnvelope = serde_json::from_slice(&resp.body)?;
                Ok(Some(envelope))
            }
            other => Err(WorkerError::HttpStatus {
                endpoint: "/api/v1/jobs/claim".to_string(),
                status: other.as_u16(),
                body: String::from_utf8_lossy(&resp.body).into_owned(),
            }),
        }
    }

    /// Dials `POST /api/v1/jobs/complete` to mark `job_id` as `Succeeded` for `worker_id`.
    pub async fn complete_job(&self, job_id: &str, worker_id: &str) -> Result<bool, WorkerError> {
        self.complete_job_with_result(job_id, worker_id, None).await
    }

    /// Dials `POST /api/v1/jobs/complete` to mark `job_id` as `Succeeded` for `worker_id`,
    /// attaching an optional structured `result_summary` payload (proof run, DSSE receipt,
    /// and/or incident reproduction summary).
    pub async fn complete_job_with_result(
        &self,
        job_id: &str,
        worker_id: &str,
        result_summary: Option<serde_json::Value>,
    ) -> Result<bool, WorkerError> {
        let trimmed_job = job_id.trim();
        let trimmed_worker = worker_id.trim();
        if trimmed_job.is_empty() || trimmed_worker.is_empty() {
            return Err(WorkerError::InvalidConfig(
                "job_id and worker_id must not be empty".to_string(),
            ));
        }

        let payload = serde_json::to_vec(&CompleteJobRequest {
            job_id: trimmed_job.to_string(),
            worker_id: trimmed_worker.to_string(),
            result_summary,
        })?;

        let resp = self
            .send_json_post("/api/v1/jobs/complete", Bytes::from(payload))
            .await?;

        match resp.status {
            StatusCode::OK | StatusCode::CONFLICT => {
                let parsed: CompleteJobResponse = serde_json::from_slice(&resp.body)?;
                Ok(parsed.completed)
            }
            other => Err(WorkerError::HttpStatus {
                endpoint: "/api/v1/jobs/complete".to_string(),
                status: other.as_u16(),
                body: String::from_utf8_lossy(&resp.body).into_owned(),
            }),
        }
    }

    async fn send_json_post(
        &self,
        endpoint_path: &str,
        json_body: Bytes,
    ) -> Result<BoundedHttpResponse, WorkerError> {
        let url = self.origin.resolve_url(endpoint_path);
        let mut req_builder = self
            .http_client
            .post(&url)
            .header(ACCEPT, HeaderValue::from_static("application/json"))
            .header(CONTENT_TYPE, HeaderValue::from_static("application/json"))
            .body(json_body);

        if let Some(ref auth) = self.auth_header {
            req_builder = req_builder.header(AUTHORIZATION, auth.clone());
        }

        let mut resp = req_builder
            .send()
            .await
            .map_err(|e| WorkerError::HttpTransport {
                target: self.origin.raw.clone(),
                reason: e.to_string(),
            })?;

        let status = resp.status();
        if let Some(len) = resp.content_length() {
            if len > MAX_CLIENT_BODY_BYTES as u64 {
                return Err(WorkerError::ResponseTooLarge {
                    max_bytes: MAX_CLIENT_BODY_BYTES,
                });
            }
        }

        let mut body = BytesMut::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| WorkerError::HttpTransport {
            target: self.origin.raw.clone(),
            reason: format!("failed reading HTTP response body: {e}"),
        })? {
            if body.len().saturating_add(chunk.len()) > MAX_CLIENT_BODY_BYTES {
                return Err(WorkerError::ResponseTooLarge {
                    max_bytes: MAX_CLIENT_BODY_BYTES,
                });
            }
            body.extend_from_slice(&chunk);
        }

        Ok(BoundedHttpResponse {
            status,
            body: body.freeze(),
        })
    }
}

pub(crate) fn host_is_loopback(host: &str) -> bool {
    let clean = host.trim_matches(|c| c == '[' || c == ']');
    let lower = clean.to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") {
        return true;
    }
    clean.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

pub(crate) fn build_control_plane_reqwest_client(
    extra_root_certs_pem: &[Vec<u8>],
) -> Result<reqwest::Client, WorkerError> {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let mut builder = reqwest::Client::builder()
        .use_rustls_tls()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(DEFAULT_CONTROL_PLANE_TIMEOUT);

    for pem_bytes in extra_root_certs_pem {
        let certs = reqwest::Certificate::from_pem_bundle(pem_bytes).map_err(|e| {
            WorkerError::InvalidConfig(format!("invalid root certificate PEM: {e}"))
        })?;
        for cert in certs {
            builder = builder.add_root_certificate(cert);
        }
    }

    builder
        .build()
        .map_err(|e| WorkerError::HttpBuild(format!("failed to build reqwest rustls client: {e}")))
}
