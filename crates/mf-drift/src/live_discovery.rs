#![forbid(unsafe_code)]
//! Live Read-Only Multi-Cloud (AWS SigV4, GCP Cloud Asset/Compute, Azure Resource Graph)
//! and Kubernetes Discovery Clients (`product-plan.md §3.4, §5`).

use std::collections::BTreeMap;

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

// ===========================================================================
// 1. RFC-Compliant AWS Signature Version 4 (`AWS4-HMAC-SHA256`) Signer
// ===========================================================================

/// Short-lived or static IAM credentials used by [`sign_aws_sigv4_headers`] and [`AwsLiveDiscoveryClient`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwsCredentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    #[serde(default)]
    pub session_token: Option<String>,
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
// 2. AWS Read-Only Live Discovery Client (EC2 Instances/VPCs + S3 Buckets)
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
}

impl std::fmt::Debug for AwsLiveDiscoveryClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsLiveDiscoveryClient")
            .field("region", &self.region)
            .field("ec2_endpoint", &self.ec2_endpoint)
            .field("s3_endpoint", &self.s3_endpoint)
            .finish_non_exhaustive()
    }
}

impl AwsLiveDiscoveryClient {
    pub fn new(credentials: AwsCredentials, region: impl Into<String>) -> Self {
        let region = region.into();
        let ec2_endpoint = format!("https://ec2.{region}.amazonaws.com");
        let s3_endpoint = format!("https://s3.{region}.amazonaws.com");
        Self {
            http: build_rustls_client(&[]).expect("default rustls client"),
            root_certs_pem: Vec::new(),
            credentials,
            region,
            ec2_endpoint,
            s3_endpoint,
        }
    }

    pub fn with_endpoints(
        mut self,
        ec2_endpoint: impl Into<String>,
        s3_endpoint: impl Into<String>,
    ) -> Self {
        self.ec2_endpoint = ec2_endpoint.into().trim_end_matches('/').to_string();
        self.s3_endpoint = s3_endpoint.into().trim_end_matches('/').to_string();
        self
    }

    pub fn with_root_certificate_pem(mut self, pem: &[u8]) -> Result<Self, DriftError> {
        self.root_certs_pem.push(pem.to_vec());
        self.http = build_rustls_client(&self.root_certs_pem)?;
        Ok(self)
    }

    /// Queries EC2 `DescribeVpcs`, EC2 `DescribeInstances`, and S3 `ListBuckets` over SigV4 HTTPS.
    pub async fn discover_all(&self) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        let mut all = Vec::new();
        all.extend(self.discover_ec2_vpcs().await?);
        all.extend(self.discover_ec2_instances().await?);
        all.extend(self.discover_s3_buckets().await?);
        Ok(all)
    }

    pub async fn discover_ec2_vpcs(&self) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        let url = format!(
            "{}/?Action=DescribeVpcs&Version=2016-11-15",
            self.ec2_endpoint
        );
        let body = self.signed_get(&url, "ec2").await?;
        parse_aws_ec2_vpcs_response(&body)
    }

    pub async fn discover_ec2_instances(&self) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        let url = format!(
            "{}/?Action=DescribeInstances&Version=2016-11-15",
            self.ec2_endpoint
        );
        let body = self.signed_get(&url, "ec2").await?;
        parse_aws_ec2_instances_response(&body)
    }

    pub async fn discover_s3_buckets(&self) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        let url = format!("{}/", self.s3_endpoint);
        let body = self.signed_get(&url, "s3").await?;
        parse_aws_s3_buckets_response(&body)
    }

    async fn signed_get(&self, url: &str, service: &str) -> Result<String, DriftError> {
        let amz_date = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        let signed = sign_aws_sigv4_headers(
            "GET",
            url,
            &BTreeMap::new(),
            b"",
            &self.credentials,
            &self.region,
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
            let err_body = read_text_bounded(resp).await.unwrap_or_default();
            return Err(DriftError::LiveDiscovery(format!(
                "AWS `{service}` endpoint `{url}` returned HTTP {status}: {err_body}"
            )));
        }

        read_text_bounded(resp).await
    }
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
}

