//! Native AWS Aurora Copy-on-Write Fast-Clone client over HTTPS using pure-Rust
//! AWS Signature Version 4 (`AWS4-HMAC-SHA256`).
//!
//! Uses Aurora's native storage-layer CoW cloning (`RestoreDBClusterToPointInTime`
//! with `RestoreType=copy-on-write`) so PRs and developers can branch a multi-TB
//! Aurora cluster in seconds with zero local disk download and zero extra base copy.
//!
//! Safety guardrail: every cluster and instance created or deleted by this client
//! MUST carry the `makefast-fork-` identifier prefix, making it impossible to
//! accidentally delete or alter a production Aurora cluster.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ForkError;

type HmacSha256 = Hmac<Sha256>;

/// Mandatory prefix enforced on every Aurora clone cluster & writer instance managed
/// by Makefast. Any delete request targeting an identifier without this prefix is
/// rejected locally before any AWS API request is sent.
pub const AURORA_FORK_PREFIX: &str = "makefast-fork-";

const RDS_API_VERSION: &str = "2014-10-31";
const RDS_SERVICE_NAME: &str = "rds";

/// AWS SigV4 credentials (supports static keys or short-lived OIDC / IAM Role STS
/// credentials via `session_token`).
#[derive(Clone)]
pub struct AwsAuroraCredentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
}

impl std::fmt::Debug for AwsAuroraCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsAuroraCredentials")
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"[REDACTED]")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl AwsAuroraCredentials {
    /// Reads credentials from standard AWS environment variables (`AWS_ACCESS_KEY_ID`,
    /// `AWS_SECRET_ACCESS_KEY`, optional `AWS_SESSION_TOKEN`).
    pub fn from_env() -> Result<Self, ForkError> {
        let access_key_id = std::env::var("AWS_ACCESS_KEY_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ForkError::AuroraApi {
                status: 0,
                code: "MissingCredentials".to_string(),
                message: "AWS_ACCESS_KEY_ID is not set (configure an IAM role / OIDC or pass credentials)".to_string(),
            })?;
        let secret_access_key = std::env::var("AWS_SECRET_ACCESS_KEY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ForkError::AuroraApi {
                status: 0,
                code: "MissingCredentials".to_string(),
                message: "AWS_SECRET_ACCESS_KEY is not set".to_string(),
            })?;
        let session_token = std::env::var("AWS_SESSION_TOKEN")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Ok(Self {
            access_key_id,
            secret_access_key,
            session_token,
        })
    }
}

/// Request to create an AWS Aurora Copy-on-Write fast clone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuroraCloneRequest {
    /// Existing source Aurora DB cluster identifier (never modified).
    pub source_cluster_id: String,
    /// Short fork slug (e.g. `pr-42`); normalized to `makefast-fork-<slug>`.
    pub fork_id: String,
    /// Optional writer instance class (e.g. `db.serverless`, `db.t4g.medium`).
    /// When `Some`, Makefast creates a writer instance inside the cloned cluster.
    #[serde(default = "default_aurora_instance_class")]
    pub instance_class: Option<String>,
    /// Optional Aurora Serverless v2 minimum ACUs (e.g. `0.5`).
    #[serde(default)]
    pub serverless_min_acu: Option<f64>,
    /// Optional Aurora Serverless v2 maximum ACUs (e.g. `2.0`).
    #[serde(default)]
    pub serverless_max_acu: Option<f64>,
    /// Optional DB subnet group override for the clone.
    #[serde(default)]
    pub db_subnet_group_name: Option<String>,
    /// Optional VPC security group IDs for the clone.
    #[serde(default)]
    pub vpc_security_group_ids: Vec<String>,
    /// Optional KMS key ID/ARN for encrypted clusters.
    #[serde(default)]
    pub kms_key_id: Option<String>,
    /// Optional RFC 3339 point-in-time timestamp; when `None`, uses `UseLatestRestorableTime=true`.
    #[serde(default)]
    pub restore_to_time: Option<String>,
    /// Poll `DescribeDBClusters` until the clone reaches `available`.
    #[serde(default)]
    pub wait_until_available: bool,
    /// Maximum seconds to wait when `wait_until_available` is `true`.
    #[serde(default = "default_wait_timeout_secs")]
    pub wait_timeout_secs: u64,
}

