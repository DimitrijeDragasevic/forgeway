#![forbid(unsafe_code)]
//! Live Read-Only Multi-Cloud (AWS SigV4, GCP Cloud Asset/Compute, Azure Resource Graph)
//! and Kubernetes Discovery Clients (`product-plan.md §3.4, §5`).

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::str::FromStr;

use chrono::Utc;
use hmac::{Hmac, Mac};
use http::StatusCode;
use mf_protocol::sha256_hex;
use regex::Regex;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::Sha256;

use crate::drift::{parse_cloud_inventory_json, CloudResourceSnapshot};
use crate::oci_registry::build_rustls_client;
use crate::DriftError;

type HmacSha256 = Hmac<Sha256>;

/// Maximum discovery API response body size (`16 MiB`).
const MAX_DISCOVERY_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Maximum error response body snippet retained in diagnostics (`4 KiB`).
const MAX_ERROR_SNIPPET_BYTES: usize = 4 * 1024;

/// Maximum pagination iterations permitted per discovery API call.
pub const MAX_DISCOVERY_PAGES: usize = 50;

// ===========================================================================
// 1. RFC-Compliant AWS Signature Version 4 (`AWS4-HMAC-SHA256`) Signer
// ===========================================================================

/// Short-lived or static IAM credentials used by [`sign_aws_sigv4_headers`] and [`AwsLiveDiscoveryClient`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwsCredentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    #[serde(default)]
    pub session_token: Option<String>,
}

impl std::fmt::Debug for AwsCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsCredentials")
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"[REDACTED]")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl AwsCredentials {
    pub fn new(
        access_key_id: impl Into<String>,
        secret_access_key: impl Into<String>,
        session_token: Option<String>,
    ) -> Self {
        Self {
            access_key_id: access_key_id.into(),
            secret_access_key: secret_access_key.into(),
            session_token,
        }
    }
}

/// Computes RFC-compliant AWS Signature Version 4 (`AWS4-HMAC-SHA256`) request headers,
/// returning a lowercase-keyed header map containing `host`, `x-amz-date`,
/// `x-amz-content-sha256`, optional `x-amz-security-token`, and `authorization`.
///
/// `amz_date` must be formatted as ISO-8601 basic UTC `YYYYMMDDTHHMMSSZ` (e.g. `"20130524T000000Z"`).
#[allow(clippy::too_many_arguments)]
pub fn sign_aws_sigv4_headers(
    method: &str,
    uri: &str,
    headers: &BTreeMap<String, String>,
    payload: &[u8],
    credentials: &AwsCredentials,
    region: &str,
    service: &str,
    amz_date: &str,
) -> Result<BTreeMap<String, String>, DriftError> {
    validate_amz_date(amz_date)?;
    if credentials.access_key_id.trim().is_empty() || credentials.secret_access_key.is_empty() {
        return Err(DriftError::LiveDiscovery(
            "AWS SigV4 credentials must have non-empty access_key_id and secret_access_key"
                .to_string(),
        ));
    }
    if region.trim().is_empty() || service.trim().is_empty() {
        return Err(DriftError::LiveDiscovery(
            "AWS SigV4 region and service must not be empty".to_string(),
        ));
    }

    let (parsed_host, raw_path, raw_query) = split_aws_uri(uri)?;

    let mut canonical_map: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in headers {
        let lower = k.trim().to_ascii_lowercase();
        if !lower.is_empty() {
            canonical_map.insert(lower, trim_sigv4_header_value(v));
        }
    }

    if !canonical_map.contains_key("host") {
        let host = parsed_host.ok_or_else(|| {
            DriftError::LiveDiscovery(
                "AWS SigV4 requires a `Host` header or an absolute URI with authority".to_string(),
            )
        })?;
        canonical_map.insert("host".to_string(), host);
    }

    let payload_hash = sha256_hex(payload);
    canonical_map.insert("x-amz-date".to_string(), amz_date.to_string());
    canonical_map.insert("x-amz-content-sha256".to_string(), payload_hash.clone());

    if let Some(ref token) = credentials.session_token {
        let trimmed_tok = token.trim();
        if !trimmed_tok.is_empty() {
            canonical_map.insert("x-amz-security-token".to_string(), trimmed_tok.to_string());
        }
    }

    let canonical_uri = canonicalize_sigv4_path(&raw_path);
    let canonical_query = canonicalize_sigv4_query(&raw_query);

    let mut canonical_headers = String::new();
    let mut signed_header_names = Vec::with_capacity(canonical_map.len());
    for (name, val) in &canonical_map {
        canonical_headers.push_str(name);
        canonical_headers.push(':');
        canonical_headers.push_str(val);
        canonical_headers.push('\n');
        signed_header_names.push(name.as_str());
    }
    let signed_headers = signed_header_names.join(";");

    let method_upper = method.trim().to_ascii_uppercase();
    let canonical_request = format!(
        "{method_upper}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
    );
    let canonical_request_hash = sha256_hex(canonical_request.as_bytes());

    let date_stamp = &amz_date[..8];
    let credential_scope = format!("{date_stamp}/{region}/{service}/aws4_request");
    let string_to_sign =
        format!("AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{canonical_request_hash}");

    let signing_key =
        derive_aws_sigv4_signing_key(&credentials.secret_access_key, date_stamp, region, service)?;
    let signature_bytes = hmac_sha256(&signing_key, string_to_sign.as_bytes())?;
    let signature_hex = hex::encode(signature_bytes);

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature_hex}",
        credentials.access_key_id
    );
    canonical_map.insert("authorization".to_string(), authorization);

    Ok(canonical_map)
}

fn derive_aws_sigv4_signing_key(
    secret_access_key: &str,
    date_stamp: &str,
    region: &str,
    service: &str,
) -> Result<Vec<u8>, DriftError> {
    let secret = format!("AWS4{secret_access_key}");
    let k_date = hmac_sha256(secret.as_bytes(), date_stamp.as_bytes())?;
    let k_region = hmac_sha256(&k_date, region.as_bytes())?;
    let k_service = hmac_sha256(&k_region, service.as_bytes())?;
    hmac_sha256(&k_service, b"aws4_request")
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> Result<Vec<u8>, DriftError> {
    let mut mac = HmacSha256::new_from_slice(key)
        .map_err(|e| DriftError::LiveDiscovery(format!("HMAC-SHA256 key error: {e}")))?;
    mac.update(msg);
    Ok(mac.finalize().into_bytes().to_vec())
}

fn validate_amz_date(amz_date: &str) -> Result<(), DriftError> {
    let bytes = amz_date.as_bytes();
    let valid = bytes.len() == 16
        && bytes[8] == b'T'
        && bytes[15] == b'Z'
        && bytes[..8].iter().all(u8::is_ascii_digit)
        && bytes[9..15].iter().all(u8::is_ascii_digit);
    if !valid {
        return Err(DriftError::LiveDiscovery(format!(
            "invalid x-amz-date `{amz_date}` (expected `YYYYMMDDTHHMMSSZ`)"
        )));
    }
    Ok(())
}

fn split_aws_uri(uri: &str) -> Result<(Option<String>, String, String), DriftError> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return Err(DriftError::LiveDiscovery(
            "AWS request URI must not be empty".to_string(),
        ));
    }

    if let Some(after_scheme) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
    {
        let end_authority = after_scheme.find(['/', '?']).unwrap_or(after_scheme.len());
        let host = &after_scheme[..end_authority];
        if host.is_empty() {
            return Err(DriftError::LiveDiscovery(format!(
                "missing host authority in URI `{uri}`"
            )));
        }
        let rest = &after_scheme[end_authority..];
        let (path, query) = split_path_and_query(rest);
        Ok((Some(host.to_ascii_lowercase()), path, query))
    } else {
        let (path, query) = split_path_and_query(trimmed);
        Ok((None, path, query))
    }
}

fn split_path_and_query(raw: &str) -> (String, String) {
    match raw.split_once('?') {
        Some((p, q)) => (
            if p.is_empty() {
                "/".to_string()
            } else {
                p.to_string()
            },
            q.to_string(),
        ),
        None => (
            if raw.is_empty() {
                "/".to_string()
            } else {
                raw.to_string()
            },
            String::new(),
        ),
    }
}

fn canonicalize_sigv4_path(path: &str) -> String {
    if path.is_empty() || path == "/" {
        return "/".to_string();
    }
    let trailing_slash = path.ends_with('/');
    let mut encoded_segments = Vec::new();
    for seg in path.split('/') {
        if seg.is_empty() {
            continue;
        }
        let decoded = percent_decode_bytes(seg);
        encoded_segments.push(aws_uri_encode_bytes(&decoded, true));
    }
    let mut out = format!("/{}", encoded_segments.join("/"));
    if trailing_slash && out != "/" {
        out.push('/');
    }
    out
}

