//! Shared HTTP/1.1 & HTTPS (TLS 1.2/1.3) client transport and header conversion utilities.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use fw_protocol::INTERNAL_BODY_BASE64_HEADER;
use http::header::{HeaderMap, HeaderName, HeaderValue, CONNECTION, HOST};
use http::{Method, Request, Uri};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper_util::rt::TokioIo;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, ServerName};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use crate::ReplayError;

/// Maximum HTTP request/response body size buffered by `fw-replay` (16 MiB).
pub(crate) const MAX_HTTP_BODY_BYTES: usize = 16 * 1024 * 1024;
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub(crate) struct ParsedOrigin {
    pub(crate) raw: String,
    pub(crate) use_tls: bool,
    pub(crate) connect_host: String,
    pub(crate) port: u16,
    pub(crate) authority: String,
    pub(crate) base_path: String,
}

impl ParsedOrigin {
    pub(crate) fn parse(raw: &str) -> Result<Self, ReplayError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ReplayError::InvalidUri {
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
                .map_err(|e: http::uri::InvalidUri| ReplayError::InvalidUri {
                    uri: raw.to_string(),
                    reason: e.to_string(),
                })?;

        let use_tls = match uri.scheme_str() {
            Some("http") | None => false,
            Some("https") => true,
            Some(other) => {
                return Err(ReplayError::InvalidUri {
                    uri: raw.to_string(),
                    reason: format!(
                        "unsupported URI scheme `{other}` (expected `http` or `https`)"
                    ),
                });
            }
        };

        let authority = uri
            .authority()
            .ok_or_else(|| ReplayError::InvalidUri {
                uri: raw.to_string(),
                reason: "missing host authority".to_string(),
            })?
            .as_str()
            .to_string();

        let host_raw = uri.host().ok_or_else(|| ReplayError::InvalidUri {
            uri: raw.to_string(),
            reason: "missing host".to_string(),
        })?;
        let connect_host = host_raw
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host_raw)
            .to_string();

        if connect_host.is_empty() {
            return Err(ReplayError::InvalidUri {
                uri: raw.to_string(),
                reason: "host must not be empty".to_string(),
            });
        }

        let port = uri.port_u16().unwrap_or(if use_tls { 443 } else { 80 });
        let path = uri.path().trim_end_matches('/');
        let base_path = if path.is_empty() || path == "/" {
            String::new()
        } else {
            path.to_string()
        };

        Ok(Self {
            raw: raw.to_string(),
            use_tls,
            connect_host,
            port,
            authority,
            base_path,
        })
    }

    pub(crate) fn resolve_path_and_query(&self, path_and_query: &str) -> String {
        let normalized_pq = if path_and_query.is_empty() {
            "/".to_string()
        } else if path_and_query.starts_with('/') {
            path_and_query.to_string()
        } else {
            format!("/{path_and_query}")
        };

        if self.base_path.is_empty() {
            normalized_pq
        } else if normalized_pq == "/" {
            self.base_path.clone()
        } else {
            format!("{}{}", self.base_path, normalized_pq)
        }
    }
}

#[derive(Debug)]
pub(crate) struct RawHttpResponse {
    pub(crate) status: u16,
    pub(crate) headers: BTreeMap<String, String>,
    pub(crate) raw_headers: Vec<(String, String)>,
    pub(crate) body: Bytes,
}

/// Builds a strict TLS 1.2/1.3 `rustls::ClientConfig` backed by `webpki-roots`
/// plus optional caller-provided custom CA PEM certificates (never disabling
/// certificate or hostname verification).
pub(crate) fn build_tls_client_config(
    extra_ca_pem: Option<&[u8]>,
) -> Result<Arc<rustls::ClientConfig>, ReplayError> {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());

    if let Some(pem) = extra_ca_pem {
        let mut added = 0usize;
        for cert_res in CertificateDer::pem_slice_iter(pem) {
            let cert = cert_res
                .map_err(|e| ReplayError::Tls(format!("invalid extra CA PEM certificate: {e}")))?;
            roots
                .add(cert)
                .map_err(|e| ReplayError::Tls(format!("rejected extra CA certificate: {e}")))?;
            added += 1;
        }
        if added == 0 {
            return Err(ReplayError::Tls(
                "extra CA PEM contained no valid X.509 certificates".to_string(),
            ));
        }
    }

    let mut cfg = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(cfg))
}