fn default_aurora_instance_class() -> Option<String> {
    Some("db.serverless".to_string())
}

fn default_wait_timeout_secs() -> u64 {
    600
}

/// Live Aurora cluster state returned by `DescribeDBClusters` or `RestoreDBClusterToPointInTime`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuroraClusterInfo {
    pub cluster_id: String,
    pub cluster_arn: String,
    pub engine: String,
    pub status: String,
    pub endpoint: String,
    pub reader_endpoint: String,
    pub port: u16,
    pub member_instance_ids: Vec<String>,
}

/// Handle returned after creating an AWS Aurora fast clone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuroraCloneHandle {
    pub source_cluster_id: String,
    pub cluster_id: String,
    pub writer_instance_id: Option<String>,
    pub region: String,
    pub engine: String,
    pub status: String,
    pub endpoint: String,
    pub reader_endpoint: String,
    pub port: u16,
    pub cluster_arn: String,
    pub duration_ms: u64,
}

/// Report returned after deleting a `makefast-fork-*` Aurora clone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuroraDeleteReport {
    pub cluster_id: String,
    pub deleted_instances: Vec<String>,
    pub cluster_deleted: bool,
}

/// Normalizes a user-supplied fork slug into a valid RDS `makefast-fork-*` identifier
/// (lowercase ASCII letters, digits, and hyphens, max 63 chars).
pub fn normalize_aurora_clone_id(fork_id: &str) -> Result<String, ForkError> {
    let trimmed = fork_id.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return Err(ForkError::InvalidForkId(fork_id.to_string()));
    }
    let without_prefix = trimmed.strip_prefix(AURORA_FORK_PREFIX).unwrap_or(&trimmed);
    let sanitized: String = without_prefix
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string();

    if sanitized.is_empty() {
        return Err(ForkError::InvalidForkId(fork_id.to_string()));
    }
    let mut full = format!("{AURORA_FORK_PREFIX}{sanitized}");
    if full.len() > 63 {
        full.truncate(63);
        while full.ends_with('-') {
            full.pop();
        }
    }
    // Collapse double hyphens (RDS forbids `--` in DB cluster identifiers).
    while full.contains("--") {
        full = full.replace("--", "-");
    }
    if !full.starts_with(AURORA_FORK_PREFIX) || full.len() <= AURORA_FORK_PREFIX.len() {
        return Err(ForkError::InvalidForkId(fork_id.to_string()));
    }
    Ok(full)
}

/// Enforces the hard deletion guardrail: refuses any Aurora identifier that does not
/// carry the `makefast-fork-` prefix.
pub fn ensure_aurora_fork_prefix(cluster_id: &str) -> Result<(), ForkError> {
    if !cluster_id.starts_with(AURORA_FORK_PREFIX) || cluster_id.len() <= AURORA_FORK_PREFIX.len() {
        return Err(ForkError::AuroraApi {
            status: 400,
            code: "SafetyGuardrailBlocked".to_string(),
            message: format!(
                "refusing to delete Aurora resource `{cluster_id}`: Makefast only deletes resources prefixed with `{AURORA_FORK_PREFIX}`"
            ),
        });
    }
    Ok(())
}

/// AWS Aurora RDS Query API client with pure-Rust SigV4 signing.
pub struct AuroraCloneClient {
    region: String,
    endpoint_url: String,
    creds: AwsAuroraCredentials,
    http: reqwest::Client,
    poll_interval: Duration,
}