fn canonicalize_sigv4_query(query: &str) -> String {
    if query.is_empty() {
        return String::new();
    }
    let mut pairs: Vec<(String, String)> = Vec::new();
    for part in query.split('&') {
        if part.is_empty() {
            continue;
        }
        let (raw_k, raw_v) = match part.split_once('=') {
            Some((k, v)) => (k, v),
            None => (part, ""),
        };
        let dec_k = percent_decode_bytes(raw_k);
        let dec_v = percent_decode_bytes(raw_v);
        pairs.push((
            aws_uri_encode_bytes(&dec_k, true),
            aws_uri_encode_bytes(&dec_v, true),
        ));
    }
    pairs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    pairs
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

fn aws_uri_encode_bytes(bytes: &[u8], encode_slash: bool) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if unreserved || (!encode_slash && b == b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode_bytes(raw: &str) -> Vec<u8> {
    let b = raw.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(b[i + 1]), hex_nibble(b[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn trim_sigv4_header_value(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut out = String::with_capacity(trimmed.len());
    let mut prev_space = false;
    for ch in trimmed.chars() {
        if ch == ' ' || ch == '\t' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out
}

// ===========================================================================
// 2. AWS Read-Only Live Discovery Client (EC2, S3, Lambda, CloudFront, ECR, IAM, CFN, ACM, SQS)
// ===========================================================================

/// Read-only AWS live discovery client signing HTTPS requests with [`sign_aws_sigv4_headers`].
#[derive(Clone)]
pub struct AwsLiveDiscoveryClient {
    http: reqwest::Client,
    root_certs_pem: Vec<Vec<u8>>,
    credentials: AwsCredentials,
    region: String,
    ec2_endpoint: String,
    s3_endpoint: String,
    lambda_endpoint: Option<String>,
    cloudfront_endpoint: Option<String>,
    ecr_endpoint: Option<String>,
    iam_endpoint: Option<String>,
    cloudformation_endpoint: Option<String>,
    acm_endpoint: Option<String>,
    sqs_endpoint: Option<String>,
}

impl std::fmt::Debug for AwsLiveDiscoveryClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsLiveDiscoveryClient")
            .field("region", &self.region)
            .field("ec2_endpoint", &self.ec2_endpoint)
            .field("s3_endpoint", &self.s3_endpoint)
            .field("lambda_endpoint", &self.lambda_endpoint)
            .field("cloudfront_endpoint", &self.cloudfront_endpoint)
            .field("ecr_endpoint", &self.ecr_endpoint)
            .field("iam_endpoint", &self.iam_endpoint)
            .field("cloudformation_endpoint", &self.cloudformation_endpoint)
            .field("acm_endpoint", &self.acm_endpoint)
            .field("sqs_endpoint", &self.sqs_endpoint)
            .finish_non_exhaustive()
    }
}

impl AwsLiveDiscoveryClient {
    pub fn new(credentials: AwsCredentials, region: impl Into<String>) -> Self {
        let region = region.into();
        let ec2_endpoint = format!("https://ec2.{region}.amazonaws.com");
        let s3_endpoint = format!("https://s3.{region}.amazonaws.com");
        let lambda_endpoint = Some(format!("https://lambda.{region}.amazonaws.com"));
        let cloudfront_endpoint = Some("https://cloudfront.amazonaws.com".to_string());
        let ecr_endpoint = Some(format!("https://api.ecr.{region}.amazonaws.com"));
        let iam_endpoint = Some("https://iam.amazonaws.com".to_string());
        let cloudformation_endpoint =
            Some(format!("https://cloudformation.{region}.amazonaws.com"));
        let acm_endpoint = Some("https://acm.us-east-1.amazonaws.com".to_string());
        let sqs_endpoint = Some(format!("https://sqs.{region}.amazonaws.com"));
        Self {
            http: build_rustls_client(&[]).expect("default rustls client"),
            root_certs_pem: Vec::new(),
            credentials,
            region,
            ec2_endpoint,
            s3_endpoint,
            lambda_endpoint,
            cloudfront_endpoint,
            ecr_endpoint,
            iam_endpoint,
            cloudformation_endpoint,
            acm_endpoint,
            sqs_endpoint,
        }
    }

    /// Configures custom EC2 and S3 endpoints (e.g. for local mock/emulator testing) and
    /// clears unconfigured optional serverless endpoints unless explicitly enabled via
    /// `with_*_endpoint` or `with_serverless_endpoints`.
    pub fn with_endpoints(
        mut self,
        ec2_endpoint: impl Into<String>,
        s3_endpoint: impl Into<String>,
    ) -> Self {
        self.ec2_endpoint = ec2_endpoint.into().trim_end_matches('/').to_string();
        self.s3_endpoint = s3_endpoint.into().trim_end_matches('/').to_string();
        self.lambda_endpoint = None;
        self.cloudfront_endpoint = None;
        self.ecr_endpoint = None;
        self.iam_endpoint = None;
        self.cloudformation_endpoint = None;
        self.acm_endpoint = None;
        self.sqs_endpoint = None;
        self
    }

    pub fn with_lambda_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.lambda_endpoint = Some(endpoint.into().trim_end_matches('/').to_string());
        self
    }

    pub fn with_cloudfront_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.cloudfront_endpoint = Some(endpoint.into().trim_end_matches('/').to_string());
        self
    }

    pub fn with_ecr_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.ecr_endpoint = Some(endpoint.into().trim_end_matches('/').to_string());
        self
    }

    pub fn with_iam_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.iam_endpoint = Some(endpoint.into().trim_end_matches('/').to_string());
        self
    }

    pub fn with_cloudformation_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.cloudformation_endpoint = Some(endpoint.into().trim_end_matches('/').to_string());
        self
    }

    pub fn with_acm_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.acm_endpoint = Some(endpoint.into().trim_end_matches('/').to_string());
        self
    }

    pub fn with_sqs_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.sqs_endpoint = Some(endpoint.into().trim_end_matches('/').to_string());
        self
    }

    /// Configures all optional AWS serverless discovery endpoints at once.
    #[allow(clippy::too_many_arguments)]
    pub fn with_serverless_endpoints(
        self,
        lambda_endpoint: impl Into<String>,
        cloudfront_endpoint: impl Into<String>,
        ecr_endpoint: impl Into<String>,
        iam_endpoint: impl Into<String>,
        cloudformation_endpoint: impl Into<String>,
        acm_endpoint: impl Into<String>,
        sqs_endpoint: impl Into<String>,
    ) -> Self {
        self.with_lambda_endpoint(lambda_endpoint)
            .with_cloudfront_endpoint(cloudfront_endpoint)
            .with_ecr_endpoint(ecr_endpoint)
            .with_iam_endpoint(iam_endpoint)
            .with_cloudformation_endpoint(cloudformation_endpoint)
            .with_acm_endpoint(acm_endpoint)
            .with_sqs_endpoint(sqs_endpoint)
    }

    pub fn with_root_certificate_pem(mut self, pem: &[u8]) -> Result<Self, DriftError> {
        self.root_certs_pem.push(pem.to_vec());
        self.http = build_rustls_client(&self.root_certs_pem)?;
        Ok(self)
    }

    /// Queries EC2, S3, and all configured AWS Serverless services (Lambda + Function URLs,
    /// CloudFront, ECR, IAM Roles + OIDC Providers, CloudFormation, ACM, SQS) over SigV4 HTTPS.
    ///
    /// Non-core optional service calls gracefully skip on HTTP 403/404/405/501 (e.g., scoped IAM
    /// roles or partial local emulators). Fails closed if EVERY discovery call fails.
    pub async fn discover_all(&self) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        let mut all = Vec::new();
        let mut succeeded_calls = 0usize;
        let mut first_error: Option<DriftError> = None;

        // Core calls: EC2 VPCs, EC2 Instances, S3 Buckets
        let core_results = [
            self.discover_ec2_vpcs().await,
            self.discover_ec2_instances().await,
            self.discover_s3_buckets().await,
        ];
        for res in core_results {
            match res {
                Ok(snaps) => {
                    succeeded_calls += 1;
                    all.extend(snaps);
                }
                Err(err) => {
                    if !is_skippable_optional_discovery_error(&err) {
                        // Non-auth/non-404 hard error on core discovery still records error,
                        // and fails immediately if no serverless endpoints are configured.
                        let has_optional = self.lambda_endpoint.is_some()
                            || self.cloudfront_endpoint.is_some()
                            || self.ecr_endpoint.is_some()
                            || self.iam_endpoint.is_some()
                            || self.cloudformation_endpoint.is_some()
                            || self.acm_endpoint.is_some()
                            || self.sqs_endpoint.is_some();
                        if !has_optional {
                            return Err(err);
                        }
                    }
                    if first_error.is_none() {
                        first_error = Some(err);
                    }
                }
            }
        }

        // Optional serverless & account-level calls
        if self.lambda_endpoint.is_some() {
            record_optional_result(
                self.discover_lambda_functions().await,
                &mut all,
                &mut succeeded_calls,
                &mut first_error,
            );
        }
        if self.cloudfront_endpoint.is_some() {
            record_optional_result(
                self.discover_cloudfront_distributions().await,
                &mut all,
                &mut succeeded_calls,
                &mut first_error,
            );
        }
        if self.ecr_endpoint.is_some() {
            record_optional_result(
                self.discover_ecr_repositories().await,
                &mut all,
                &mut succeeded_calls,
                &mut first_error,
            );
        }
        if self.iam_endpoint.is_some() {
            record_optional_result(
                self.discover_iam_roles().await,
                &mut all,
                &mut succeeded_calls,
                &mut first_error,
            );
            record_optional_result(
                self.discover_iam_oidc_providers().await,
                &mut all,
                &mut succeeded_calls,
                &mut first_error,
            );
        }
        if self.cloudformation_endpoint.is_some() {
            record_optional_result(
                self.discover_cloudformation_stacks().await,
                &mut all,
                &mut succeeded_calls,
                &mut first_error,
            );
        }
        if self.acm_endpoint.is_some() {
            record_optional_result(
                self.discover_acm_certificates().await,
                &mut all,
                &mut succeeded_calls,
                &mut first_error,
            );
        }
        if self.sqs_endpoint.is_some() {
            record_optional_result(
                self.discover_sqs_queues().await,
                &mut all,
                &mut succeeded_calls,
                &mut first_error,
            );
        }

        // Fail closed when ALL discovery calls failed.
        if succeeded_calls == 0 {
            return Err(first_error.unwrap_or_else(|| {
                DriftError::LiveDiscovery("all AWS discovery calls failed".to_string())
            }));
        }

        Ok(all)
    }

    pub async fn discover_ec2_vpcs(&self) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        validate_discovery_endpoint(&self.ec2_endpoint)?;
        let mut all = Vec::new();
        let mut next_token: Option<String> = None;

        for page in 0..MAX_DISCOVERY_PAGES {
            let url = match &next_token {
                Some(tok) => format!(
                    "{}/?Action=DescribeVpcs&Version=2016-11-15&NextToken={}",
                    self.ec2_endpoint,
                    aws_uri_encode_bytes(tok.as_bytes(), true)
                ),
                None => format!(
                    "{}/?Action=DescribeVpcs&Version=2016-11-15",
                    self.ec2_endpoint
                ),
            };
            let body = self.signed_get(&url, "ec2").await?;
            all.extend(parse_aws_ec2_vpcs_response(&body)?);
            next_token = extract_aws_next_token(&body);
            if next_token.is_none() {
                return Ok(all);
            }
            if page + 1 == MAX_DISCOVERY_PAGES {
                return Err(DriftError::LiveDiscovery(format!(
                    "AWS DescribeVpcs pagination exceeded maximum of {MAX_DISCOVERY_PAGES} pages"
                )));
            }
        }
        Ok(all)
    }

    pub async fn discover_ec2_instances(&self) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        validate_discovery_endpoint(&self.ec2_endpoint)?;
        let mut all = Vec::new();
        let mut next_token: Option<String> = None;

        for page in 0..MAX_DISCOVERY_PAGES {
            let url = match &next_token {
                Some(tok) => format!(
                    "{}/?Action=DescribeInstances&Version=2016-11-15&NextToken={}",
                    self.ec2_endpoint,
                    aws_uri_encode_bytes(tok.as_bytes(), true)
                ),
                None => format!(
                    "{}/?Action=DescribeInstances&Version=2016-11-15",
                    self.ec2_endpoint
                ),
            };
            let body = self.signed_get(&url, "ec2").await?;
            all.extend(parse_aws_ec2_instances_response(&body)?);
            next_token = extract_aws_next_token(&body);
            if next_token.is_none() {
                return Ok(all);
            }
            if page + 1 == MAX_DISCOVERY_PAGES {
                return Err(DriftError::LiveDiscovery(format!(
                    "AWS DescribeInstances pagination exceeded maximum of {MAX_DISCOVERY_PAGES} pages"
                )));
            }
        }
        Ok(all)
    }

    pub async fn discover_s3_buckets(&self) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        validate_discovery_endpoint(&self.s3_endpoint)?;
        let url = format!("{}/", self.s3_endpoint);
        let body = self.signed_get(&url, "s3").await?;
        parse_aws_s3_buckets_response(&body)
    }

    /// Queries Lambda `GET /2015-03-31/functions` and probes `GET /2021-10-31/functions/{name}/url`
    /// for each discovered function.
    pub async fn discover_lambda_functions(
        &self,
    ) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        let Some(endpoint) = self.lambda_endpoint.as_deref() else {
            return Ok(Vec::new());
        };
        validate_discovery_endpoint(endpoint)?;
        let mut all = Vec::new();
        let mut function_names = Vec::new();
        let mut marker: Option<String> = None;

        for page in 0..MAX_DISCOVERY_PAGES {
            let url = match &marker {
                Some(tok) => format!(
                    "{endpoint}/2015-03-31/functions?Marker={}",
                    aws_uri_encode_bytes(tok.as_bytes(), true)
                ),
                None => format!("{endpoint}/2015-03-31/functions"),
            };
            let body = self.signed_get(&url, "lambda").await?;
            let (snaps, next_marker) = parse_aws_lambda_functions_response(&body)?;
            for snap in &snaps {
                function_names.push(snap.resource_id.clone());
            }
            all.extend(snaps);
            marker = next_marker;
            if marker.is_none() {
                break;
            }
            if page + 1 == MAX_DISCOVERY_PAGES {
                return Err(DriftError::LiveDiscovery(format!(
                    "AWS Lambda ListFunctions pagination exceeded maximum of {MAX_DISCOVERY_PAGES} pages"
                )));
            }
        }

        for fn_name in function_names {
            let encoded = aws_uri_encode_bytes(fn_name.as_bytes(), true);
            let url = format!("{endpoint}/2021-10-31/functions/{encoded}/url");
            if let Some(body) = self
                .signed_get_optional_404(&url, "lambda", &self.region)
                .await?
            {
                if let Some(url_snap) = parse_aws_lambda_function_url_response(&fn_name, &body)? {
                    all.push(url_snap);
                }
            }
        }

        Ok(all)
    }

    /// Queries CloudFront `GET /2020-05-31/distribution` (always signed for region `us-east-1`).
    pub async fn discover_cloudfront_distributions(
        &self,
    ) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        let Some(endpoint) = self.cloudfront_endpoint.as_deref() else {
            return Ok(Vec::new());
        };
        validate_discovery_endpoint(endpoint)?;
        let mut all = Vec::new();
        let mut marker: Option<String> = None;

        for page in 0..MAX_DISCOVERY_PAGES {
            let url = match &marker {
                Some(tok) => format!(
                    "{endpoint}/2020-05-31/distribution?Marker={}",
                    aws_uri_encode_bytes(tok.as_bytes(), true)
                ),
                None => format!("{endpoint}/2020-05-31/distribution"),
            };
            let body = self
                .signed_get_in_region(&url, "cloudfront", "us-east-1")
                .await?;
            let (snaps, next_marker) = parse_aws_cloudfront_distributions_response(&body)?;
            all.extend(snaps);
            marker = next_marker;
            if marker.is_none() {
                return Ok(all);
            }
            if page + 1 == MAX_DISCOVERY_PAGES {
                return Err(DriftError::LiveDiscovery(format!(
                    "AWS CloudFront ListDistributions pagination exceeded maximum of {MAX_DISCOVERY_PAGES} pages"
                )));
            }
        }
        Ok(all)
    }

    /// Queries ECR `POST /` with target `AmazonEC2ContainerRegistry_V20150921.DescribeRepositories`.
    pub async fn discover_ecr_repositories(
        &self,
    ) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        let Some(endpoint) = self.ecr_endpoint.as_deref() else {
            return Ok(Vec::new());
        };
        validate_discovery_endpoint(endpoint)?;
        let url = format!("{endpoint}/");
        let mut all = Vec::new();
        let mut next_token: Option<String> = None;

        for page in 0..MAX_DISCOVERY_PAGES {
            let payload = match &next_token {
                Some(tok) => serde_json::to_vec(&json!({ "nextToken": tok }))
                    .map_err(|e| DriftError::LiveDiscovery(e.to_string()))?,
                None => b"{}".to_vec(),
            };
            let body = self
                .signed_json_rpc_post(
                    &url,
                    "ecr",
                    &self.region,
                    "AmazonEC2ContainerRegistry_V20150921.DescribeRepositories",
                    &payload,
                )
                .await?;
            let (snaps, next_tok) = parse_aws_ecr_repositories_response(&body)?;
            all.extend(snaps);
            next_token = next_tok;
            if next_token.is_none() {
                return Ok(all);
            }
            if page + 1 == MAX_DISCOVERY_PAGES {
                return Err(DriftError::LiveDiscovery(format!(
                    "AWS ECR DescribeRepositories pagination exceeded maximum of {MAX_DISCOVERY_PAGES} pages"
                )));
            }
        }
        Ok(all)
    }

    /// Queries IAM `Action=ListRoles` (always signed for region `us-east-1`).
    pub async fn discover_iam_roles(&self) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        let Some(endpoint) = self.iam_endpoint.as_deref() else {
            return Ok(Vec::new());
        };
        validate_discovery_endpoint(endpoint)?;
        let mut all = Vec::new();
        let mut marker: Option<String> = None;

        for page in 0..MAX_DISCOVERY_PAGES {
            let url = match &marker {
                Some(tok) => format!(
                    "{endpoint}/?Action=ListRoles&Version=2010-05-08&Marker={}",
                    aws_uri_encode_bytes(tok.as_bytes(), true)
                ),
                None => format!("{endpoint}/?Action=ListRoles&Version=2010-05-08"),
            };
            let body = self.signed_get_in_region(&url, "iam", "us-east-1").await?;
            let (snaps, next_marker) = parse_aws_iam_roles_response(&body)?;
            all.extend(snaps);
            marker = next_marker;
            if marker.is_none() {
                return Ok(all);
            }
            if page + 1 == MAX_DISCOVERY_PAGES {
                return Err(DriftError::LiveDiscovery(format!(
                    "AWS IAM ListRoles pagination exceeded maximum of {MAX_DISCOVERY_PAGES} pages"
                )));
            }
        }
        Ok(all)
    }

    /// Queries IAM `Action=ListOpenIDConnectProviders` (always signed for region `us-east-1`).
    pub async fn discover_iam_oidc_providers(
        &self,
    ) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        let Some(endpoint) = self.iam_endpoint.as_deref() else {
            return Ok(Vec::new());
        };
        validate_discovery_endpoint(endpoint)?;
        let url = format!("{endpoint}/?Action=ListOpenIDConnectProviders&Version=2010-05-08");
        let body = self.signed_get_in_region(&url, "iam", "us-east-1").await?;
        parse_aws_iam_oidc_providers_response(&body)
    }

    /// Queries CloudFormation `Action=DescribeStacks`.
    pub async fn discover_cloudformation_stacks(
        &self,
    ) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        let Some(endpoint) = self.cloudformation_endpoint.as_deref() else {
            return Ok(Vec::new());
        };
        validate_discovery_endpoint(endpoint)?;
        let mut all = Vec::new();
        let mut next_token: Option<String> = None;

        for page in 0..MAX_DISCOVERY_PAGES {
            let url = match &next_token {
                Some(tok) => format!(
                    "{endpoint}/?Action=DescribeStacks&Version=2010-05-15&NextToken={}",
                    aws_uri_encode_bytes(tok.as_bytes(), true)
                ),
                None => format!("{endpoint}/?Action=DescribeStacks&Version=2010-05-15"),
            };
            let body = self.signed_get(&url, "cloudformation").await?;
            all.extend(parse_aws_cloudformation_stacks_response(&body)?);
            next_token = extract_aws_next_token(&body);
            if next_token.is_none() {
                return Ok(all);
            }
            if page + 1 == MAX_DISCOVERY_PAGES {
                return Err(DriftError::LiveDiscovery(format!(
                    "AWS CloudFormation DescribeStacks pagination exceeded maximum of {MAX_DISCOVERY_PAGES} pages"
                )));
            }
        }
        Ok(all)
    }

    /// Queries ACM `POST /` with target `CertificateManager.ListCertificates` (signed for `us-east-1`).
    pub async fn discover_acm_certificates(
        &self,
    ) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        let Some(endpoint) = self.acm_endpoint.as_deref() else {
            return Ok(Vec::new());
        };
        validate_discovery_endpoint(endpoint)?;
        let url = format!("{endpoint}/");
        let mut all = Vec::new();
        let mut next_token: Option<String> = None;

        for page in 0..MAX_DISCOVERY_PAGES {
            let payload = match &next_token {
                Some(tok) => serde_json::to_vec(&json!({ "NextToken": tok }))
                    .map_err(|e| DriftError::LiveDiscovery(e.to_string()))?,
                None => b"{}".to_vec(),
            };
            let body = self
                .signed_json_rpc_post(
                    &url,
                    "acm",
                    "us-east-1",
                    "CertificateManager.ListCertificates",
                    &payload,
                )
                .await?;
            let (snaps, next_tok) = parse_aws_acm_certificates_response(&body)?;
            all.extend(snaps);
            next_token = next_tok;
            if next_token.is_none() {
                return Ok(all);
            }
            if page + 1 == MAX_DISCOVERY_PAGES {
                return Err(DriftError::LiveDiscovery(format!(
                    "AWS ACM ListCertificates pagination exceeded maximum of {MAX_DISCOVERY_PAGES} pages"
                )));
            }
        }
        Ok(all)
    }

    /// Queries SQS `Action=ListQueues`.
    pub async fn discover_sqs_queues(&self) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        let Some(endpoint) = self.sqs_endpoint.as_deref() else {
            return Ok(Vec::new());
        };
        validate_discovery_endpoint(endpoint)?;
        let mut all = Vec::new();
        let mut next_token: Option<String> = None;

        for page in 0..MAX_DISCOVERY_PAGES {
            let url = match &next_token {
                Some(tok) => format!(
                    "{endpoint}/?Action=ListQueues&Version=2012-11-05&NextToken={}",
                    aws_uri_encode_bytes(tok.as_bytes(), true)
                ),
                None => format!("{endpoint}/?Action=ListQueues&Version=2012-11-05"),
            };
            let body = self.signed_get(&url, "sqs").await?;
            all.extend(parse_aws_sqs_queues_response(&body)?);
            next_token = extract_aws_next_token(&body);
            if next_token.is_none() {
                return Ok(all);
            }
            if page + 1 == MAX_DISCOVERY_PAGES {
                return Err(DriftError::LiveDiscovery(format!(
                    "AWS SQS ListQueues pagination exceeded maximum of {MAX_DISCOVERY_PAGES} pages"
                )));
            }
        }
        Ok(all)
    }

    async fn signed_get(&self, url: &str, service: &str) -> Result<String, DriftError> {
        self.signed_get_in_region(url, service, &self.region).await
    }

    async fn signed_get_in_region(
        &self,
        url: &str,
        service: &str,
        signing_region: &str,
    ) -> Result<String, DriftError> {
        validate_discovery_endpoint(url)?;
        let amz_date = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        let signed = sign_aws_sigv4_headers(
            "GET",
            url,
            &BTreeMap::new(),
            b"",
            &self.credentials,
            signing_region,
            service,
            &amz_date,
        )?;
        let header_map = btreemap_to_headermap(&signed)?;
        let resp = self
            .http
            .get(url)
            .headers(header_map)
            .send()
            .await
            .map_err(|e| DriftError::LiveDiscovery(format!("AWS GET `{url}` failed: {e}")))?;

        if resp.status() != StatusCode::OK {
            let status = resp.status();
            let err_body = read_error_snippet(resp).await;
            return Err(DriftError::LiveDiscovery(format!(
                "AWS `{service}` endpoint `{url}` returned HTTP {status}: {err_body}"
            )));
        }

        read_text_bounded(resp).await
    }

    async fn signed_get_optional_404(
        &self,
        url: &str,
        service: &str,
        signing_region: &str,
    ) -> Result<Option<String>, DriftError> {
        validate_discovery_endpoint(url)?;
        let amz_date = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        let signed = sign_aws_sigv4_headers(
            "GET",
            url,
            &BTreeMap::new(),
            b"",
            &self.credentials,
            signing_region,
            service,
            &amz_date,
        )?;
        let header_map = btreemap_to_headermap(&signed)?;
        let resp = self
            .http
            .get(url)
            .headers(header_map)
            .send()
            .await
            .map_err(|e| DriftError::LiveDiscovery(format!("AWS GET `{url}` failed: {e}")))?;

        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if resp.status() != StatusCode::OK {
            let status = resp.status();
            let err_body = read_error_snippet(resp).await;
            return Err(DriftError::LiveDiscovery(format!(
                "AWS `{service}` endpoint `{url}` returned HTTP {status}: {err_body}"
            )));
        }

        read_text_bounded(resp).await.map(Some)
    }

    async fn signed_json_rpc_post(
        &self,
        url: &str,
        service: &str,
        signing_region: &str,
        amz_target: &str,
        payload: &[u8],
    ) -> Result<String, DriftError> {
        validate_discovery_endpoint(url)?;
        let amz_date = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        let mut extra = BTreeMap::new();
        extra.insert(
            "content-type".to_string(),
            "application/x-amz-json-1.1".to_string(),
        );
        extra.insert("x-amz-target".to_string(), amz_target.to_string());

        let signed = sign_aws_sigv4_headers(
            "POST",
            url,
            &extra,
            payload,
            &self.credentials,
            signing_region,
            service,
            &amz_date,
        )?;
        let header_map = btreemap_to_headermap(&signed)?;
        let resp = self
            .http
            .post(url)
            .headers(header_map)
            .body(payload.to_vec())
            .send()
            .await
            .map_err(|e| DriftError::LiveDiscovery(format!("AWS POST `{url}` failed: {e}")))?;

        if resp.status() != StatusCode::OK {
            let status = resp.status();
            let err_body = read_error_snippet(resp).await;
            return Err(DriftError::LiveDiscovery(format!(
                "AWS `{service}` endpoint `{url}` returned HTTP {status}: {err_body}"
            )));
        }

        read_text_bounded(resp).await
    }
}