pub(crate) async fn send_http1_request_with_tls(
    origin: &ParsedOrigin,
    method_str: &str,
    path_and_query: &str,
    headers: &BTreeMap<String, String>,
    body: Bytes,
    extra_ca_pem: Option<&[u8]>,
) -> Result<RawHttpResponse, ReplayError> {
    let method = Method::from_bytes(method_str.trim().as_bytes())?;
    let target_pq = origin.resolve_path_and_query(path_and_query);
    let uri: Uri =
        target_pq
            .parse()
            .map_err(|e: http::uri::InvalidUri| ReplayError::InvalidUri {
                uri: target_pq.clone(),
                reason: e.to_string(),
            })?;

    let stream = tokio::time::timeout(
        HTTP_CONNECT_TIMEOUT,
        TcpStream::connect((origin.connect_host.as_str(), origin.port)),
    )
    .await
    .map_err(|_| ReplayError::Upstream {
        target: origin.raw.clone(),
        reason: format!(
            "connect timed out after {}s",
            HTTP_CONNECT_TIMEOUT.as_secs()
        ),
    })?
    .map_err(|e| ReplayError::Upstream {
        target: origin.raw.clone(),
        reason: e.to_string(),
    })?;
    let _ = stream.set_nodelay(true);

    if origin.use_tls {
        let tls_cfg = build_tls_client_config(extra_ca_pem)?;
        let server_name = ServerName::try_from(origin.connect_host.clone()).map_err(|e| {
            ReplayError::Tls(format!(
                "invalid TLS SNI server name `{}`: {e}",
                origin.connect_host
            ))
        })?;
        let connector = TlsConnector::from(tls_cfg);
        let tls_stream =
            tokio::time::timeout(HTTP_CONNECT_TIMEOUT, connector.connect(server_name, stream))
                .await
                .map_err(|_| ReplayError::Upstream {
                    target: origin.raw.clone(),
                    reason: format!(
                        "TLS handshake timed out after {}s",
                        HTTP_CONNECT_TIMEOUT.as_secs()
                    ),
                })?
                .map_err(|e| {
                    ReplayError::Tls(format!("TLS handshake with `{}` failed: {e}", origin.raw))
                })?;

        execute_http1_over_io(TokioIo::new(tls_stream), origin, method, uri, headers, body).await
    } else {
        execute_http1_over_io(TokioIo::new(stream), origin, method, uri, headers, body).await
    }
}

async fn execute_http1_over_io<IO>(
    io: IO,
    origin: &ParsedOrigin,
    method: Method,
    uri: Uri,
    headers: &BTreeMap<String, String>,
    body: Bytes,
) -> Result<RawHttpResponse, ReplayError>
where
    IO: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let (mut sender, conn) = tokio::time::timeout(
        HTTP_CONNECT_TIMEOUT,
        hyper::client::conn::http1::handshake(io),
    )
    .await
    .map_err(|_| ReplayError::Upstream {
        target: origin.raw.clone(),
        reason: format!(
            "HTTP/1.1 handshake timed out after {}s",
            HTTP_CONNECT_TIMEOUT.as_secs()
        ),
    })?
    .map_err(|e| ReplayError::Upstream {
        target: origin.raw.clone(),
        reason: e.to_string(),
    })?;

    tokio::spawn(async move {
        let _ = conn.await;
    });

    let mut req_builder = Request::builder().method(method).uri(uri);
    if let Some(hdr_map) = req_builder.headers_mut() {
        append_btree_headers_to_map(headers, hdr_map, true)?;
        hdr_map.insert(HOST, HeaderValue::from_str(&origin.authority)?);
        hdr_map.insert(CONNECTION, HeaderValue::from_static("close"));
    }

    let req = req_builder.body(Full::new(body))?;
    let (status, resp_headers, raw_headers, resp_body) =
        tokio::time::timeout(HTTP_READ_TIMEOUT, async {
            let resp = sender
                .send_request(req)
                .await
                .map_err(|e| ReplayError::Upstream {
                    target: origin.raw.clone(),
                    reason: e.to_string(),
                })?;

            let status = resp.status().as_u16();
            let raw_headers = header_map_to_pairs(resp.headers());
            let resp_headers = header_map_to_btree(resp.headers());
            let resp_body = Limited::new(resp.into_body(), MAX_HTTP_BODY_BYTES)
                .collect()
                .await
                .map_err(|e| {
                    if e.downcast_ref::<LengthLimitError>().is_some() {
                        ReplayError::Upstream {
                            target: origin.raw.clone(),
                            reason: format!(
                                "upstream response body exceeded {MAX_HTTP_BODY_BYTES} bytes"
                            ),
                        }
                    } else {
                        ReplayError::Upstream {
                            target: origin.raw.clone(),
                            reason: e.to_string(),
                        }
                    }
                })?
                .to_bytes();

            Ok::<_, ReplayError>((status, resp_headers, raw_headers, resp_body))
        })
        .await
        .map_err(|_| ReplayError::Upstream {
            target: origin.raw.clone(),
            reason: format!(
                "upstream read timed out after {}s",
                HTTP_READ_TIMEOUT.as_secs()
            ),
        })??;

    Ok(RawHttpResponse {
        status,
        headers: resp_headers,
        raw_headers,
        body: resp_body,
    })
}