impl AuroraCloneClient {
    /// Creates a client pointing at `https://rds.<region>.amazonaws.com`.
    pub fn new(region: impl Into<String>, creds: AwsAuroraCredentials) -> Result<Self, ForkError> {
        let region = region.into().trim().to_string();
        if region.is_empty()
            || !region
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return Err(ForkError::AuroraApi {
                status: 0,
                code: "InvalidRegion".to_string(),
                message: format!("invalid AWS region `{region}`"),
            });
        }
        let endpoint_url = format!("https://rds.{region}.amazonaws.com/");
        Self::with_endpoint(region, endpoint_url, creds)
    }

    /// Creates a client with an explicit HTTPS endpoint URL (for VPC endpoints or TLS tests).
    pub fn with_endpoint(
        region: impl Into<String>,
        endpoint_url: impl Into<String>,
        creds: AwsAuroraCredentials,
    ) -> Result<Self, ForkError> {
        let region = region.into().trim().to_string();
        let endpoint_url = endpoint_url.into().trim().to_string();
        if !endpoint_url.starts_with("https://") {
            return Err(ForkError::AuroraApi {
                status: 0,
                code: "InsecureEndpoint".to_string(),
                message: format!("Aurora RDS endpoint must use https://, got `{endpoint_url}`"),
            });
        }
        let http = reqwest::Client::builder()
            .use_rustls_tls()
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| ForkError::AuroraApi {
                status: 0,
                code: "HttpClientInit".to_string(),
                message: e.to_string(),
            })?;
        Ok(Self {
            region,
            endpoint_url,
            creds,
            http,
            poll_interval: Duration::from_secs(5),
        })
    }

    /// Adds a custom root CA certificate PEM (e.g. corporate proxy or test TLS CA).
    pub fn with_root_certificate_pem(mut self, pem: &[u8]) -> Result<Self, ForkError> {
        let cert = reqwest::Certificate::from_pem(pem).map_err(|e| ForkError::AuroraApi {
            status: 0,
            code: "InvalidCaCert".to_string(),
            message: e.to_string(),
        })?;
        self.http = reqwest::Client::builder()
            .use_rustls_tls()
            .add_root_certificate(cert)
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| ForkError::AuroraApi {
                status: 0,
                code: "HttpClientInit".to_string(),
                message: e.to_string(),
            })?;
        Ok(self)
    }

    /// Overrides polling interval when waiting for cluster availability.
    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }

    /// Creates a native Copy-on-Write fast clone of `req.source_cluster_id`.
    pub async fn create_clone(
        &self,
        req: &AuroraCloneRequest,
    ) -> Result<AuroraCloneHandle, ForkError> {
        let started = Instant::now();
        let source = req.source_cluster_id.trim();
        if source.is_empty() {
            return Err(ForkError::AuroraApi {
                status: 400,
                code: "InvalidParameter".to_string(),
                message: "source_cluster_id must not be empty".to_string(),
            });
        }
        let clone_id = normalize_aurora_clone_id(&req.fork_id)?;

        let mut params = BTreeMap::new();
        params.insert(
            "Action".to_string(),
            "RestoreDBClusterToPointInTime".to_string(),
        );
        params.insert("Version".to_string(), RDS_API_VERSION.to_string());
        params.insert("SourceDBClusterIdentifier".to_string(), source.to_string());
        params.insert("DBClusterIdentifier".to_string(), clone_id.clone());
        params.insert("RestoreType".to_string(), "copy-on-write".to_string());
        params.insert("DeletionProtection".to_string(), "false".to_string());

        if let Some(ref ts) = req.restore_to_time {
            params.insert("RestoreToTime".to_string(), ts.trim().to_string());
        } else {
            params.insert("UseLatestRestorableTime".to_string(), "true".to_string());
        }
        if let Some(ref sg) = req.db_subnet_group_name {
            if !sg.trim().is_empty() {
                params.insert("DBSubnetGroupName".to_string(), sg.trim().to_string());
            }
        }
        for (idx, sg) in req.vpc_security_group_ids.iter().enumerate() {
            if !sg.trim().is_empty() {
                params.insert(
                    format!("VpcSecurityGroupIds.member.{}", idx + 1),
                    sg.trim().to_string(),
                );
            }
        }
        if let Some(ref kms) = req.kms_key_id {
            if !kms.trim().is_empty() {
                params.insert("KmsKeyId".to_string(), kms.trim().to_string());
            }
        }
        if let (Some(min_acu), Some(max_acu)) = (req.serverless_min_acu, req.serverless_max_acu) {
            params.insert(
                "ServerlessV2ScalingConfiguration.MinCapacity".to_string(),
                format!("{min_acu}"),
            );
            params.insert(
                "ServerlessV2ScalingConfiguration.MaxCapacity".to_string(),
                format!("{max_acu}"),
            );
        }

        // Tag every clone so least-privilege IAM policies can isolate Makefast clones strictly.
        params.insert("Tags.Tag.1.Key".to_string(), "ManagedBy".to_string());
        params.insert(
            "Tags.Tag.1.Value".to_string(),
            "makefast-aurora-clone".to_string(),
        );
        params.insert("Tags.Tag.2.Key".to_string(), "MakefastForkId".to_string());
        params.insert("Tags.Tag.2.Value".to_string(), req.fork_id.trim().to_string());
        params.insert("Tags.Tag.3.Key".to_string(), "SourceCluster".to_string());
        params.insert("Tags.Tag.3.Value".to_string(), source.to_string());

        let xml = self.send_signed_query(&params).await?;
        let mut info = parse_cluster_info_xml(&xml, &clone_id)?;

        // Optionally create a writer DB instance inside the cloned cluster.
        let writer_instance_id = if let Some(ref class) = req.instance_class {
            let trimmed_class = class.trim();
            if !trimmed_class.is_empty() {
                let mut inst_id = format!("{clone_id}-writer");
                if inst_id.len() > 63 {
                    inst_id.truncate(63);
                    while inst_id.ends_with('-') {
                        inst_id.pop();
                    }
                }
                let mut iparams = BTreeMap::new();
                iparams.insert("Action".to_string(), "CreateDBInstance".to_string());
                iparams.insert("Version".to_string(), RDS_API_VERSION.to_string());
                iparams.insert("DBInstanceIdentifier".to_string(), inst_id.clone());
                iparams.insert("DBClusterIdentifier".to_string(), clone_id.clone());
                iparams.insert("DBInstanceClass".to_string(), trimmed_class.to_string());
                iparams.insert(
                    "Engine".to_string(),
                    if info.engine.is_empty() {
                        "aurora-postgresql".to_string()
                    } else {
                        info.engine.clone()
                    },
                );
                iparams.insert("PubliclyAccessible".to_string(), "false".to_string());
                iparams.insert("Tags.Tag.1.Key".to_string(), "ManagedBy".to_string());
                iparams.insert(
                    "Tags.Tag.1.Value".to_string(),
                    "makefast-aurora-clone".to_string(),
                );
                let _ = self.send_signed_query(&iparams).await?;
                Some(inst_id)
            } else {
                None
            }
        } else {
            None
        };

        if req.wait_until_available {
            let deadline = Instant::now() + Duration::from_secs(req.wait_timeout_secs.max(1));
            while info.status != "available" {
                if Instant::now() >= deadline {
                    return Err(ForkError::AuroraApi {
                        status: 408,
                        code: "CloneWaitTimeout".to_string(),
                        message: format!(
                            "Aurora clone `{clone_id}` still in status `{}` after {}s",
                            info.status, req.wait_timeout_secs
                        ),
                    });
                }
                tokio::time::sleep(self.poll_interval).await;
                info = self.describe_cluster(&clone_id).await?;
            }
        }

        Ok(AuroraCloneHandle {
            source_cluster_id: source.to_string(),
            cluster_id: info.cluster_id,
            writer_instance_id,
            region: self.region.clone(),
            engine: info.engine,
            status: info.status,
            endpoint: info.endpoint,
            reader_endpoint: info.reader_endpoint,
            port: info.port,
            cluster_arn: info.cluster_arn,
            duration_ms: started.elapsed().as_millis() as u64,
        })
    }

    /// Describes a live Aurora cluster (`DescribeDBClusters`).
    pub async fn describe_cluster(&self, cluster_id: &str) -> Result<AuroraClusterInfo, ForkError> {
        let mut params = BTreeMap::new();
        params.insert("Action".to_string(), "DescribeDBClusters".to_string());
        params.insert("Version".to_string(), RDS_API_VERSION.to_string());
        params.insert(
            "DBClusterIdentifier".to_string(),
            cluster_id.trim().to_string(),
        );
        let xml = self.send_signed_query(&params).await?;
        parse_cluster_info_xml(&xml, cluster_id.trim())
    }

    /// Deletes a `makefast-fork-*` Aurora clone and all its member DB instances.
    /// Hard-refuses any cluster ID that does not start with `makefast-fork-`.
    pub async fn delete_clone(&self, fork_or_cluster_id: &str) -> Result<AuroraDeleteReport, ForkError> {
        let trimmed = fork_or_cluster_id.trim();
        ensure_aurora_fork_prefix(trimmed)?;

        let info = self.describe_cluster(trimmed).await?;
        let mut deleted_instances = Vec::new();
        for inst in &info.member_instance_ids {
            ensure_aurora_fork_prefix(inst)?;
            let mut iparams = BTreeMap::new();
            iparams.insert("Action".to_string(), "DeleteDBInstance".to_string());
            iparams.insert("Version".to_string(), RDS_API_VERSION.to_string());
            iparams.insert("DBInstanceIdentifier".to_string(), inst.clone());
            iparams.insert("SkipFinalSnapshot".to_string(), "true".to_string());
            let _ = self.send_signed_query(&iparams).await?;
            deleted_instances.push(inst.clone());
        }

        let mut cparams = BTreeMap::new();
        cparams.insert("Action".to_string(), "DeleteDBCluster".to_string());
        cparams.insert("Version".to_string(), RDS_API_VERSION.to_string());
        cparams.insert("DBClusterIdentifier".to_string(), trimmed.to_string());
        cparams.insert("SkipFinalSnapshot".to_string(), "true".to_string());
        let _ = self.send_signed_query(&cparams).await?;

        Ok(AuroraDeleteReport {
            cluster_id: trimmed.to_string(),
            deleted_instances,
            cluster_deleted: true,
        })
    }

    async fn send_signed_query(
        &self,
        params: &BTreeMap<String, String>,
    ) -> Result<String, ForkError> {
        let body = encode_form_params(params);
        let now = Utc::now();
        let signed = sign_aws_rds_sigv4(
            &self.endpoint_url,
            &self.region,
            &self.creds,
            body.as_bytes(),
            now,
        )?;

        let mut headers = HeaderMap::new();
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded; charset=utf-8"),
        );
        headers.insert(
            "x-amz-date",
            HeaderValue::from_str(&signed.amz_date).map_err(|e| ForkError::AuroraApi {
                status: 0,
                code: "HeaderError".to_string(),
                message: e.to_string(),
            })?,
        );
        headers.insert(
            "x-amz-content-sha256",
            HeaderValue::from_str(&signed.payload_sha256).map_err(|e| ForkError::AuroraApi {
                status: 0,
                code: "HeaderError".to_string(),
                message: e.to_string(),
            })?,
        );
        if let Some(ref st) = signed.security_token {
            headers.insert(
                "x-amz-security-token",
                HeaderValue::from_str(st).map_err(|e| ForkError::AuroraApi {
                    status: 0,
                    code: "HeaderError".to_string(),
                    message: e.to_string(),
                })?,
            );
        }
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&signed.authorization).map_err(|e| ForkError::AuroraApi {
                status: 0,
                code: "HeaderError".to_string(),
                message: e.to_string(),
            })?,
        );

        let resp = self
            .http
            .post(&self.endpoint_url)
            .headers(headers)
            .body(body)
            .send()
            .await
            .map_err(|e| ForkError::AuroraApi {
                status: 0,
                code: "TransportError".to_string(),
                message: e.to_string(),
            })?;

        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        if !(200..300).contains(&status) {
            let code = extract_xml_tag(&text, "Code").unwrap_or_else(|| "AwsRdsError".to_string());
            let message = extract_xml_tag(&text, "Message")
                .unwrap_or_else(|| text.chars().take(400).collect());
            return Err(ForkError::AuroraApi {
                status,
                code,
                message,
            });
        }
        Ok(text)
    }
}