fn is_skippable_optional_discovery_error(err: &DriftError) -> bool {
    let msg = err.to_string();
    msg.contains("HTTP 403")
        || msg.contains("HTTP 404")
        || msg.contains("HTTP 405")
        || msg.contains("HTTP 501")
}

fn record_optional_result(
    res: Result<Vec<CloudResourceSnapshot>, DriftError>,
    all: &mut Vec<CloudResourceSnapshot>,
    succeeded_calls: &mut usize,
    first_error: &mut Option<DriftError>,
) {
    match res {
        Ok(snaps) => {
            *succeeded_calls += 1;
            all.extend(snaps);
        }
        Err(err) => {
            if first_error.is_none() {
                *first_error = Some(err);
            }
        }
    }
}

fn extract_aws_next_token(body: &str) -> Option<String> {
    let trimmed = body.trim();
    if trimmed.starts_with('{') {
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            return val
                .get("NextToken")
                .or_else(|| val.get("nextToken"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
        }
    }
    extract_xml_leaf(trimmed, "nextToken").or_else(|| extract_xml_leaf(trimmed, "NextToken"))
}

fn parse_aws_ec2_vpcs_response(body: &str) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
    let trimmed = body.trim();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        if let Ok(snaps) = parse_cloud_inventory_json(trimmed) {
            return Ok(snaps);
        }
        let val: Value = serde_json::from_str(trimmed)
            .map_err(|e| DriftError::InvalidInventoryJson(e.to_string()))?;
        if let Some(vpcs) = val.get("Vpcs").and_then(Value::as_array) {
            let mut out = Vec::with_capacity(vpcs.len());
            for v in vpcs {
                let id = v
                    .get("VpcId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| DriftError::InvalidInventoryJson("missing VpcId".to_string()))?;
                let mut attrs = BTreeMap::new();
                if let Some(cidr) = v.get("CidrBlock").and_then(Value::as_str) {
                    attrs.insert("cidr_block".to_string(), json!(cidr));
                }
                let mut suggested = Some(id.to_string());
                if let Some(tags) = extract_json_aws_tags(v.get("Tags")) {
                    if let Some(Value::String(n)) = tags.get("Name") {
                        suggested = Some(n.clone());
                    }
                    attrs.insert("tags".to_string(), Value::Object(tags));
                }
                out.push(CloudResourceSnapshot {
                    resource_type: "aws_vpc".to_string(),
                    resource_id: id.to_string(),
                    suggested_name: suggested,
                    attributes: attrs,
                });
            }
            return Ok(out);
        }
    }

    // Standard AWS EC2 XML `<DescribeVpcsResponse><vpcSet><item>...</item></vpcSet></DescribeVpcsResponse>`
    let vpc_set_scope = extract_first_xml_block(trimmed, "vpcSet").unwrap_or(trimmed);
    let mut out = Vec::new();
    for item_xml in extract_xml_blocks_matching(vpc_set_scope, "item") {
        let Some(vpc_id) = extract_xml_leaf(item_xml, "vpcId") else {
            continue;
        };
        let mut attrs = BTreeMap::new();
        if let Some(cidr) = extract_xml_leaf(item_xml, "cidrBlock") {
            attrs.insert("cidr_block".to_string(), json!(cidr));
        }
        let tags = extract_xml_tag_set(item_xml);
        let mut suggested_name = Some(vpc_id.clone());
        if !tags.is_empty() {
            if let Some(Value::String(name_val)) = tags.get("Name") {
                if !name_val.trim().is_empty() {
                    suggested_name = Some(name_val.clone());
                }
            }
            attrs.insert("tags".to_string(), Value::Object(tags));
        }
        out.push(CloudResourceSnapshot {
            resource_type: "aws_vpc".to_string(),
            resource_id: vpc_id,
            suggested_name,
            attributes: attrs,
        });
    }
    Ok(out)
}