impl std::fmt::Debug for GcpLiveDiscoveryClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GcpLiveDiscoveryClient")
            .field("project_id", &self.project_id)
            .field("base_url", &self.base_url)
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

    /// Queries GCP Cloud Asset Inventory (`GET /v1/projects/{project}/assets?contentType=RESOURCE`).
    pub async fn discover_cloud_assets(&self) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        let url = format!(
            "{}/v1/projects/{}/assets?contentType=RESOURCE",
            self.base_url, self.project_id
        );
        let body = bearer_get_json(&self.http, &url, &self.bearer_token, "GCP Cloud Asset").await?;
        parse_cloud_inventory_json(&body)
    }

    /// Queries GCP Compute Engine REST JSON (`GET /compute/v1/projects/{project}/global/networks`).
    pub async fn discover_compute_networks(
        &self,
    ) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        let url = format!(
            "{}/compute/v1/projects/{}/global/networks",
            self.base_url, self.project_id
        );
        let body = bearer_get_json(&self.http, &url, &self.bearer_token, "GCP Compute").await?;
        let root: Value = serde_json::from_str(&body)
            .map_err(|e| DriftError::InvalidInventoryJson(e.to_string()))?;
        let items = root
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        let mut out = Vec::with_capacity(items.len());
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

    /// Queries `POST {base_url}/providers/Microsoft.ResourceGraph/resources?api-version=2022-10-01`.
    pub async fn discover_resources(&self) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        let url = format!(
            "{}/providers/Microsoft.ResourceGraph/resources?api-version=2022-10-01",
            self.base_url
        );
        let payload = serde_json::to_vec(&json!({
            "subscriptions": self.subscription_ids,
            "query": "Resources | project id, name, type, location, resourceGroup, sku, tags, properties"
        }))
        .map_err(|e| DriftError::LiveDiscovery(e.to_string()))?;

        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let auth_val = HeaderValue::from_str(&format!("Bearer {}", self.bearer_token))
            .map_err(|e| DriftError::LiveDiscovery(format!("invalid Azure Bearer token: {e}")))?;
        headers.insert(AUTHORIZATION, auth_val);

        let resp = self
            .http
            .post(&url)
            .headers(headers)
            .body(payload)
            .send()
            .await
            .map_err(|e| {
                DriftError::LiveDiscovery(format!("Azure Resource Graph POST `{url}` failed: {e}"))
            })?;

        if resp.status() != StatusCode::OK {
            let status = resp.status();
            let err_body = read_text_bounded(resp).await.unwrap_or_default();
            return Err(DriftError::LiveDiscovery(format!(
                "Azure Resource Graph `{url}` returned HTTP {status}: {err_body}"
            )));
        }

        let body = read_text_bounded(resp).await?;
        parse_cloud_inventory_json(&body)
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

    /// Queries `GET /apis/apps/v1/namespaces/{ns}/deployments`.
    pub async fn discover_deployments(
        &self,
        namespace: &str,
    ) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        validate_k8s_namespace(namespace)?;
        let url = format!(
            "{}/apis/apps/v1/namespaces/{namespace}/deployments",
            self.api_server_url
        );
        let body = bearer_get_json(&self.http, &url, &self.bearer_token, "Kubernetes API").await?;
        let root: Value = serde_json::from_str(&body)
            .map_err(|e| DriftError::InvalidInventoryJson(e.to_string()))?;
        let items = root.get("items").and_then(Value::as_array).ok_or_else(|| {
            DriftError::InvalidInventoryJson(
                "Kubernetes DeploymentList missing `items` array".to_string(),
            )
        })?;

        let mut out = Vec::with_capacity(items.len());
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
        Ok(out)
    }

    /// Queries `GET /api/v1/namespaces/{ns}/services`.
    pub async fn discover_services(
        &self,
        namespace: &str,
    ) -> Result<Vec<CloudResourceSnapshot>, DriftError> {
        validate_k8s_namespace(namespace)?;
        let url = format!(
            "{}/api/v1/namespaces/{namespace}/services",
            self.api_server_url
        );
        let body = bearer_get_json(&self.http, &url, &self.bearer_token, "Kubernetes API").await?;
        let root: Value = serde_json::from_str(&body)
            .map_err(|e| DriftError::InvalidInventoryJson(e.to_string()))?;
        let items = root.get("items").and_then(Value::as_array).ok_or_else(|| {
            DriftError::InvalidInventoryJson(
                "Kubernetes ServiceList missing `items` array".to_string(),
            )
        })?;

        let mut out = Vec::with_capacity(items.len());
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
        Ok(out)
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
    let auth_val = HeaderValue::from_str(&format!("Bearer {bearer_token}"))
        .map_err(|e| DriftError::LiveDiscovery(format!("invalid Bearer header: {e}")))?;
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, auth_val);

    let resp = http.get(url).headers(headers).send().await.map_err(|e| {
        DriftError::LiveDiscovery(format!("{provider_label} GET `{url}` failed: {e}"))
    })?;

    if resp.status() != StatusCode::OK {
        let status = resp.status();
        let err_body = read_text_bounded(resp).await.unwrap_or_default();
        return Err(DriftError::LiveDiscovery(format!(
            "{provider_label} `{url}` returned HTTP {status}: {err_body}"
        )));
    }

    read_text_bounded(resp).await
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