/// Signed AWS Signature Version 4 headers for an RDS Query API `POST`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsRdsSigV4Headers {
    pub authorization: String,
    pub amz_date: String,
    pub payload_sha256: String,
    pub security_token: Option<String>,
}

/// Computes AWS Signature Version 4 (`AWS4-HMAC-SHA256`) headers for an RDS Query API POST.
pub fn sign_aws_rds_sigv4(
    endpoint_url: &str,
    region: &str,
    creds: &AwsAuroraCredentials,
    body: &[u8],
    now: DateTime<Utc>,
) -> Result<AwsRdsSigV4Headers, ForkError> {
    let parsed = reqwest::Url::parse(endpoint_url).map_err(|e| ForkError::AuroraApi {
        status: 0,
        code: "InvalidUrl".to_string(),
        message: e.to_string(),
    })?;
    let host = match parsed.port() {
        Some(p) => format!("{}:{p}", parsed.host_str().unwrap_or("")),
        None => parsed.host_str().unwrap_or("").to_string(),
    };
    let canonical_uri = if parsed.path().is_empty() {
        "/".to_string()
    } else {
        parsed.path().to_string()
    };

    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    let payload_sha256 = hex::encode(Sha256::digest(body));

    let mut header_map = BTreeMap::new();
    header_map.insert(
        "content-type",
        "application/x-www-form-urlencoded; charset=utf-8".to_string(),
    );
    header_map.insert("host", host);
    header_map.insert("x-amz-content-sha256", payload_sha256.clone());
    header_map.insert("x-amz-date", amz_date.clone());
    if let Some(ref tok) = creds.session_token {
        header_map.insert("x-amz-security-token", tok.clone());
    }

    let canonical_headers: String = header_map
        .iter()
        .map(|(k, v)| format!("{k}:{}\n", v.trim()))
        .collect();
    let signed_headers: String = header_map.keys().copied().collect::<Vec<_>>().join(";");

    let canonical_request = format!(
        "POST\n{canonical_uri}\n\n{canonical_headers}\n{signed_headers}\n{payload_sha256}"
    );
    let canonical_hash = hex::encode(Sha256::digest(canonical_request.as_bytes()));

    let credential_scope = format!("{date_stamp}/{region}/{RDS_SERVICE_NAME}/aws4_request");
    let string_to_sign =
        format!("AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{canonical_hash}");

    let k_date = hmac_sha256(
        format!("AWS4{}", creds.secret_access_key).as_bytes(),
        date_stamp.as_bytes(),
    );
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, RDS_SERVICE_NAME.as_bytes());
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}",
        creds.access_key_id
    );

    Ok(AwsRdsSigV4Headers {
        authorization,
        amz_date,
        payload_sha256,
        security_token: creds.session_token.clone(),
    })
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC key accepts any length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn percent_encode_aws(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

fn encode_form_params(params: &BTreeMap<String, String>) -> String {
    params
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode_aws(k), percent_encode_aws(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(xml[start..end].trim().to_string())
}

fn extract_all_xml_tags(xml: &str, tag: &str) -> Vec<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut results = Vec::new();
    let mut cursor = 0;
    while let Some(rel) = xml[cursor..].find(&open) {
        let start = cursor + rel + open.len();
        if let Some(end_rel) = xml[start..].find(&close) {
            let end = start + end_rel;
            let val = xml[start..end].trim().to_string();
            if !val.is_empty() {
                results.push(val);
            }
            cursor = end + close.len();
        } else {
            break;
        }
    }
    results
}

fn parse_cluster_info_xml(xml: &str, fallback_id: &str) -> Result<AuroraClusterInfo, ForkError> {
    let cluster_id =
        extract_xml_tag(xml, "DBClusterIdentifier").unwrap_or_else(|| fallback_id.to_string());
    let cluster_arn = extract_xml_tag(xml, "DBClusterArn").unwrap_or_default();
    let engine = extract_xml_tag(xml, "Engine").unwrap_or_else(|| "aurora-postgresql".to_string());
    let status = extract_xml_tag(xml, "Status").unwrap_or_else(|| "creating".to_string());
    let endpoint = extract_xml_tag(xml, "Endpoint").unwrap_or_default();
    let reader_endpoint = extract_xml_tag(xml, "ReaderEndpoint").unwrap_or_default();
    let port = extract_xml_tag(xml, "Port")
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(5432);
    let member_instance_ids = extract_all_xml_tags(xml, "DBInstanceIdentifier");

    Ok(AuroraClusterInfo {
        cluster_id,
        cluster_arn,
        engine,
        status,
        endpoint,
        reader_endpoint,
        port,
        member_instance_ids,
    })
}