fn parse_aws_ec2_instances_response(body: &str) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
    let trimmed = body.trim();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        if let Ok(snaps) = parse_cloud_inventory_json(trimmed) {
            return Ok(snaps);
        }
        let val: Value = serde_json::from_str(trimmed)
            .map_err(|e| DriftError::InvalidInventoryJson(e.to_string()))?;
        let mut out = Vec::new();
        if let Some(reservations) = val.get("Reservations").and_then(Value::as_array) {
            for res in reservations {
                if let Some(instances) = res.get("Instances").and_then(Value::as_array) {
                    for inst in instances {
                        let id =
                            inst.get("InstanceId")
                                .and_then(Value::as_str)
                                .ok_or_else(|| {
                                    DriftError::InvalidInventoryJson(
                                        "missing InstanceId".to_string(),
                                    )
                                })?;
                        let mut attrs = BTreeMap::new();
                        if let Some(it) = inst.get("InstanceType").and_then(Value::as_str) {
                            attrs.insert("instance_type".to_string(), json!(it));
                        }
                        if let Some(ami) = inst.get("ImageId").and_then(Value::as_str) {
                            attrs.insert("ami".to_string(), json!(ami));
                        }
                        if let Some(sub) = inst.get("SubnetId").and_then(Value::as_str) {
                            attrs.insert("subnet_id".to_string(), json!(sub));
                        }
                        let mut suggested = Some(id.to_string());
                        if let Some(tags) = extract_json_aws_tags(inst.get("Tags")) {
                            if let Some(Value::String(n)) = tags.get("Name") {
                                suggested = Some(n.clone());
                            }
                            attrs.insert("tags".to_string(), Value::Object(tags));
                        }
                        out.push(CloudResourceSnapshot {
                            resource_type: "aws_instance".to_string(),
                            resource_id: id.to_string(),
                            suggested_name: suggested,
                            attributes: attrs,
                        });
                    }
                }
            }
            return Ok(out);
        }
    }

    let mut out = Vec::new();
    for instances_set in extract_xml_blocks_matching(trimmed, "instancesSet") {
        for item_xml in extract_xml_blocks_matching(instances_set, "item") {
            let Some(instance_id) = extract_xml_leaf(item_xml, "instanceId") else {
                continue;
            };
            let mut attrs = BTreeMap::new();
            if let Some(instance_type) = extract_xml_leaf(item_xml, "instanceType") {
                attrs.insert("instance_type".to_string(), json!(instance_type));
            }
            if let Some(image_id) = extract_xml_leaf(item_xml, "imageId") {
                attrs.insert("ami".to_string(), json!(image_id));
            }
            if let Some(subnet_id) = extract_xml_leaf(item_xml, "subnetId") {
                attrs.insert("subnet_id".to_string(), json!(subnet_id));
            }
            let tags = extract_xml_tag_set(item_xml);
            let mut suggested_name = Some(instance_id.clone());
            if !tags.is_empty() {
                if let Some(Value::String(name_val)) = tags.get("Name") {
                    if !name_val.trim().is_empty() {
                        suggested_name = Some(name_val.clone());
                    }
                }
                attrs.insert("tags".to_string(), Value::Object(tags));
            }
            out.push(CloudResourceSnapshot {
                resource_type: "aws_instance".to_string(),
                resource_id: instance_id,
                suggested_name,
                attributes: attrs,
            });
        }
    }
    Ok(out)
}

fn parse_aws_s3_buckets_response(body: &str) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
    let trimmed = body.trim();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        if let Ok(snaps) = parse_cloud_inventory_json(trimmed) {
            return Ok(snaps);
        }
        let val: Value = serde_json::from_str(trimmed)
            .map_err(|e| DriftError::InvalidInventoryJson(e.to_string()))?;
        if let Some(buckets) = val.get("Buckets").and_then(Value::as_array) {
            let mut out = Vec::with_capacity(buckets.len());
            for b in buckets {
                let name = b.get("Name").and_then(Value::as_str).ok_or_else(|| {
                    DriftError::InvalidInventoryJson("missing Bucket Name".to_string())
                })?;
                out.push(CloudResourceSnapshot {
                    resource_type: "aws_s3_bucket".to_string(),
                    resource_id: name.to_string(),
                    suggested_name: Some(name.to_string()),
                    attributes: BTreeMap::from([("bucket".to_string(), json!(name))]),
                });
            }
            return Ok(out);
        }
    }

    let mut out = Vec::new();
    for bucket_xml in extract_xml_blocks_matching(trimmed, "Bucket") {
        let Some(name) = extract_xml_leaf(bucket_xml, "Name") else {
            continue;
        };
        out.push(CloudResourceSnapshot {
            resource_type: "aws_s3_bucket".to_string(),
            resource_id: name.clone(),
            suggested_name: Some(name.clone()),
            attributes: BTreeMap::from([("bucket".to_string(), json!(name))]),
        });
    }
    Ok(out)
}