pub(crate) fn header_map_to_pairs(map: &HeaderMap) -> Vec<(String, String)> {
    map.iter()
        .filter_map(|(name, value)| {
            let key = name.as_str().to_ascii_lowercase();
            if key == INTERNAL_BODY_BASE64_HEADER {
                return None;
            }
            Some((key, String::from_utf8_lossy(value.as_bytes()).into_owned()))
        })
        .collect()
}

pub(crate) fn header_map_to_btree(map: &HeaderMap) -> BTreeMap<String, String> {
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    for (name, value) in map {
        let key = name.as_str().to_ascii_lowercase();
        if key == INTERNAL_BODY_BASE64_HEADER {
            continue;
        }
        let val = String::from_utf8_lossy(value.as_bytes()).into_owned();
        if let Some(existing) = out.get_mut(&key) {
            // `Set-Cookie` values contain commas inside `Expires=` dates, so joining
            // them with `, ` corrupts the header; delimit distinct Set-Cookie values
            // with `\n` (which can never appear inside a valid HTTP header value).
            let sep = if key == "cookie" {
                "; "
            } else if key == "set-cookie" {
                "\n"
            } else {
                ", "
            };
            existing.push_str(sep);
            existing.push_str(&val);
        } else {
            out.insert(key, val);
        }
    }
    out
}

pub(crate) fn extract_connection_nominated_from_btree(
    headers: &BTreeMap<String, String>,
) -> HashSet<String> {
    let mut nominated = HashSet::new();
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("connection") {
            for token in v.split(',') {
                let t = token.trim().to_ascii_lowercase();
                if !t.is_empty() {
                    nominated.insert(t);
                }
            }
        }
    }
    nominated
}

pub(crate) fn extract_connection_nominated_from_pairs(
    pairs: &[(String, String)],
) -> HashSet<String> {
    let mut nominated = HashSet::new();
    for (k, v) in pairs {
        if k.eq_ignore_ascii_case("connection") {
            for token in v.split(',') {
                let t = token.trim().to_ascii_lowercase();
                if !t.is_empty() {
                    nominated.insert(t);
                }
            }
        }
    }
    nominated
}

pub(crate) fn append_btree_headers_to_map(
    headers: &BTreeMap<String, String>,
    hdr_map: &mut HeaderMap,
    skip_host: bool,
) -> Result<(), ReplayError> {
    let nominated = extract_connection_nominated_from_btree(headers);
    for (name, val) in headers {
        let lower = name.to_ascii_lowercase();
        if is_hop_by_hop_or_framing(&lower)
            || nominated.contains(&lower)
            || (skip_host && lower == "host")
        {
            continue;
        }
        let hdr_name = HeaderName::from_bytes(lower.as_bytes())?;
        if lower == "set-cookie" && val.contains('\n') {
            for part in val.split('\n') {
                if !part.is_empty() {
                    let hdr_val = HeaderValue::from_str(part)?;
                    hdr_map.append(hdr_name.clone(), hdr_val);
                }
            }
        } else {
            let hdr_val = HeaderValue::from_str(val)?;
            hdr_map.append(hdr_name, hdr_val);
        }
    }
    Ok(())
}

pub(crate) fn is_hop_by_hop_or_framing(lower_name: &str) -> bool {
    lower_name == INTERNAL_BODY_BASE64_HEADER
        || matches!(
            lower_name,
            "connection"
                | "keep-alive"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "proxy-connection"
                | "transfer-encoding"
                | "te"
                | "trailers"
                | "upgrade"
                | "content-length"
        )
}