fn parse_aws_lambda_functions_response(
    body: &str,
) -> Result<(Vec<CloudResourceSnapshot>, Option<String>), DriftError> {
    let val: Value = serde_json::from_str(body.trim())
        .map_err(|e| DriftError::InvalidInventoryJson(e.to_string()))?;
    let next_marker = val
        .get("NextMarker")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let mut out = Vec::new();
    if let Some(funcs) = val.get("Functions").and_then(Value::as_array) {
        for f in funcs {
            let Some(fn_name) = f
                .get("FunctionName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let mut attrs = BTreeMap::new();
            attrs.insert("function_name".to_string(), json!(fn_name));
            if let Some(pkg) = f.get("PackageType").and_then(Value::as_str) {
                attrs.insert("package_type".to_string(), json!(pkg));
            }
            if let Some(rt) = f.get("Runtime").and_then(Value::as_str) {
                attrs.insert("runtime".to_string(), json!(rt));
            }
            if let Some(mem) = f.get("MemorySize").and_then(Value::as_u64) {
                attrs.insert("memory_size".to_string(), json!(mem));
            }
            if let Some(timeout) = f.get("Timeout").and_then(Value::as_u64) {
                attrs.insert("timeout".to_string(), json!(timeout));
            }
            if let Some(role) = f.get("Role").and_then(Value::as_str) {
                attrs.insert("role".to_string(), json!(role));
            }
            if let Some(archs) = f.get("Architectures").and_then(Value::as_array) {
                let arch_strs: Vec<Value> = archs
                    .iter()
                    .filter_map(|a| a.as_str().map(|s| json!(s)))
                    .collect();
                if !arch_strs.is_empty() {
                    attrs.insert("architectures".to_string(), Value::Array(arch_strs));
                }
            }
            if let Some(arn) = f.get("FunctionArn").and_then(Value::as_str) {
                attrs.insert("function_arn".to_string(), json!(arn));
            }
            if let Some(lm) = f.get("LastModified").and_then(Value::as_str) {
                attrs.insert("last_modified".to_string(), json!(lm));
            }
            out.push(CloudResourceSnapshot {
                resource_type: "aws_lambda_function".to_string(),
                resource_id: fn_name.to_string(),
                suggested_name: Some(fn_name.to_string()),
                attributes: attrs,
            });
        }
    }
    Ok((out, next_marker))
}

fn parse_aws_lambda_function_url_response(
    fn_name: &str,
    body: &str,
) -> Result<Option<CloudResourceSnapshot>, DriftError> {
    let val: Value = serde_json::from_str(body.trim())
        .map_err(|e| DriftError::InvalidInventoryJson(e.to_string()))?;
    let Some(function_url) = val
        .get("FunctionUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let mut attrs = BTreeMap::new();
    attrs.insert("function_name".to_string(), json!(fn_name));
    if let Some(auth) = val.get("AuthType").and_then(Value::as_str) {
        attrs.insert("authorization_type".to_string(), json!(auth));
    }
    if let Some(mode) = val.get("InvokeMode").and_then(Value::as_str) {
        attrs.insert("invoke_mode".to_string(), json!(mode));
    }
    if let Some(arn) = val.get("FunctionArn").and_then(Value::as_str) {
        attrs.insert("function_arn".to_string(), json!(arn));
    }
    attrs.insert("function_url".to_string(), json!(function_url));

    Ok(Some(CloudResourceSnapshot {
        resource_type: "aws_lambda_function_url".to_string(),
        resource_id: fn_name.to_string(),
        suggested_name: Some(format!("{fn_name}_url")),
        attributes: attrs,
    }))
}

fn parse_aws_cloudfront_distributions_response(
    body: &str,
) -> Result<(Vec<CloudResourceSnapshot>, Option<String>), DriftError> {
    let trimmed = body.trim();
    if trimmed.starts_with('{') {
        let val: Value = serde_json::from_str(trimmed)
            .map_err(|e| DriftError::InvalidInventoryJson(e.to_string()))?;
        let dist_list = val.get("DistributionList").unwrap_or(&val);
        let is_truncated = dist_list
            .get("IsTruncated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let next_marker = if is_truncated {
            dist_list
                .get("NextMarker")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        } else {
            None
        };
        let mut out = Vec::new();
        if let Some(items) = dist_list.get("Items").and_then(Value::as_array) {
            for item in items {
                let Some(id) = item.get("Id").and_then(Value::as_str) else {
                    continue;
                };
                let mut attrs = BTreeMap::new();
                if let Some(enabled) = item.get("Enabled").and_then(Value::as_bool) {
                    attrs.insert("enabled".to_string(), json!(enabled));
                }
                if let Some(pc) = item.get("PriceClass").and_then(Value::as_str) {
                    attrs.insert("price_class".to_string(), json!(pc));
                }
                if let Some(hv) = item.get("HttpVersion").and_then(Value::as_str) {
                    attrs.insert("http_version".to_string(), json!(hv));
                }
                if let Some(dn) = item.get("DomainName").and_then(Value::as_str) {
                    attrs.insert("domain_name".to_string(), json!(dn));
                }
                if let Some(arn) = item.get("ARN").and_then(Value::as_str) {
                    attrs.insert("arn".to_string(), json!(arn));
                }
                if let Some(st) = item.get("Status").and_then(Value::as_str) {
                    attrs.insert("status".to_string(), json!(st));
                }
                let aliases: Vec<String> = item
                    .get("Aliases")
                    .and_then(|a| a.get("Items"))
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                let suggested = aliases.first().cloned().unwrap_or_else(|| id.to_string());
                if !aliases.is_empty() {
                    attrs.insert("aliases".to_string(), json!(aliases));
                }
                out.push(CloudResourceSnapshot {
                    resource_type: "aws_cloudfront_distribution".to_string(),
                    resource_id: id.to_string(),
                    suggested_name: Some(suggested),
                    attributes: attrs,
                });
            }
        }
        return Ok((out, next_marker));
    }

    // Standard CloudFront XML `<DistributionList><Items><DistributionSummary>...</DistributionSummary></Items></DistributionList>`
    let is_truncated =
        extract_xml_leaf(trimmed, "IsTruncated").is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let next_marker = if is_truncated {
        extract_xml_leaf(trimmed, "NextMarker")
    } else {
        None
    };
    let mut out = Vec::new();
    for summary_xml in extract_xml_blocks_matching(trimmed, "DistributionSummary") {
        let Some(id) = extract_xml_leaf(summary_xml, "Id") else {
            continue;
        };
        let mut attrs = BTreeMap::new();
        if let Some(enabled) = extract_xml_leaf(summary_xml, "Enabled") {
            attrs.insert(
                "enabled".to_string(),
                json!(enabled.eq_ignore_ascii_case("true")),
            );
        }
        if let Some(pc) = extract_xml_leaf(summary_xml, "PriceClass") {
            attrs.insert("price_class".to_string(), json!(pc));
        }
        if let Some(hv) = extract_xml_leaf(summary_xml, "HttpVersion") {
            attrs.insert("http_version".to_string(), json!(hv));
        }
        if let Some(dn) = extract_xml_leaf(summary_xml, "DomainName") {
            attrs.insert("domain_name".to_string(), json!(dn));
        }
        if let Some(arn) = extract_xml_leaf(summary_xml, "ARN") {
            attrs.insert("arn".to_string(), json!(arn));
        }
        if let Some(st) = extract_xml_leaf(summary_xml, "Status") {
            attrs.insert("status".to_string(), json!(st));
        }
        let aliases: Vec<String> = extract_first_xml_block(summary_xml, "Aliases")
            .map(|aliases_xml| {
                extract_xml_blocks_matching(aliases_xml, "CNAME")
                    .into_iter()
                    .map(|s| unescape_xml_entities(s.trim()))
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let suggested = aliases.first().cloned().unwrap_or_else(|| id.clone());
        if !aliases.is_empty() {
            attrs.insert("aliases".to_string(), json!(aliases));
        }
        out.push(CloudResourceSnapshot {
            resource_type: "aws_cloudfront_distribution".to_string(),
            resource_id: id,
            suggested_name: Some(suggested),
            attributes: attrs,
        });
    }
    Ok((out, next_marker))
}

fn parse_aws_ecr_repositories_response(
    body: &str,
) -> Result<(Vec<CloudResourceSnapshot>, Option<String>), DriftError> {
    let val: Value = serde_json::from_str(body.trim())
        .map_err(|e| DriftError::InvalidInventoryJson(e.to_string()))?;
    let next_token = val
        .get("nextToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let mut out = Vec::new();
    if let Some(repos) = val.get("repositories").and_then(Value::as_array) {
        for r in repos {
            let Some(name) = r
                .get("repositoryName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let mut attrs = BTreeMap::new();
            attrs.insert("name".to_string(), json!(name));
            if let Some(mutability) = r.get("imageTagMutability").and_then(Value::as_str) {
                attrs.insert("image_tag_mutability".to_string(), json!(mutability));
            }
            if let Some(arn) = r.get("repositoryArn").and_then(Value::as_str) {
                attrs.insert("arn".to_string(), json!(arn));
            }
            if let Some(uri) = r.get("repositoryUri").and_then(Value::as_str) {
                attrs.insert("repository_url".to_string(), json!(uri));
            }
            out.push(CloudResourceSnapshot {
                resource_type: "aws_ecr_repository".to_string(),
                resource_id: name.to_string(),
                suggested_name: Some(name.to_string()),
                attributes: attrs,
            });
        }
    }
    Ok((out, next_token))
}

fn parse_aws_iam_roles_response(
    body: &str,
) -> Result<(Vec<CloudResourceSnapshot>, Option<String>), DriftError> {
    let trimmed = body.trim();
    if trimmed.starts_with('{') {
        let val: Value = serde_json::from_str(trimmed)
            .map_err(|e| DriftError::InvalidInventoryJson(e.to_string()))?;
        let is_truncated = val
            .get("IsTruncated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let next_marker = if is_truncated {
            val.get("Marker")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        } else {
            None
        };
        let mut out = Vec::new();
        if let Some(roles) = val.get("Roles").and_then(Value::as_array) {
            for r in roles {
                let Some(name) = r.get("RoleName").and_then(Value::as_str) else {
                    continue;
                };
                let mut attrs = BTreeMap::new();
                attrs.insert("name".to_string(), json!(name));
                if let Some(path) = r.get("Path").and_then(Value::as_str) {
                    attrs.insert("path".to_string(), json!(path));
                }
                if let Some(arn) = r.get("Arn").and_then(Value::as_str) {
                    attrs.insert("arn".to_string(), json!(arn));
                }
                if let Some(cd) = r.get("CreateDate").and_then(Value::as_str) {
                    attrs.insert("creation_date".to_string(), json!(cd));
                }
                out.push(CloudResourceSnapshot {
                    resource_type: "aws_iam_role".to_string(),
                    resource_id: name.to_string(),
                    suggested_name: Some(name.to_string()),
                    attributes: attrs,
                });
            }
        }
        return Ok((out, next_marker));
    }

    let is_truncated =
        extract_xml_leaf(trimmed, "IsTruncated").is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let next_marker = if is_truncated {
        extract_xml_leaf(trimmed, "Marker")
    } else {
        None
    };
    let roles_scope = extract_first_xml_block(trimmed, "Roles").unwrap_or(trimmed);
    let mut out = Vec::new();
    for member_xml in extract_xml_blocks_matching(roles_scope, "member") {
        let Some(name) = extract_xml_leaf(member_xml, "RoleName") else {
            continue;
        };
        let mut attrs = BTreeMap::new();
        attrs.insert("name".to_string(), json!(name));
        if let Some(path) = extract_xml_leaf(member_xml, "Path") {
            attrs.insert("path".to_string(), json!(path));
        }
        if let Some(arn) = extract_xml_leaf(member_xml, "Arn") {
            attrs.insert("arn".to_string(), json!(arn));
        }
        if let Some(cd) = extract_xml_leaf(member_xml, "CreateDate") {
            attrs.insert("creation_date".to_string(), json!(cd));
        }
        out.push(CloudResourceSnapshot {
            resource_type: "aws_iam_role".to_string(),
            resource_id: name.clone(),
            suggested_name: Some(name),
            attributes: attrs,
        });
    }
    Ok((out, next_marker))
}

fn parse_aws_iam_oidc_providers_response(
    body: &str,
) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
    let trimmed = body.trim();
    let mut arns = Vec::new();
    if trimmed.starts_with('{') {
        let val: Value = serde_json::from_str(trimmed)
            .map_err(|e| DriftError::InvalidInventoryJson(e.to_string()))?;
        if let Some(list) = val
            .get("OpenIDConnectProviderList")
            .and_then(Value::as_array)
        {
            for item in list {
                if let Some(arn) = item.get("Arn").and_then(Value::as_str) {
                    arns.push(arn.to_string());
                }
            }
        }
    } else {
        let list_scope =
            extract_first_xml_block(trimmed, "OpenIDConnectProviderList").unwrap_or(trimmed);
        for member_xml in extract_xml_blocks_matching(list_scope, "member") {
            if let Some(arn) = extract_xml_leaf(member_xml, "Arn") {
                arns.push(arn);
            }
        }
    }

    let mut out = Vec::with_capacity(arns.len());
    for arn in arns {
        let provider_host = arn
            .split_once("oidc-provider/")
            .map(|(_, host)| host)
            .unwrap_or(&arn);
        let url = format!("https://{provider_host}");
        let mut attrs = BTreeMap::new();
        attrs.insert("url".to_string(), json!(url));
        attrs.insert("arn".to_string(), json!(arn));
        out.push(CloudResourceSnapshot {
            resource_type: "aws_iam_openid_connect_provider".to_string(),
            resource_id: arn.clone(),
            suggested_name: Some(provider_host.to_string()),
            attributes: attrs,
        });
    }
    Ok(out)
}

fn parse_aws_cloudformation_stacks_response(
    body: &str,
) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
    let trimmed = body.trim();
    if trimmed.starts_with('{') {
        let val: Value = serde_json::from_str(trimmed)
            .map_err(|e| DriftError::InvalidInventoryJson(e.to_string()))?;
        let mut out = Vec::new();
        if let Some(stacks) = val.get("Stacks").and_then(Value::as_array) {
            for s in stacks {
                let Some(name) = s.get("StackName").and_then(Value::as_str) else {
                    continue;
                };
                let status = s.get("StackStatus").and_then(Value::as_str).unwrap_or("");
                if status == "DELETE_COMPLETE" {
                    continue;
                }
                let mut attrs = BTreeMap::new();
                attrs.insert("name".to_string(), json!(name));
                if !status.is_empty() {
                    attrs.insert("status".to_string(), json!(status));
                }
                if let Some(id) = s.get("StackId").and_then(Value::as_str) {
                    attrs.insert("arn".to_string(), json!(id));
                }
                if let Some(ct) = s.get("CreationTime").and_then(Value::as_str) {
                    attrs.insert("creation_date".to_string(), json!(ct));
                }
                out.push(CloudResourceSnapshot {
                    resource_type: "aws_cloudformation_stack".to_string(),
                    resource_id: name.to_string(),
                    suggested_name: Some(name.to_string()),
                    attributes: attrs,
                });
            }
        }
        return Ok(out);
    }

    let stacks_scope = extract_first_xml_block(trimmed, "Stacks").unwrap_or(trimmed);
    let mut out = Vec::new();
    for member_xml in extract_xml_blocks_matching(stacks_scope, "member") {
        let Some(name) = extract_xml_leaf(member_xml, "StackName") else {
            continue;
        };
        let status = extract_xml_leaf(member_xml, "StackStatus").unwrap_or_default();
        if status == "DELETE_COMPLETE" {
            continue;
        }
        let mut attrs = BTreeMap::new();
        attrs.insert("name".to_string(), json!(name));
        if !status.is_empty() {
            attrs.insert("status".to_string(), json!(status));
        }
        if let Some(id) = extract_xml_leaf(member_xml, "StackId") {
            attrs.insert("arn".to_string(), json!(id));
        }
        if let Some(ct) = extract_xml_leaf(member_xml, "CreationTime") {
            attrs.insert("creation_date".to_string(), json!(ct));
        }
        out.push(CloudResourceSnapshot {
            resource_type: "aws_cloudformation_stack".to_string(),
            resource_id: name.clone(),
            suggested_name: Some(name),
            attributes: attrs,
        });
    }
    Ok(out)
}

fn parse_aws_acm_certificates_response(
    body: &str,
) -> Result<(Vec<CloudResourceSnapshot>, Option<String>), DriftError> {
    let val: Value = serde_json::from_str(body.trim())
        .map_err(|e| DriftError::InvalidInventoryJson(e.to_string()))?;
    let next_token = val
        .get("NextToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let mut out = Vec::new();
    if let Some(certs) = val.get("CertificateSummaryList").and_then(Value::as_array) {
        for c in certs {
            let Some(arn) = c.get("CertificateArn").and_then(Value::as_str) else {
                continue;
            };
            let domain = c.get("DomainName").and_then(Value::as_str).unwrap_or(arn);
            let mut attrs = BTreeMap::new();
            attrs.insert("domain_name".to_string(), json!(domain));
            attrs.insert("arn".to_string(), json!(arn));
            if let Some(st) = c.get("Status").and_then(Value::as_str) {
                attrs.insert("status".to_string(), json!(st));
            }
            if let Some(alg) = c.get("KeyAlgorithm").and_then(Value::as_str) {
                attrs.insert("key_algorithm".to_string(), json!(alg));
            }
            out.push(CloudResourceSnapshot {
                resource_type: "aws_acm_certificate".to_string(),
                resource_id: arn.to_string(),
                suggested_name: Some(domain.to_string()),
                attributes: attrs,
            });
        }
    }
    Ok((out, next_token))
}

fn parse_aws_sqs_queues_response(body: &str) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
    let trimmed = body.trim();
    let mut queue_urls = Vec::new();
    if trimmed.starts_with('{') {
        let val: Value = serde_json::from_str(trimmed)
            .map_err(|e| DriftError::InvalidInventoryJson(e.to_string()))?;
        if let Some(urls) = val.get("QueueUrls").and_then(Value::as_array) {
            for u in urls {
                if let Some(s) = u.as_str() {
                    queue_urls.push(s.to_string());
                }
            }
        }
    } else {
        for q_xml in extract_xml_blocks_matching(trimmed, "QueueUrl") {
            let url = unescape_xml_entities(q_xml.trim());
            if !url.is_empty() {
                queue_urls.push(url);
            }
        }
    }

    let mut out = Vec::with_capacity(queue_urls.len());
    for url in queue_urls {
        let q_name = url.rsplit('/').next().unwrap_or(&url).to_string();
        let mut attrs = BTreeMap::new();
        attrs.insert("name".to_string(), json!(q_name));
        out.push(CloudResourceSnapshot {
            resource_type: "aws_sqs_queue".to_string(),
            resource_id: url,
            suggested_name: Some(q_name),
            attributes: attrs,
        });
    }
    Ok(out)
}

fn extract_json_aws_tags(val: Option<&Value>) -> Option<Map<String, Value>> {
    let arr = val?.as_array()?;
    let mut out = Map::new();
    for item in arr {
        let k = item
            .get("Key")
            .or_else(|| item.get("key"))
            .and_then(Value::as_str)?;
        let v = item.get("Value").or_else(|| item.get("value"))?;
        out.insert(k.to_string(), v.clone());
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn extract_first_xml_block<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    extract_xml_blocks_matching(xml, tag).into_iter().next()
}

/// Extracts top-level balanced `<tag>...</tag>` inner slices (correctly handling nested `<item>` blocks).
fn extract_xml_blocks_matching<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let open_pat = format!("<{tag}>");
    let open_attr_pat = format!("<{tag} ");
    let close_pat = format!("</{tag}>");

    let mut results = Vec::new();
    let mut cursor = 0usize;

    while cursor < xml.len() {
        let slice = &xml[cursor..];
        let next_open = find_xml_open(slice, &open_pat, &open_attr_pat);
        let Some((open_rel_start, inner_rel_start)) = next_open else {
            break;
        };
        let content_start = cursor + inner_rel_start;
        let mut scan = content_start;
        let mut depth = 1usize;

        while scan < xml.len() && depth > 0 {
            let rem = &xml[scan..];
            let next_nested = find_xml_open(rem, &open_pat, &open_attr_pat);
            let next_close = rem.find(&close_pat);

            match (next_nested, next_close) {
                (Some((n_start, n_after)), Some(c_start)) if n_start < c_start => {
                    depth += 1;
                    scan += n_after;
                }
                (_, Some(c_start)) => {
                    depth -= 1;
                    if depth == 0 {
                        results.push(&xml[content_start..scan + c_start]);
                        cursor = scan + c_start + close_pat.len();
                        break;
                    }
                    scan += c_start + close_pat.len();
                }
                (_, None) => {
                    cursor = xml.len();
                    break;
                }
            }
        }
        if depth > 0 {
            let _ = open_rel_start;
            break;
        }
    }

    results
}

fn find_xml_open(haystack: &str, exact_open: &str, attr_open: &str) -> Option<(usize, usize)> {
    let p1 = haystack.find(exact_open);
    let p2 = haystack.find(attr_open);
    let start = match (p1, p2) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => return None,
    };
    let gt_rel = haystack[start..].find('>')?;
    Some((start, start + gt_rel + 1))
}

fn extract_xml_leaf(xml: &str, tag: &str) -> Option<String> {
    let pattern = format!(r"<{tag}(?:\s[^>]*)?>([^<]*)</{tag}>");
    let re = Regex::new(&pattern).ok()?;
    let caps = re.captures(xml)?;
    let raw = caps.get(1)?.as_str().trim();
    if raw.is_empty() {
        None
    } else {
        Some(unescape_xml_entities(raw))
    }
}

fn extract_xml_tag_set(item_xml: &str) -> Map<String, Value> {
    let mut map = Map::new();
    let Some(tag_set_xml) = extract_first_xml_block(item_xml, "tagSet") else {
        return map;
    };
    for tag_item in extract_xml_blocks_matching(tag_set_xml, "item") {
        if let (Some(k), Some(v)) = (
            extract_xml_leaf(tag_item, "key"),
            extract_xml_leaf(tag_item, "value"),
        ) {
            map.insert(k, Value::String(v));
        }
    }
    map
}

fn unescape_xml_entities(raw: &str) -> String {
    raw.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

// ===========================================================================
// 3. GCP Cloud Asset Inventory & Compute Engine Live Discovery Client
// ===========================================================================

/// Read-only GCP live discovery client over HTTPS OAuth2 Bearer authentication.
#[derive(Clone)]
pub struct GcpLiveDiscoveryClient {
    http: reqwest::Client,
    root_certs_pem: Vec<Vec<u8>>,
    project_id: String,
    bearer_token: String,
    base_url: String,
    compute_base_url: String,
}

impl std::fmt::Debug for GcpLiveDiscoveryClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GcpLiveDiscoveryClient")
            .field("project_id", &self.project_id)
            .field("base_url", &self.base_url)
            .field("compute_base_url", &self.compute_base_url)
            .finish_non_exhaustive()
    }
}

impl GcpLiveDiscoveryClient {
    pub fn new(project_id: impl Into<String>, bearer_token: impl Into<String>) -> Self {
        Self {
            http: build_rustls_client(&[]).expect("default rustls client"),
            root_certs_pem: Vec::new(),
            project_id: project_id.into(),
            bearer_token: bearer_token.into(),
            base_url: "https://cloudasset.googleapis.com".to_string(),
            compute_base_url: "https://compute.googleapis.com".to_string(),
        }
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        let trimmed = base_url.into().trim_end_matches('/').to_string();
        self.base_url = trimmed.clone();
        self.compute_base_url = trimmed;
        self
    }

    pub fn with_compute_base_url(mut self, compute_base_url: impl Into<String>) -> Self {
        self.compute_base_url = compute_base_url.into().trim_end_matches('/').to_string();
        self
    }

    /// Returns the configured Compute Engine API base URL.
    pub fn compute_base_url(&self) -> &str {
        &self.compute_base_url
    }

    pub fn with_root_certificate_pem(mut self, pem: &[u8]) -> Result<Self, DriftError> {
        self.root_certs_pem.push(pem.to_vec());
        self.http = build_rustls_client(&self.root_certs_pem)?;
        Ok(self)
    }

    /// Queries GCP Cloud Asset Inventory (`GET /v1/projects/{project}/assets?contentType=RESOURCE`)
    /// with pagination across `nextPageToken`.
    pub async fn discover_cloud_assets(&self) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        validate_gcp_project_id(&self.project_id)?;
        validate_discovery_endpoint(&self.base_url)?;

        let mut all = Vec::new();
        let mut page_token: Option<String> = None;

        for page in 0..MAX_DISCOVERY_PAGES {
            let url = match &page_token {
                Some(tok) => format!(
                    "{}/v1/projects/{}/assets?contentType=RESOURCE&pageToken={}",
                    self.base_url,
                    self.project_id,
                    aws_uri_encode_bytes(tok.as_bytes(), true)
                ),
                None => format!(
                    "{}/v1/projects/{}/assets?contentType=RESOURCE",
                    self.base_url, self.project_id
                ),
            };
            let body =
                bearer_get_json(&self.http, &url, &self.bearer_token, "GCP Cloud Asset").await?;
            all.extend(parse_cloud_inventory_json(&body)?);
            let root: Value = serde_json::from_str(&body)
                .map_err(|e| DriftError::InvalidInventoryJson(e.to_string()))?;
            page_token = root
                .get("nextPageToken")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            if page_token.is_none() {
                return Ok(all);
            }
            if page + 1 == MAX_DISCOVERY_PAGES {
                return Err(DriftError::LiveDiscovery(format!(
                    "GCP Cloud Asset pagination exceeded maximum of {MAX_DISCOVERY_PAGES} pages"
                )));
            }
        }
        Ok(all)
    }

    /// Queries GCP Compute Engine REST JSON (`GET /compute/v1/projects/{project}/global/networks`)
    /// against `compute_base_url` with pagination across `nextPageToken`.
    pub async fn discover_compute_networks(
        &self,
    ) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        validate_gcp_project_id(&self.project_id)?;
        validate_discovery_endpoint(&self.compute_base_url)?;

        let mut out = Vec::new();
        let mut page_token: Option<String> = None;

        for page in 0..MAX_DISCOVERY_PAGES {
            let url = match &page_token {
                Some(tok) => format!(
                    "{}/compute/v1/projects/{}/global/networks?pageToken={}",
                    self.compute_base_url,
                    self.project_id,
                    aws_uri_encode_bytes(tok.as_bytes(), true)
                ),
                None => format!(
                    "{}/compute/v1/projects/{}/global/networks",
                    self.compute_base_url, self.project_id
                ),
            };
            let body = bearer_get_json(&self.http, &url, &self.bearer_token, "GCP Compute").await?;
            let root: Value = serde_json::from_str(&body)
                .map_err(|e| DriftError::InvalidInventoryJson(e.to_string()))?;
            let items = root
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();

            for net in items {
                let name = net.get("name").and_then(Value::as_str).ok_or_else(|| {
                    DriftError::InvalidInventoryJson("GCP network missing `name`".to_string())
                })?;
                let resource_id = format!("projects/{}/global/networks/{name}", self.project_id);
                let mut attrs = BTreeMap::new();
                attrs.insert("name".to_string(), json!(name));
                if let Some(auto_sub) = net.get("autoCreateSubnetworks").and_then(Value::as_bool) {
                    attrs.insert("auto_create_subnetworks".to_string(), json!(auto_sub));
                }
                if let Some(routing) = net
                    .get("routingConfig")
                    .and_then(|r| r.get("routingMode"))
                    .and_then(Value::as_str)
                {
                    attrs.insert("routing_mode".to_string(), json!(routing));
                }
                out.push(CloudResourceSnapshot {
                    resource_type: "google_compute_network".to_string(),
                    resource_id,
                    suggested_name: Some(name.to_string()),
                    attributes: attrs,
                });
            }

            page_token = root
                .get("nextPageToken")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            if page_token.is_none() {
                return Ok(out);
            }
            if page + 1 == MAX_DISCOVERY_PAGES {
                return Err(DriftError::LiveDiscovery(format!(
                    "GCP Compute networks pagination exceeded maximum of {MAX_DISCOVERY_PAGES} pages"
                )));
            }
        }
        Ok(out)
    }
}

// ===========================================================================
// 4. Azure Resource Graph Live Discovery Client (`2022-10-01`)
// ===========================================================================

/// Read-only Azure Resource Graph live discovery client over HTTPS OAuth2 Bearer authentication.
#[derive(Clone)]
pub struct AzureLiveDiscoveryClient {
    http: reqwest::Client,
    root_certs_pem: Vec<Vec<u8>>,
    subscription_ids: Vec<String>,
    bearer_token: String,
    base_url: String,
}

impl std::fmt::Debug for AzureLiveDiscoveryClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AzureLiveDiscoveryClient")
            .field("subscription_ids", &self.subscription_ids)
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl AzureLiveDiscoveryClient {
    pub fn new(subscription_ids: Vec<String>, bearer_token: impl Into<String>) -> Self {
        Self {
            http: build_rustls_client(&[]).expect("default rustls client"),
            root_certs_pem: Vec::new(),
            subscription_ids,
            bearer_token: bearer_token.into(),
            base_url: "https://management.azure.com".to_string(),
        }
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim_end_matches('/').to_string();
        self
    }

    pub fn with_root_certificate_pem(mut self, pem: &[u8]) -> Result<Self, DriftError> {
        self.root_certs_pem.push(pem.to_vec());
        self.http = build_rustls_client(&self.root_certs_pem)?;
        Ok(self)
    }

    /// Queries `POST {base_url}/providers/Microsoft.ResourceGraph/resources?api-version=2022-10-01`
    /// with pagination across `$skipToken`.
    pub async fn discover_resources(&self) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        validate_discovery_endpoint(&self.base_url)?;
        let url = format!(
            "{}/providers/Microsoft.ResourceGraph/resources?api-version=2022-10-01",
            self.base_url
        );

        let mut all = Vec::new();
        let mut skip_token: Option<String> = None;

        for page in 0..MAX_DISCOVERY_PAGES {
            let req_body = match &skip_token {
                Some(tok) => json!({
                    "subscriptions": self.subscription_ids,
                    "query": "Resources | project id, name, type, location, resourceGroup, sku, tags, properties",
                    "options": {
                        "$skipToken": tok
                    }
                }),
                None => json!({
                    "subscriptions": self.subscription_ids,
                    "query": "Resources | project id, name, type, location, resourceGroup, sku, tags, properties"
                }),
            };
            let payload = serde_json::to_vec(&req_body)
                .map_err(|e| DriftError::LiveDiscovery(e.to_string()))?;

            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            let auth_val = HeaderValue::from_str(&format!("Bearer {}", self.bearer_token))
                .map_err(|e| {
                    DriftError::LiveDiscovery(format!("invalid Azure Bearer token: {e}"))
                })?;
            headers.insert(AUTHORIZATION, auth_val);

            let resp = self
                .http
                .post(&url)
                .headers(headers)
                .body(payload)
                .send()
                .await
                .map_err(|e| {
                    DriftError::LiveDiscovery(format!(
                        "Azure Resource Graph POST `{url}` failed: {e}"
                    ))
                })?;

            if resp.status() != StatusCode::OK {
                let status = resp.status();
                let err_body = read_error_snippet(resp).await;
                return Err(DriftError::LiveDiscovery(format!(
                    "Azure Resource Graph `{url}` returned HTTP {status}: {err_body}"
                )));
            }

            let body = read_text_bounded(resp).await?;
            all.extend(parse_cloud_inventory_json(&body)?);
            let root: Value = serde_json::from_str(&body)
                .map_err(|e| DriftError::InvalidInventoryJson(e.to_string()))?;
            skip_token = root
                .get("$skipToken")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            if skip_token.is_none() {
                return Ok(all);
            }
            if page + 1 == MAX_DISCOVERY_PAGES {
                return Err(DriftError::LiveDiscovery(format!(
                    "Azure Resource Graph pagination exceeded maximum of {MAX_DISCOVERY_PAGES} pages"
                )));
            }
        }
        Ok(all)
    }
}

// ===========================================================================
// 5. Kubernetes API Server Read-Only Live Discovery Client
// ===========================================================================

/// Read-only Kubernetes API server live discovery client querying `Deployments` and `Services`.
#[derive(Clone)]
pub struct KubernetesDiscoveryClient {
    http: reqwest::Client,
    root_certs_pem: Vec<Vec<u8>>,
    api_server_url: String,
    bearer_token: String,
}

impl std::fmt::Debug for KubernetesDiscoveryClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KubernetesDiscoveryClient")
            .field("api_server_url", &self.api_server_url)
            .finish_non_exhaustive()
    }
}

impl KubernetesDiscoveryClient {
    pub fn new(api_server_url: impl Into<String>, bearer_token: impl Into<String>) -> Self {
        Self {
            http: build_rustls_client(&[]).expect("default rustls client"),
            root_certs_pem: Vec::new(),
            api_server_url: api_server_url.into().trim_end_matches('/').to_string(),
            bearer_token: bearer_token.into(),
        }
    }

    pub fn with_root_certificate_pem(mut self, pem: &[u8]) -> Result<Self, DriftError> {
        self.root_certs_pem.push(pem.to_vec());
        self.http = build_rustls_client(&self.root_certs_pem)?;
        Ok(self)
    }

    /// Queries both `Deployments` and `Services` in `namespace` into [`CloudResourceSnapshot`]s.
    pub async fn discover_namespace(
        &self,
        namespace: &str,
    ) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        let mut snapshots = self.discover_deployments(namespace).await?;
        snapshots.extend(self.discover_services(namespace).await?);
        Ok(snapshots)
    }

    /// Queries `GET /apis/apps/v1/namespaces/{ns}/deployments` with `metadata.continue` pagination.
    pub async fn discover_deployments(
        &self,
        namespace: &str,
    ) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        validate_k8s_namespace(namespace)?;
        validate_discovery_endpoint(&self.api_server_url)?;

        let mut out = Vec::new();
        let mut continue_token: Option<String> = None;

        for page in 0..MAX_DISCOVERY_PAGES {
            let url = match &continue_token {
                Some(tok) => format!(
                    "{}/apis/apps/v1/namespaces/{namespace}/deployments?continue={}",
                    self.api_server_url,
                    aws_uri_encode_bytes(tok.as_bytes(), true)
                ),
                None => format!(
                    "{}/apis/apps/v1/namespaces/{namespace}/deployments",
                    self.api_server_url
                ),
            };
            let body =
                bearer_get_json(&self.http, &url, &self.bearer_token, "Kubernetes API").await?;
            let root: Value = serde_json::from_str(&body)
                .map_err(|e| DriftError::InvalidInventoryJson(e.to_string()))?;
            let items = root.get("items").and_then(Value::as_array).ok_or_else(|| {
                DriftError::InvalidInventoryJson(
                    "Kubernetes DeploymentList missing `items` array".to_string(),
                )
            })?;

            for item in items {
                let meta = item.get("metadata").and_then(Value::as_object);
                let name = meta
                    .and_then(|m| m.get("name"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        DriftError::InvalidInventoryJson(
                            "Kubernetes Deployment missing `metadata.name`".to_string(),
                        )
                    })?;
                let ns = meta
                    .and_then(|m| m.get("namespace"))
                    .and_then(Value::as_str)
                    .unwrap_or(namespace);

                let mut attrs = BTreeMap::new();
                attrs.insert("name".to_string(), json!(name));
                attrs.insert("namespace".to_string(), json!(ns));
                if let Some(labels) = meta
                    .and_then(|m| m.get("labels"))
                    .and_then(Value::as_object)
                {
                    attrs.insert("labels".to_string(), Value::Object(labels.clone()));
                }
                if let Some(spec) = item.get("spec").and_then(Value::as_object) {
                    if let Some(replicas) = spec.get("replicas").and_then(Value::as_i64) {
                        attrs.insert("replicas".to_string(), json!(replicas));
                    }
                    if let Some(image) = spec
                        .get("template")
                        .and_then(|t| t.get("spec"))
                        .and_then(|s| s.get("containers"))
                        .and_then(Value::as_array)
                        .and_then(|c| c.first())
                        .and_then(|c0| c0.get("image"))
                        .and_then(Value::as_str)
                    {
                        attrs.insert("image".to_string(), json!(image));
                    }
                }

                out.push(CloudResourceSnapshot {
                    resource_type: "kubernetes_deployment_v1".to_string(),
                    resource_id: format!("{ns}/{name}"),
                    suggested_name: Some(name.to_string()),
                    attributes: attrs,
                });
            }

            continue_token = root
                .get("metadata")
                .and_then(|m| m.get("continue"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            if continue_token.is_none() {
                return Ok(out);
            }
            if page + 1 == MAX_DISCOVERY_PAGES {
                return Err(DriftError::LiveDiscovery(format!(
                    "Kubernetes Deployments pagination exceeded maximum of {MAX_DISCOVERY_PAGES} pages"
                )));
            }
        }
        Ok(out)
    }

    /// Queries `GET /api/v1/namespaces/{ns}/services` with `metadata.continue` pagination.
    pub async fn discover_services(
        &self,
        namespace: &str,
    ) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        validate_k8s_namespace(namespace)?;
        validate_discovery_endpoint(&self.api_server_url)?;

        let mut out = Vec::new();
        let mut continue_token: Option<String> = None;

        for page in 0..MAX_DISCOVERY_PAGES {
            let url = match &continue_token {
                Some(tok) => format!(
                    "{}/api/v1/namespaces/{namespace}/services?continue={}",
                    self.api_server_url,
                    aws_uri_encode_bytes(tok.as_bytes(), true)
                ),
                None => format!(
                    "{}/api/v1/namespaces/{namespace}/services",
                    self.api_server_url
                ),
            };
            let body =
                bearer_get_json(&self.http, &url, &self.bearer_token, "Kubernetes API").await?;
            let root: Value = serde_json::from_str(&body)
                .map_err(|e| DriftError::InvalidInventoryJson(e.to_string()))?;
            let items = root.get("items").and_then(Value::as_array).ok_or_else(|| {
                DriftError::InvalidInventoryJson(
                    "Kubernetes ServiceList missing `items` array".to_string(),
                )
            })?;

            for item in items {
                let meta = item.get("metadata").and_then(Value::as_object);
                let name = meta
                    .and_then(|m| m.get("name"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        DriftError::InvalidInventoryJson(
                            "Kubernetes Service missing `metadata.name`".to_string(),
                        )
                    })?;
                let ns = meta
                    .and_then(|m| m.get("namespace"))
                    .and_then(Value::as_str)
                    .unwrap_or(namespace);

                let mut attrs = BTreeMap::new();
                attrs.insert("name".to_string(), json!(name));
                attrs.insert("namespace".to_string(), json!(ns));
                if let Some(labels) = meta
                    .and_then(|m| m.get("labels"))
                    .and_then(Value::as_object)
                {
                    attrs.insert("labels".to_string(), Value::Object(labels.clone()));
                }
                if let Some(spec) = item.get("spec").and_then(Value::as_object) {
                    if let Some(svc_type) = spec.get("type").and_then(Value::as_str) {
                        attrs.insert("type".to_string(), json!(svc_type));
                    }
                    if let Some(selector) = spec.get("selector").and_then(Value::as_object) {
                        attrs.insert("selector".to_string(), Value::Object(selector.clone()));
                    }
                }

                out.push(CloudResourceSnapshot {
                    resource_type: "kubernetes_service_v1".to_string(),
                    resource_id: format!("{ns}/{name}"),
                    suggested_name: Some(name.to_string()),
                    attributes: attrs,
                });
            }

            continue_token = root
                .get("metadata")
                .and_then(|m| m.get("continue"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            if continue_token.is_none() {
                return Ok(out);
            }
            if page + 1 == MAX_DISCOVERY_PAGES {
                return Err(DriftError::LiveDiscovery(format!(
                    "Kubernetes Services pagination exceeded maximum of {MAX_DISCOVERY_PAGES} pages"
                )));
            }
        }
        Ok(out)
    }
}

fn validate_gcp_project_id(project_id: &str) -> Result<(), DriftError> {
    if project_id.is_empty()
        || project_id.len() > 64
        || project_id.contains("..")
        || project_id.starts_with('.')
        || project_id.ends_with('.')
        || project_id.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c, '/' | '?' | '#' | '%' | '\\')
                || !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        })
    {
        return Err(DriftError::LiveDiscovery(format!(
            "invalid GCP project_id `{project_id}`"
        )));
    }
    Ok(())
}

fn validate_discovery_endpoint(raw_url: &str) -> Result<(), DriftError> {
    let url = reqwest::Url::parse(raw_url).map_err(|e| {
        DriftError::LiveDiscovery(format!("invalid discovery endpoint `{raw_url}`: {e}"))
    })?;
    let host = url.host_str().ok_or_else(|| {
        DriftError::LiveDiscovery(format!("discovery endpoint `{raw_url}` missing host"))
    })?;
    let host_norm = host
        .trim_matches(|c| c == '[' || c == ']')
        .trim_end_matches('.')
        .to_ascii_lowercase();

    if matches!(
        host_norm.as_str(),
        "169.254.169.254" | "fd00:ec2::254" | "metadata.google.internal" | "100.100.100.200"
    ) {
        return Err(DriftError::LiveDiscovery(format!(
            "blocked cloud metadata endpoint `{raw_url}`"
        )));
    }

    let is_loopback = host_norm == "localhost"
        || host_norm.ends_with(".localhost")
        || IpAddr::from_str(&host_norm).is_ok_and(|ip| ip.is_loopback());

    match url.scheme() {
        "https" => Ok(()),
        "http" if is_loopback => Ok(()),
        "http" => Err(DriftError::LiveDiscovery(format!(
            "non-loopback discovery endpoint `{raw_url}` must use https://"
        ))),
        other => Err(DriftError::LiveDiscovery(format!(
            "unsupported discovery endpoint scheme `{other}` in `{raw_url}`"
        ))),
    }
}

fn validate_k8s_namespace(ns: &str) -> Result<(), DriftError> {
    if ns.is_empty()
        || ns.len() > 63
        || !ns
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(DriftError::LiveDiscovery(format!(
            "invalid Kubernetes namespace `{ns}`"
        )));
    }
    Ok(())
}

async fn bearer_get_json(
    http: &reqwest::Client,
    url: &str,
    bearer_token: &str,
    provider_label: &str,
) -> Result<String, DriftError> {
    validate_discovery_endpoint(url)?;
    let auth_val = HeaderValue::from_str(&format!("Bearer {bearer_token}"))
        .map_err(|e| DriftError::LiveDiscovery(format!("invalid Bearer header: {e}")))?;
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, auth_val);

    let resp = http.get(url).headers(headers).send().await.map_err(|e| {
        DriftError::LiveDiscovery(format!("{provider_label} GET `{url}` failed: {e}"))
    })?;

    if resp.status() != StatusCode::OK {
        let status = resp.status();
        let err_body = read_error_snippet(resp).await;
        return Err(DriftError::LiveDiscovery(format!(
            "{provider_label} `{url}` returned HTTP {status}: {err_body}"
        )));
    }

    read_text_bounded(resp).await
}

async fn read_error_snippet(mut resp: reqwest::Response) -> String {
    let mut buf = Vec::new();
    let mut truncated = false;
    while let Ok(Some(chunk)) = resp.chunk().await {
        let remaining = MAX_ERROR_SNIPPET_BYTES.saturating_sub(buf.len());
        if remaining == 0 {
            truncated = true;
            break;
        }
        if chunk.len() > remaining {
            buf.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        buf.extend_from_slice(&chunk);
    }
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if truncated {
        text.push_str("...[truncated]");
    }
    text
}

fn btreemap_to_headermap(map: &BTreeMap<String, String>) -> Result<HeaderMap, DriftError> {
    let mut out = HeaderMap::with_capacity(map.len());
    for (k, v) in map {
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|e| DriftError::LiveDiscovery(format!("invalid header name `{k}`: {e}")))?;
        let val = HeaderValue::from_str(v).map_err(|e| {
            DriftError::LiveDiscovery(format!("invalid header value for `{k}`: {e}"))
        })?;
        out.insert(name, val);
    }
    Ok(out)
}

async fn read_text_bounded(mut resp: reqwest::Response) -> Result<String, DriftError> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| DriftError::LiveDiscovery(format!("response stream read error: {e}")))?
    {
        if buf.len().saturating_add(chunk.len()) > MAX_DISCOVERY_BODY_BYTES {
            return Err(DriftError::LiveDiscovery(format!(
                "discovery response exceeded {MAX_DISCOVERY_BODY_BYTES} byte limit"
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    String::from_utf8(buf)
        .map_err(|e| DriftError::LiveDiscovery(format!("non-UTF8 discovery response: {e}")))
}
