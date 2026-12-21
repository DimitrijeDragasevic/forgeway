//! Local in-memory and CoW directory-persisted 9-service AWS Emulator (`AwsEmulatorServer`)
//! standing in for S3, SQS, DynamoDB, STS, KMS (real AES-256-GCM), Secrets Manager,
//! SSM Parameter Store, IAM, and EventBridge over HTTP/1.1 with zero cloud account required
//! (`product-plan.md §3.8 & §7 Slice 9`).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::convert::Infallible;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use aes_gcm::aead::rand_core::RngCore;
use aes_gcm::aead::{Aead, KeyInit, OsRng, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::engine::general_purpose::{STANDARD as BASE64_STD, URL_SAFE_NO_PAD};
use base64::Engine;
use bytes::Bytes;
use chrono::{Duration as ChronoDuration, SecondsFormat, Utc};
use http::{header, HeaderMap, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use mf_protocol::{now_utc_rfc3339, sha256_hex, AwsEmulatorServiceMetric, AwsEmulatorStatus};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch, Semaphore};
use tokio::task::{JoinHandle, JoinSet};

use crate::gateway::{parse_query_param, percent_decode, percent_decode_path};
use crate::TelemetryError;

/// Maximum permitted HTTP request body size on [`AwsEmulatorServer`] (16 MiB).
pub const MAX_AWS_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Maximum concurrent active connections accepted by [`AwsEmulatorServer`].
const MAX_CONCURRENT_AWS_CONNS: usize = 256;

/// Maximum time allowed for a client to finish sending HTTP/1.1 request headers.
const AWS_HEADER_READ_TIMEOUT: Duration = Duration::from_secs(15);

/// Maximum size permitted for `s3_manifest.json` when loading a snapshot (32 MiB).
const MAX_PERSISTED_MANIFEST_BYTES: u64 = 32 * 1024 * 1024;

/// Maximum size permitted for a single persisted S3 blob when loading a snapshot (64 MiB).
const MAX_PERSISTED_BLOB_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum cumulative bytes permitted across all persisted S3 blobs in one snapshot load (256 MiB).
const MAX_PERSISTED_TOTAL_BLOB_BYTES: u64 = 256 * 1024 * 1024;

/// Maximum plaintext size permitted by AWS KMS `Encrypt` API (4 KiB).
const MAX_KMS_ENCRYPT_PLAINTEXT_BYTES: usize = 4_096;

const AWS_LOCAL_ACCOUNT_ID: &str = "000000000000";
const AWS_LOCAL_REGION: &str = "us-east-1";

static AWS_REQ_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
struct S3ObjectEntry {
    body: Bytes,
    content_type: String,
    etag: String,
    sha256: String,
    last_modified: String,
}

#[derive(Debug, Clone, Default)]
struct S3BucketState {
    created_at_utc: String,
    objects: BTreeMap<String, S3ObjectEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedS3ObjectMeta {
    key: String,
    content_type: String,
    etag: String,
    sha256: String,
    size: usize,
    last_modified: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedS3BucketMeta {
    name: String,
    created_at_utc: String,
    objects: Vec<PersistedS3ObjectMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedS3Manifest {
    version: u32,
    buckets: Vec<PersistedS3BucketMeta>,
    #[serde(default)]
    kms_keys: BTreeMap<String, KmsKeyRecord>,
    #[serde(default)]
    kms_aliases: BTreeMap<String, String>,
    #[serde(default)]
    default_ssm_kms_key_id: Option<String>,
    #[serde(default)]
    default_secrets_kms_key_id: Option<String>,
    #[serde(default)]
    secrets: BTreeMap<String, SecretRecord>,
    #[serde(default)]
    ssm_parameters: BTreeMap<String, SsmParameterRecord>,
    #[serde(default)]
    iam_roles: BTreeMap<String, IamRoleRecord>,
    #[serde(default)]
    eventbridge_events: Vec<EventBridgeRecord>,
    #[serde(default)]
    dynamo_tables: Vec<PersistedDynamoTable>,
    #[serde(default)]
    sqs_queues: Vec<SqsQueueState>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SqsMessageEntry {
    message_id: String,
    body: String,
    md5_of_body: String,
    message_group_id: Option<String>,
    receipt_handle: Option<String>,
    invisible_until_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SqsQueueState {
    name: String,
    is_fifo: bool,
    content_based_dedup: bool,
    seen_dedup_ids: BTreeSet<String>,
    messages: VecDeque<SqsMessageEntry>,
}

#[derive(Debug, Clone)]
struct DynamoTableState {
    table_name: String,
    partition_key: String,
    sort_key: Option<String>,
    created_epoch_secs: i64,
    items: BTreeMap<(String, String), Map<String, Value>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedDynamoItem {
    pk: String,
    sk: String,
    attributes: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedDynamoTable {
    table_name: String,
    partition_key: String,
    sort_key: Option<String>,
    created_epoch_secs: i64,
    items: Vec<PersistedDynamoItem>,
}

#[derive(Clone, Serialize, Deserialize)]
struct KmsKeyRecord {
    key_id: String,
    arn: String,
    description: String,
    created_epoch_secs: i64,
    enabled: bool,
    /// Hex-encoded 256-bit (32-byte) AES-256-GCM symmetric key material.
    raw_key_hex: String,
}

impl std::fmt::Debug for KmsKeyRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KmsKeyRecord")
            .field("key_id", &self.key_id)
            .field("arn", &self.arn)
            .field("description", &self.description)
            .field("created_epoch_secs", &self.created_epoch_secs)
            .field("enabled", &self.enabled)
            .field("raw_key_hex", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SecretVersionRecord {
    version_id: String,
    /// KMS-encrypted (`MFKMS1` AES-256-GCM envelope) secret bytes encoded as standard Base64.
    ciphertext_b64: String,
    is_binary: bool,
    version_stages: Vec<String>,
    created_epoch_secs: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SecretRecord {
    name: String,
    arn: String,
    description: Option<String>,
    kms_key_id: String,
    created_epoch_secs: i64,
    last_changed_epoch_secs: i64,
    versions: BTreeMap<String, SecretVersionRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SsmParameterRecord {
    name: String,
    param_type: String,
    /// Plaintext for `String` / `StringList`, or Base64 KMS AES-256-GCM ciphertext for `SecureString`.
    stored_value: String,
    kms_key_id: Option<String>,
    version: u64,
    last_modified_epoch_secs: i64,
    description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IamRoleRecord {
    role_name: String,
    role_id: String,
    arn: String,
    path: String,
    assume_role_policy_document: String,
    description: Option<String>,
    created_at_utc: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EventBridgeRecord {
    event_id: String,
    source: String,
    detail_type: String,
    detail: String,
    event_bus_name: String,
    #[serde(default)]
    resources: Vec<String>,
    time_utc: String,
}

#[derive(Default)]
struct EmulatorState {
    s3_buckets: BTreeMap<String, S3BucketState>,
    sqs_queues: BTreeMap<String, SqsQueueState>,
    dynamo_tables: BTreeMap<String, DynamoTableState>,
    kms_keys: BTreeMap<String, KmsKeyRecord>,
    kms_aliases: BTreeMap<String, String>,
    default_ssm_kms_key_id: Option<String>,
    default_secrets_kms_key_id: Option<String>,
    secrets: BTreeMap<String, SecretRecord>,
    ssm_parameters: BTreeMap<String, SsmParameterRecord>,
    iam_roles: BTreeMap<String, IamRoleRecord>,
    eventbridge_events: Vec<EventBridgeRecord>,
}

#[derive(Default)]
struct EmulatorMetrics {
    req_s3: AtomicU64,
    req_sqs: AtomicU64,
    req_dynamodb: AtomicU64,
    req_sts: AtomicU64,
    req_kms: AtomicU64,
    req_secretsmanager: AtomicU64,
    req_ssm: AtomicU64,
    req_iam: AtomicU64,
    req_events: AtomicU64,
    total_requests: AtomicU64,
    total_errors: AtomicU64,
    snapshot_count: AtomicU64,
    sts_assumed_sessions: AtomicU64,
}

impl EmulatorMetrics {
    fn record_service(&self, service: &str, is_error: bool) {
        self.total_requests.fetch_add(1, Ordering::Relaxed);
        if is_error {
            self.total_errors.fetch_add(1, Ordering::Relaxed);
        }
        match service {
            "s3" => {
                self.req_s3.fetch_add(1, Ordering::Relaxed);
            }
            "sqs" => {
                self.req_sqs.fetch_add(1, Ordering::Relaxed);
            }
            "dynamodb" => {
                self.req_dynamodb.fetch_add(1, Ordering::Relaxed);
            }
            "sts" => {
                self.req_sts.fetch_add(1, Ordering::Relaxed);
            }
            "kms" => {
                self.req_kms.fetch_add(1, Ordering::Relaxed);
            }
            "secretsmanager" => {
                self.req_secretsmanager.fetch_add(1, Ordering::Relaxed);
            }
            "ssm" => {
                self.req_ssm.fetch_add(1, Ordering::Relaxed);
            }
            "iam" => {
                self.req_iam.fetch_add(1, Ordering::Relaxed);
            }
            "events" => {
                self.req_events.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
    }
}

/// Local AWS HTTP/1.1 emulator supporting S3 (with CoW-friendly directory snapshots),
/// SQS (JSON `AmazonSQS.*` and Query/Form `Action=*`), DynamoDB (`DynamoDB_20120810.*`),
/// STS, KMS (AES-256-GCM), Secrets Manager, SSM Parameter Store, IAM, and EventBridge.
pub struct AwsEmulatorServer {
    state: Mutex<EmulatorState>,
    region: String,
    status_file: Option<PathBuf>,
    endpoint: Mutex<String>,
    running: AtomicBool,
    metrics: EmulatorMetrics,
}

impl Default for AwsEmulatorServer {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for AwsEmulatorServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsEmulatorServer")
            .field("region", &self.region)
            .finish_non_exhaustive()
    }
}

impl AwsEmulatorServer {
    /// Creates an empty in-memory [`AwsEmulatorServer`].
    pub fn new() -> Self {
        Self {
            state: Mutex::new(EmulatorState::default()),
            region: AWS_LOCAL_REGION.to_string(),
            status_file: None,
            endpoint: Mutex::new(String::new()),
            running: AtomicBool::new(false),
            metrics: EmulatorMetrics::default(),
        }
    }

    /// Configures the emulated AWS region (defaults to `"us-east-1"`).
    pub fn with_region(mut self, region: impl Into<String>) -> Self {
        let trimmed = region.into().trim().to_string();
        if !trimmed.is_empty() {
            self.region = trimmed;
        }
        self
    }

    /// Returns the configured emulated AWS region.
    pub fn region(&self) -> &str {
        &self.region
    }

    /// Configures a status JSON file (e.g. `.makefast/aws-emulator-status.json`) persisted
    /// automatically on startup, snapshot/save, periodically while running, and on shutdown.
    pub fn with_status_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.status_file = Some(path.into());
        self
    }

    /// Creates an [`AwsEmulatorServer`] initialized from a directory snapshot written by
    /// [`Self::snapshot_to_dir`].
    pub fn open_from_dir<P: AsRef<Path>>(dir: P) -> Result<Self, TelemetryError> {
        let server = Self::new();
        server.load_from_dir(dir)?;
        Ok(server)
    }

    /// Returns a live [`AwsEmulatorStatus`] snapshot with real resource & request counts
    /// across all 9 emulated AWS services.
    pub fn status(&self) -> AwsEmulatorStatus {
        let endpoint = match self.endpoint.lock() {
            Ok(g) => g.clone(),
            Err(p) => p.into_inner().clone(),
        };
        let (
            s3_buckets,
            s3_objects,
            sqs_queues,
            sqs_messages,
            ddb_tables,
            ddb_items,
            kms_keys,
            kms_aliases,
            secrets_count,
            ssm_params,
            iam_roles,
            eb_events,
        ) = match self.state.lock() {
            Ok(guard) => {
                let s3_b = guard.s3_buckets.len() as u64;
                let s3_o: u64 = guard
                    .s3_buckets
                    .values()
                    .map(|b| b.objects.len() as u64)
                    .sum();
                let sqs_q = guard.sqs_queues.len() as u64;
                let sqs_m: u64 = guard
                    .sqs_queues
                    .values()
                    .map(|q| q.messages.len() as u64)
                    .sum();
                let ddb_t = guard.dynamo_tables.len() as u64;
                let ddb_i: u64 = guard
                    .dynamo_tables
                    .values()
                    .map(|t| t.items.len() as u64)
                    .sum();
                (
                    s3_b,
                    s3_o,
                    sqs_q,
                    sqs_m,
                    ddb_t,
                    ddb_i,
                    guard.kms_keys.len() as u64,
                    guard.kms_aliases.len() as u64,
                    guard.secrets.len() as u64,
                    guard.ssm_parameters.len() as u64,
                    guard.iam_roles.len() as u64,
                    guard.eventbridge_events.len() as u64,
                )
            }
            Err(_) => (0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0),
        };

        let sts_assumed = self.metrics.sts_assumed_sessions.load(Ordering::Relaxed);
        let sts_identities = 1u64.saturating_add(sts_assumed);

        let services = vec![
            AwsEmulatorServiceMetric {
                service: "s3".to_string(),
                resources: s3_buckets,
                requests: self.metrics.req_s3.load(Ordering::Relaxed),
                detail: format!("{s3_buckets} buckets, {s3_objects} objects"),
            },
            AwsEmulatorServiceMetric {
                service: "sqs".to_string(),
                resources: sqs_queues,
                requests: self.metrics.req_sqs.load(Ordering::Relaxed),
                detail: format!("{sqs_queues} queues, {sqs_messages} messages"),
            },
            AwsEmulatorServiceMetric {
                service: "dynamodb".to_string(),
                resources: ddb_tables,
                requests: self.metrics.req_dynamodb.load(Ordering::Relaxed),
                detail: format!("{ddb_tables} tables, {ddb_items} items"),
            },
            AwsEmulatorServiceMetric {
                service: "sts".to_string(),
                resources: sts_identities,
                requests: self.metrics.req_sts.load(Ordering::Relaxed),
                detail: format!("{sts_identities} identities ({sts_assumed} assumed)"),
            },
            AwsEmulatorServiceMetric {
                service: "kms".to_string(),
                resources: kms_keys,
                requests: self.metrics.req_kms.load(Ordering::Relaxed),
                detail: format!("{kms_keys} keys, {kms_aliases} aliases"),
            },
            AwsEmulatorServiceMetric {
                service: "secretsmanager".to_string(),
                resources: secrets_count,
                requests: self.metrics.req_secretsmanager.load(Ordering::Relaxed),
                detail: format!("{secrets_count} secrets"),
            },
            AwsEmulatorServiceMetric {
                service: "ssm".to_string(),
                resources: ssm_params,
                requests: self.metrics.req_ssm.load(Ordering::Relaxed),
                detail: format!("{ssm_params} parameters"),
            },
            AwsEmulatorServiceMetric {
                service: "iam".to_string(),
                resources: iam_roles,
                requests: self.metrics.req_iam.load(Ordering::Relaxed),
                detail: format!("{iam_roles} roles"),
            },
            AwsEmulatorServiceMetric {
                service: "events".to_string(),
                resources: eb_events,
                requests: self.metrics.req_events.load(Ordering::Relaxed),
                detail: format!("{eb_events} events"),
            },
        ];

        AwsEmulatorStatus {
            running: self.running.load(Ordering::Relaxed),
            endpoint,
            region: self.region.clone(),
            updated_at_utc: now_utc_rfc3339(),
            total_requests: self.metrics.total_requests.load(Ordering::Relaxed),
            total_errors: self.metrics.total_errors.load(Ordering::Relaxed),
            snapshot_count: self.metrics.snapshot_count.load(Ordering::Relaxed),
            services,
        }
    }

    /// Atomically persists the current 9-service [`AwsEmulatorStatus`] JSON to `path`.
    pub fn save_status_file(&self, path: &Path) -> Result<(), TelemetryError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        reject_symlink_path(path)?;
        let payload = serde_json::to_vec_pretty(&self.status())?;
        write_atomic_private_file(path, &payload)
    }

    fn flush_configured_status_file(&self) {
        if let Some(ref path) = self.status_file {
            let _ = self.save_status_file(path);
        }
    }

    fn lock_state(&self) -> Result<MutexGuard<'_, EmulatorState>, TelemetryError> {
        self.state
            .lock()
            .map_err(|e| TelemetryError::LockPoisoned(e.to_string()))
    }

    /// Saves the complete 9-service emulator state (S3 buckets/blobs, KMS AES-256-GCM keys,
    /// Secrets Manager secrets, SSM `SecureString` parameters, DynamoDB tables, SQS queues,
    /// IAM roles, and EventBridge events) into `dir`.
    pub fn save_to_dir<P: AsRef<Path>>(&self, dir: P) -> Result<(), TelemetryError> {
        self.snapshot_to_dir(dir)
    }

    /// Snapshots all S3 buckets/objects and emulator service state into `dir`
    /// (`s3_manifest.json` + content-addressed `blobs/<sha256>.bin`) so state can be CoW-forked
    /// alongside databases.
    pub fn snapshot_to_dir<P: AsRef<Path>>(&self, dir: P) -> Result<(), TelemetryError> {
        let root = dir.as_ref();
        reject_symlink_path(root)?;

        let blobs_dir = root.join("blobs");
        fs::create_dir_all(&blobs_dir)?;
        reject_symlink_path(&blobs_dir)?;

        let (
            snapshot_buckets,
            kms_keys,
            kms_aliases,
            default_ssm_kms_key_id,
            default_secrets_kms_key_id,
            secrets,
            ssm_parameters,
            iam_roles,
            eventbridge_events,
            dynamo_tables,
            sqs_queues,
        ) = {
            let guard = self.lock_state()?;
            let buckets: Vec<(String, S3BucketState)> = guard
                .s3_buckets
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let ddb: Vec<PersistedDynamoTable> = guard
                .dynamo_tables
                .values()
                .map(|t| PersistedDynamoTable {
                    table_name: t.table_name.clone(),
                    partition_key: t.partition_key.clone(),
                    sort_key: t.sort_key.clone(),
                    created_epoch_secs: t.created_epoch_secs,
                    items: t
                        .items
                        .iter()
                        .map(|((pk, sk), attrs)| PersistedDynamoItem {
                            pk: pk.clone(),
                            sk: sk.clone(),
                            attributes: attrs.clone(),
                        })
                        .collect(),
                })
                .collect();
            let sqs: Vec<SqsQueueState> = guard.sqs_queues.values().cloned().collect();
            (
                buckets,
                guard.kms_keys.clone(),
                guard.kms_aliases.clone(),
                guard.default_ssm_kms_key_id.clone(),
                guard.default_secrets_kms_key_id.clone(),
                guard.secrets.clone(),
                guard.ssm_parameters.clone(),
                guard.iam_roles.clone(),
                guard.eventbridge_events.clone(),
                ddb,
                sqs,
            )
        };

        let mut written_blobs = BTreeSet::new();
        let mut manifest_buckets = Vec::with_capacity(snapshot_buckets.len());

        for (bucket_name, bucket_state) in snapshot_buckets {
            let mut obj_metas = Vec::with_capacity(bucket_state.objects.len());
            for (key, obj) in bucket_state.objects {
                if written_blobs.insert(obj.sha256.clone()) {
                    let blob_path = blobs_dir.join(format!("{}.bin", obj.sha256));
                    reject_symlink_path(&blob_path)?;
                    if !blob_path.exists() {
                        write_atomic_private_file(&blob_path, &obj.body)?;
                    }
                }
                obj_metas.push(PersistedS3ObjectMeta {
                    key,
                    content_type: obj.content_type,
                    etag: obj.etag,
                    sha256: obj.sha256,
                    size: obj.body.len(),
                    last_modified: obj.last_modified,
                });
            }
            manifest_buckets.push(PersistedS3BucketMeta {
                name: bucket_name,
                created_at_utc: bucket_state.created_at_utc,
                objects: obj_metas,
            });
        }

        let manifest = PersistedS3Manifest {
            version: 2,
            buckets: manifest_buckets,
            kms_keys,
            kms_aliases,
            default_ssm_kms_key_id,
            default_secrets_kms_key_id,
            secrets,
            ssm_parameters,
            iam_roles,
            eventbridge_events,
            dynamo_tables,
            sqs_queues,
        };
        let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
        let dst_manifest = root.join("s3_manifest.json");
        write_atomic_private_file(&dst_manifest, &manifest_bytes)?;
        self.metrics.snapshot_count.fetch_add(1, Ordering::Relaxed);
        self.flush_configured_status_file();
        Ok(())
    }

    /// Loads S3 buckets/objects and persisted service state from a snapshot directory written by
    /// [`Self::snapshot_to_dir`] or [`Self::save_to_dir`].
    pub fn load_from_dir<P: AsRef<Path>>(&self, dir: P) -> Result<(), TelemetryError> {
        let root = dir.as_ref();
        reject_symlink_path(root)?;

        let manifest_path = root.join("s3_manifest.json");
        reject_symlink_path(&manifest_path)?;
        if !manifest_path.exists() {
            return Err(TelemetryError::NotFound(format!(
                "S3 snapshot manifest not found at `{}`",
                manifest_path.display()
            )));
        }

        let raw_manifest = read_bounded_regular_file(&manifest_path, MAX_PERSISTED_MANIFEST_BYTES)?;
        let manifest: PersistedS3Manifest = serde_json::from_slice(&raw_manifest)?;
        let blobs_dir = root.join("blobs");
        reject_symlink_path(&blobs_dir)?;

        let mut total_blob_bytes: u64 = 0;
        let mut loaded_buckets = BTreeMap::new();
        for bucket_meta in manifest.buckets {
            let mut objects = BTreeMap::new();
            for obj_meta in bucket_meta.objects {
                if !is_hex_sha256(&obj_meta.sha256) {
                    return Err(TelemetryError::InvalidPayload(format!(
                        "invalid blob sha256 `{}` in S3 manifest",
                        obj_meta.sha256
                    )));
                }
                let blob_path = blobs_dir.join(format!("{}.bin", obj_meta.sha256));
                let remaining_total = MAX_PERSISTED_TOTAL_BLOB_BYTES
                    .checked_sub(total_blob_bytes)
                    .ok_or_else(|| {
                        TelemetryError::PayloadTooLarge(format!(
                            "S3 snapshot total blob bytes exceed {MAX_PERSISTED_TOTAL_BLOB_BYTES} byte limit"
                        ))
                    })?;
                let blob_limit = MAX_PERSISTED_BLOB_BYTES.min(remaining_total);
                let data = read_bounded_regular_file(&blob_path, blob_limit)?;
                total_blob_bytes = total_blob_bytes.saturating_add(data.len() as u64);
                let actual_sha = sha256_hex(&data);
                if actual_sha != obj_meta.sha256 {
                    return Err(TelemetryError::InvalidPayload(format!(
                        "S3 snapshot blob integrity mismatch for key `{}`: expected {}, got {}",
                        obj_meta.key, obj_meta.sha256, actual_sha
                    )));
                }
                objects.insert(
                    obj_meta.key,
                    S3ObjectEntry {
                        body: Bytes::from(data),
                        content_type: obj_meta.content_type,
                        etag: obj_meta.etag,
                        sha256: obj_meta.sha256,
                        last_modified: obj_meta.last_modified,
                    },
                );
            }
            loaded_buckets.insert(
                bucket_meta.name,
                S3BucketState {
                    created_at_utc: bucket_meta.created_at_utc,
                    objects,
                },
            );
        }

        let mut loaded_dynamo = BTreeMap::new();
        for ddb in manifest.dynamo_tables {
            let mut items = BTreeMap::new();
            for item in ddb.items {
                items.insert((item.pk, item.sk), item.attributes);
            }
            loaded_dynamo.insert(
                ddb.table_name.clone(),
                DynamoTableState {
                    table_name: ddb.table_name,
                    partition_key: ddb.partition_key,
                    sort_key: ddb.sort_key,
                    created_epoch_secs: ddb.created_epoch_secs,
                    items,
                },
            );
        }

        let mut loaded_sqs = BTreeMap::new();
        for q in manifest.sqs_queues {
            loaded_sqs.insert(q.name.clone(), q);
        }

        let mut guard = self.lock_state()?;
        guard.s3_buckets = loaded_buckets;
        guard.kms_keys = manifest.kms_keys;
        guard.kms_aliases = manifest.kms_aliases;
        guard.default_ssm_kms_key_id = manifest.default_ssm_kms_key_id;
        guard.default_secrets_kms_key_id = manifest.default_secrets_kms_key_id;
        guard.secrets = manifest.secrets;
        guard.ssm_parameters = manifest.ssm_parameters;
        guard.iam_roles = manifest.iam_roles;
        guard.eventbridge_events = manifest.eventbridge_events;
        guard.dynamo_tables = loaded_dynamo;
        guard.sqs_queues = loaded_sqs;
        Ok(())
    }

    /// Binds `bind_addr` and starts serving all 9 AWS Emulator services plus `/_makefast/status`.
    pub async fn start_http_server(
        self: Arc<Self>,
        bind_addr: SocketAddr,
    ) -> Result<AwsEmulatorHandle, TelemetryError> {
        let listener = TcpListener::bind(bind_addr).await?;
        let local_addr = listener.local_addr()?;

        if let Ok(mut ep) = self.endpoint.lock() {
            *ep = format!("http://{local_addr}");
        }
        self.running.store(true, Ordering::Relaxed);
        self.flush_configured_status_file();

        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let (conn_shutdown_tx, conn_shutdown_rx) = watch::channel(false);
        let conn_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_AWS_CONNS));

        let server_for_handle = Arc::clone(&self);
        let region_for_handle = self.region.clone();

        let join_handle = tokio::spawn(async move {
            let mut conn_tasks = JoinSet::new();
            let mut status_tick = tokio::time::interval(Duration::from_secs(5));
            status_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            status_tick.tick().await;

            loop {
                while conn_tasks.try_join_next().is_some() {}

                tokio::select! {
                    _ = &mut shutdown_rx => {
                        let _ = conn_shutdown_tx.send(true);
                        break;
                    }
                    _ = status_tick.tick() => {
                        self.flush_configured_status_file();
                    }
                    Some(_) = conn_tasks.join_next(), if !conn_tasks.is_empty() => {}
                    accept_res = listener.accept() => {
                        let Ok((stream, _peer)) = accept_res else {
                            continue;
                        };
                        let Ok(permit) = Arc::clone(&conn_sem).try_acquire_owned() else {
                            drop(stream);
                            continue;
                        };
                        let _ = stream.set_nodelay(true);
                        let io = TokioIo::new(stream);
                        let server = Arc::clone(&self);
                        let mut watch_rx = conn_shutdown_rx.clone();

                        conn_tasks.spawn(async move {
                            let _permit = permit;
                            let svc = service_fn(move |req: Request<Incoming>| {
                                let server = Arc::clone(&server);
                                async move {
                                    Ok::<_, Infallible>(
                                        handle_aws_request(server, local_addr, req).await,
                                    )
                                }
                            });

                            let conn = http1::Builder::new()
                                .timer(TokioTimer::new())
                                .header_read_timeout(AWS_HEADER_READ_TIMEOUT)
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
            self.running.store(false, Ordering::Relaxed);
            self.flush_configured_status_file();
        });

        Ok(AwsEmulatorHandle {
            local_addr,
            region: region_for_handle,
            server: server_for_handle,
            shutdown_tx: Some(shutdown_tx),
            join_handle: Some(join_handle),
        })
    }
}

/// Loads a persisted [`AwsEmulatorStatus`] JSON file written by [`AwsEmulatorServer::save_status_file`],
/// returning `None` if the file does not exist, is a symlink, or cannot be parsed.
pub fn load_emulator_status_file(path: &Path) -> Option<AwsEmulatorStatus> {
    if reject_symlink_path(path).is_err() {
        return None;
    }
    let raw = read_bounded_regular_file(path, 2 * 1024 * 1024).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// Handle to a running [`AwsEmulatorServer`].
pub struct AwsEmulatorHandle {
    pub local_addr: SocketAddr,
    region: String,
    server: Arc<AwsEmulatorServer>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for AwsEmulatorHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsEmulatorHandle")
            .field("local_addr", &self.local_addr)
            .field("region", &self.region)
            .finish_non_exhaustive()
    }
}

impl AwsEmulatorHandle {
    /// Returns the bound local socket address.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns the base endpoint URL (`http://<addr>`).
    pub fn base_url(&self) -> String {
        format!("http://{}", self.local_addr)
    }

    /// Returns standard AWS SDK environment variables pointing local forks and tests at this emulator.
    pub fn aws_env(&self) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        env.insert("AWS_ENDPOINT_URL".to_string(), self.base_url());
        env.insert(
            "AWS_ACCESS_KEY_ID".to_string(),
            "AKIAMakefastLocal000".to_string(),
        );
        env.insert(
            "AWS_SECRET_ACCESS_KEY".to_string(),
            "makefast-local-secret-access-key".to_string(),
        );
        env.insert("AWS_DEFAULT_REGION".to_string(), self.region.clone());
        env.insert("AWS_REGION".to_string(), self.region.clone());
        env.insert("AWS_EC2_METADATA_DISABLED".to_string(), "true".to_string());
        env
    }

    /// Gracefully stops the listener, marks status `running: false`, and awaits active connections.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.await;
        }
        self.server.running.store(false, Ordering::Relaxed);
        self.server.flush_configured_status_file();
    }
}

impl Drop for AwsEmulatorHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            jh.abort();
        }
    }
}

async fn handle_aws_request(
    server: Arc<AwsEmulatorServer>,
    local_addr: SocketAddr,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = req.uri().query().map(str::to_string);
    let headers = req.headers().clone();

    // 0. Internal Makefast 9-service emulator status endpoint (`GET /_makefast/status`)
    if method == Method::GET && path == "/_makefast/status" {
        let status = server.status();
        let bytes = serde_json::to_vec(&status).unwrap_or_else(|_| b"{}".to_vec());
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CACHE_CONTROL, "no-store")
            .body(Full::new(Bytes::from(bytes)))
            .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())));
    }

    let body = match read_limited_aws_body(req.into_body()).await {
        Ok(b) => b,
        Err(resp) => {
            server
                .metrics
                .total_requests
                .fetch_add(1, Ordering::Relaxed);
            server.metrics.total_errors.fetch_add(1, Ordering::Relaxed);
            return *resp;
        }
    };

    // 1. Dispatch AWS JSON RPC protocols (`X-Amz-Target`: DynamoDB, SQS, KMS, Secrets Manager, SSM, EventBridge)
    if let Some(amz_target) = headers
        .get("x-amz-target")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
    {
        if let Some(op) = amz_target
            .strip_prefix("DynamoDB_20120810.")
            .or_else(|| amz_target.strip_prefix("DynamoDB."))
        {
            let resp = handle_dynamodb_json(&server, op, &body);
            server
                .metrics
                .record_service("dynamodb", resp.status().as_u16() >= 400);
            return resp;
        }
        if let Some(op) = amz_target.strip_prefix("AmazonSQS.") {
            let resp = handle_sqs_json(&server, local_addr, op, &body);
            server
                .metrics
                .record_service("sqs", resp.status().as_u16() >= 400);
            return resp;
        }
        if let Some(op) = amz_target
            .strip_prefix("TrentService.")
            .or_else(|| amz_target.strip_prefix("AWSKMS."))
        {
            let resp = handle_kms_json(&server, op, &body);
            server
                .metrics
                .record_service("kms", resp.status().as_u16() >= 400);
            return resp;
        }
        if let Some(op) = amz_target.strip_prefix("secretsmanager.") {
            let resp = handle_secretsmanager_json(&server, op, &body);
            server
                .metrics
                .record_service("secretsmanager", resp.status().as_u16() >= 400);
            return resp;
        }
        if let Some(op) = amz_target.strip_prefix("AmazonSSM.") {
            let resp = handle_ssm_json(&server, op, &body);
            server
                .metrics
                .record_service("ssm", resp.status().as_u16() >= 400);
            return resp;
        }
        if let Some(op) = amz_target
            .strip_prefix("AWSEvents.")
            .or_else(|| amz_target.strip_prefix("AmazonEventBridge."))
        {
            let resp = handle_eventbridge_json(&server, op, &body);
            server
                .metrics
                .record_service("events", resp.status().as_u16() >= 400);
            return resp;
        }
    }

    // 2. Dispatch AWS Query / Form-URL-Encoded `Action=` protocols (STS, IAM, & SQS XML)
    let form_params = extract_action_params(query.as_deref(), &headers, &body);
    if let Some(action) = form_params.get("Action").map(String::as_str) {
        match action {
            "GetCallerIdentity" | "AssumeRoleWithWebIdentity" | "AssumeRole" => {
                let resp = handle_sts_action(action, &form_params);
                let is_err = resp.status().as_u16() >= 400;
                if !is_err && matches!(action, "AssumeRoleWithWebIdentity" | "AssumeRole") {
                    server
                        .metrics
                        .sts_assumed_sessions
                        .fetch_add(1, Ordering::Relaxed);
                }
                server.metrics.record_service("sts", is_err);
                return resp;
            }
            "CreateRole" | "GetRole" | "ListRoles" => {
                let resp = handle_iam_action(&server, action, &form_params);
                server
                    .metrics
                    .record_service("iam", resp.status().as_u16() >= 400);
                return resp;
            }
            "CreateQueue" | "GetQueueUrl" | "ListQueues" | "SendMessage" | "ReceiveMessage"
            | "DeleteMessage" => {
                let resp = handle_sqs_query(&server, local_addr, &path, action, &form_params);
                server
                    .metrics
                    .record_service("sqs", resp.status().as_u16() >= 400);
                return resp;
            }
            _ => {}
        }
    }

    // 3. Liveness probe when no S3 bucket named `healthz` exists
    if method == Method::GET && path == "/healthz" {
        let has_healthz_bucket = server
            .lock_state()
            .map(|g| g.s3_buckets.contains_key("healthz"))
            .unwrap_or(false);
        if !has_healthz_bucket {
            return amz_json_response(
                StatusCode::OK,
                &json!({ "status": "ok", "service": "mf-aws-emulator" }),
            );
        }
    }

    // 4. S3 Path-Style REST protocol (`/{bucket}` & `/{bucket}/{key..}`)
    let resp = handle_s3_request(&server, method, &path, query.as_deref(), &headers, body);
    server
        .metrics
        .record_service("s3", resp.status().as_u16() >= 400);
    resp
}

// ---------------------------------------------------------------------------
// S3 Handler
// ---------------------------------------------------------------------------

fn handle_s3_request(
    server: &AwsEmulatorServer,
    method: Method,
    path: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    body: Bytes,
) -> Response<Full<Bytes>> {
    let trimmed = path.trim_start_matches('/');
    if trimmed.is_empty() {
        if method == Method::GET {
            let Ok(guard) = server.lock_state() else {
                return s3_error_xml(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "InternalError",
                    "poisoned",
                );
            };
            let mut buckets_xml = String::new();
            for (name, b) in &guard.s3_buckets {
                buckets_xml.push_str(&format!(
                    "<Bucket><Name>{}</Name><CreationDate>{}</CreationDate></Bucket>",
                    xml_escape(name),
                    xml_escape(&b.created_at_utc)
                ));
            }
            let xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><ListAllMyBucketsResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Buckets>{buckets_xml}</Buckets></ListAllMyBucketsResult>"#
            );
            return xml_response(StatusCode::OK, xml);
        }
        return s3_error_xml(
            StatusCode::BAD_REQUEST,
            "InvalidBucketName",
            "missing bucket",
        );
    }

    let (raw_bucket, raw_key_opt) = match trimmed.split_once('/') {
        Some((b, k)) if !k.is_empty() => (b, Some(k)),
        Some((b, _)) => (b, None),
        None => (trimmed, None),
    };
    let bucket_name = percent_decode_path(raw_bucket);
    if bucket_name.is_empty() {
        return s3_error_xml(
            StatusCode::BAD_REQUEST,
            "InvalidBucketName",
            "empty bucket name",
        );
    }

    let Ok(mut guard) = server.lock_state() else {
        return s3_error_xml(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalError",
            "lock poisoned",
        );
    };

    match (method, raw_key_opt) {
        // Bucket-level operations
        (Method::PUT, None) => {
            guard
                .s3_buckets
                .entry(bucket_name.clone())
                .or_insert_with(|| S3BucketState {
                    created_at_utc: now_utc_rfc3339(),
                    objects: BTreeMap::new(),
                });
            Response::builder()
                .status(StatusCode::OK)
                .header("Location", format!("/{bucket_name}"))
                .header(header::CONTENT_LENGTH, 0)
                .body(Full::new(Bytes::new()))
                .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
        }
        (Method::HEAD, None) => {
            if guard.s3_buckets.contains_key(&bucket_name) {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_LENGTH, 0)
                    .body(Full::new(Bytes::new()))
                    .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
            } else {
                s3_error_xml(StatusCode::NOT_FOUND, "NoSuchBucket", &bucket_name)
            }
        }
        (Method::DELETE, None) => match guard.s3_buckets.get(&bucket_name) {
            None => s3_error_xml(StatusCode::NOT_FOUND, "NoSuchBucket", &bucket_name),
            Some(b) if !b.objects.is_empty() => s3_error_xml(
                StatusCode::CONFLICT,
                "BucketNotEmpty",
                "The bucket you tried to delete is not empty",
            ),
            Some(_) => {
                guard.s3_buckets.remove(&bucket_name);
                Response::builder()
                    .status(StatusCode::NO_CONTENT)
                    .body(Full::new(Bytes::new()))
                    .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
            }
        },
        (Method::GET, None) => {
            let Some(bucket) = guard.s3_buckets.get(&bucket_name) else {
                return s3_error_xml(StatusCode::NOT_FOUND, "NoSuchBucket", &bucket_name);
            };
            let is_v2 = parse_query_param(query, "list-type").as_deref() == Some("2");
            let prefix = parse_query_param(query, "prefix").unwrap_or_default();
            let delimiter = parse_query_param(query, "delimiter").filter(|d| !d.is_empty());
            let start_after = parse_query_param(query, "start-after").filter(|s| !s.is_empty());
            let continuation_token =
                parse_query_param(query, "continuation-token").filter(|s| !s.is_empty());
            let decoded_cursor = continuation_token
                .as_deref()
                .and_then(|tok| BASE64_STD.decode(tok).ok())
                .and_then(|b| String::from_utf8(b).ok())
                .or_else(|| start_after.clone());

            let max_keys = parse_query_param(query, "max-keys")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(1_000)
                .max(1);

            let mut filtered_objects: Vec<(&String, &S3ObjectEntry)> = Vec::new();
            let mut common_prefixes: BTreeSet<String> = BTreeSet::new();

            for (k, obj) in &bucket.objects {
                if !k.starts_with(&prefix) {
                    continue;
                }
                if let Some(ref cursor) = decoded_cursor {
                    if k.as_str() <= cursor.as_str() {
                        continue;
                    }
                }
                if let Some(ref delim) = delimiter {
                    let rest = &k[prefix.len()..];
                    if let Some(pos) = rest.find(delim.as_str()) {
                        let cp = format!("{}{}{}", prefix, &rest[..pos], delim);
                        common_prefixes.insert(cp);
                        continue;
                    }
                }
                filtered_objects.push((k, obj));
            }

            let is_truncated = filtered_objects.len() > max_keys;
            let page = &filtered_objects[..filtered_objects.len().min(max_keys)];
            let next_token = if is_truncated {
                page.last().map(|(k, _)| BASE64_STD.encode(k.as_bytes()))
            } else {
                None
            };

            let mut contents_xml = String::new();
            for (key, obj) in page {
                contents_xml.push_str(&format!(
                    "<Contents><Key>{}</Key><LastModified>{}</LastModified><ETag>{}</ETag><Size>{}</Size><StorageClass>STANDARD</StorageClass></Contents>",
                    xml_escape(key),
                    xml_escape(&obj.last_modified),
                    xml_escape(&obj.etag),
                    obj.body.len()
                ));
            }
            for cp in &common_prefixes {
                contents_xml.push_str(&format!(
                    "<CommonPrefixes><Prefix>{}</Prefix></CommonPrefixes>",
                    xml_escape(cp)
                ));
            }

            let key_count = page.len() + common_prefixes.len();
            let mut v2_meta_xml = String::new();
            if is_v2 {
                if let Some(ref sa) = start_after {
                    v2_meta_xml.push_str(&format!("<StartAfter>{}</StartAfter>", xml_escape(sa)));
                }
                if let Some(ref ct) = continuation_token {
                    v2_meta_xml.push_str(&format!(
                        "<ContinuationToken>{}</ContinuationToken>",
                        xml_escape(ct)
                    ));
                }
                if let Some(ref nct) = next_token {
                    v2_meta_xml.push_str(&format!(
                        "<NextContinuationToken>{}</NextContinuationToken>",
                        xml_escape(nct)
                    ));
                }
            }
            if let Some(ref delim) = delimiter {
                v2_meta_xml.push_str(&format!("<Delimiter>{}</Delimiter>", xml_escape(delim)));
            }

            let xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Name>{}</Name><Prefix>{}</Prefix><KeyCount>{}</KeyCount><MaxKeys>{}</MaxKeys><IsTruncated>{}</IsTruncated>{}{}</ListBucketResult>"#,
                xml_escape(&bucket_name),
                xml_escape(&prefix),
                key_count,
                max_keys,
                is_truncated,
                v2_meta_xml,
                contents_xml
            );
            xml_response(StatusCode::OK, xml)
        }

        // Object-level operations
        (Method::PUT, Some(raw_key)) => {
            let Some(bucket) = guard.s3_buckets.get_mut(&bucket_name) else {
                return s3_error_xml(StatusCode::NOT_FOUND, "NoSuchBucket", &bucket_name);
            };
            let key = percent_decode_path(raw_key);
            let content_type = headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("application/octet-stream")
                .to_string();
            let md5_hex = md5_hex_digest(&body);
            let etag = format!("\"{md5_hex}\"");
            let sha256 = sha256_hex(&body);
            let last_modified = now_utc_rfc3339();

            bucket.objects.insert(
                key,
                S3ObjectEntry {
                    body,
                    content_type,
                    etag: etag.clone(),
                    sha256: sha256.clone(),
                    last_modified,
                },
            );

            Response::builder()
                .status(StatusCode::OK)
                .header(header::ETAG, etag)
                .header("x-amz-checksum-sha256", sha256)
                .header(header::CONTENT_LENGTH, 0)
                .body(Full::new(Bytes::new()))
                .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
        }
        (Method::GET, Some(raw_key)) => {
            let Some(bucket) = guard.s3_buckets.get(&bucket_name) else {
                return s3_error_xml(StatusCode::NOT_FOUND, "NoSuchBucket", &bucket_name);
            };
            let key = percent_decode_path(raw_key);
            let Some(obj) = bucket.objects.get(&key) else {
                return s3_error_xml(StatusCode::NOT_FOUND, "NoSuchKey", &key);
            };

            if let Some(range_hdr) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                let total_len = obj.body.len();
                match parse_http_byte_range(range_hdr, total_len) {
                    Some((start, end)) => {
                        let slice = obj.body.slice(start..=end);
                        let content_range = format!("bytes {start}-{end}/{total_len}");
                        return Response::builder()
                            .status(StatusCode::PARTIAL_CONTENT)
                            .header(header::CONTENT_TYPE, &obj.content_type)
                            .header(header::CONTENT_LENGTH, slice.len())
                            .header(header::CONTENT_RANGE, content_range)
                            .header(header::ACCEPT_RANGES, "bytes")
                            .header(header::ETAG, &obj.etag)
                            .header(header::LAST_MODIFIED, &obj.last_modified)
                            .body(Full::new(slice.clone()))
                            .unwrap_or_else(|_| Response::new(Full::new(slice)));
                    }
                    None => {
                        return Response::builder()
                            .status(StatusCode::RANGE_NOT_SATISFIABLE)
                            .header(header::CONTENT_RANGE, format!("bytes */{total_len}"))
                            .header(header::CONTENT_LENGTH, 0)
                            .body(Full::new(Bytes::new()))
                            .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())));
                    }
                }
            }

            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, &obj.content_type)
                .header(header::CONTENT_LENGTH, obj.body.len())
                .header(header::ACCEPT_RANGES, "bytes")
                .header(header::ETAG, &obj.etag)
                .header(header::LAST_MODIFIED, &obj.last_modified)
                .body(Full::new(obj.body.clone()))
                .unwrap_or_else(|_| Response::new(Full::new(obj.body.clone())))
        }
        (Method::HEAD, Some(raw_key)) => {
            let Some(bucket) = guard.s3_buckets.get(&bucket_name) else {
                return s3_error_xml(StatusCode::NOT_FOUND, "NoSuchBucket", &bucket_name);
            };
            let key = percent_decode_path(raw_key);
            let Some(obj) = bucket.objects.get(&key) else {
                return Response::builder()
                    .status(StatusCode::NOT_FOUND)
                    .header(header::CONTENT_LENGTH, 0)
                    .body(Full::new(Bytes::new()))
                    .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())));
            };
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, &obj.content_type)
                .header(header::CONTENT_LENGTH, obj.body.len())
                .header(header::ACCEPT_RANGES, "bytes")
                .header(header::ETAG, &obj.etag)
                .header(header::LAST_MODIFIED, &obj.last_modified)
                .body(Full::new(Bytes::new()))
                .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
        }
        (Method::DELETE, Some(raw_key)) => {
            let Some(bucket) = guard.s3_buckets.get_mut(&bucket_name) else {
                return s3_error_xml(StatusCode::NOT_FOUND, "NoSuchBucket", &bucket_name);
            };
            let key = percent_decode_path(raw_key);
            bucket.objects.remove(&key);
            Response::builder()
                .status(StatusCode::NO_CONTENT)
                .body(Full::new(Bytes::new()))
                .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
        }
        _ => s3_error_xml(
            StatusCode::METHOD_NOT_ALLOWED,
            "MethodNotAllowed",
            "unsupported S3 method",
        ),
    }
}

// ---------------------------------------------------------------------------
// SQS Handlers (JSON `X-Amz-Target: AmazonSQS.*` & Query/Form `Action=*`)
// ---------------------------------------------------------------------------

fn handle_sqs_json(
    server: &AwsEmulatorServer,
    local_addr: SocketAddr,
    op: &str,
    body: &[u8],
) -> Response<Full<Bytes>> {
    let payload: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => {
            return amz_error_json(
                StatusCode::BAD_REQUEST,
                "SerializationException",
                &format!("invalid JSON: {e}"),
            )
        }
    };
    let Some(obj) = payload.as_object() else {
        return amz_error_json(
            StatusCode::BAD_REQUEST,
            "ValidationException",
            "expected JSON object",
        );
    };

    let Ok(mut guard) = server.lock_state() else {
        return amz_error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalError",
            "lock poisoned",
        );
    };

    match op {
        "CreateQueue" => {
            let Some(q_name) = obj
                .get("QueueName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    "missing QueueName",
                );
            };
            let attrs = obj.get("Attributes").and_then(Value::as_object);
            let is_fifo = q_name.ends_with(".fifo")
                || attrs
                    .and_then(|a| a.get("FifoQueue"))
                    .and_then(Value::as_str)
                    == Some("true");
            let content_based_dedup = attrs
                .and_then(|a| a.get("ContentBasedDeduplication"))
                .and_then(Value::as_str)
                == Some("true");

            guard
                .sqs_queues
                .entry(q_name.to_string())
                .or_insert_with(|| SqsQueueState {
                    name: q_name.to_string(),
                    is_fifo,
                    content_based_dedup,
                    seen_dedup_ids: BTreeSet::new(),
                    messages: VecDeque::new(),
                });

            let queue_url = format!("http://{local_addr}/{AWS_LOCAL_ACCOUNT_ID}/{q_name}");
            amz_json_response(StatusCode::OK, &json!({ "QueueUrl": queue_url }))
        }
        "GetQueueUrl" => {
            let Some(q_name) = obj.get("QueueName").and_then(Value::as_str).map(str::trim) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    "missing QueueName",
                );
            };
            if !guard.sqs_queues.contains_key(q_name) {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "AWS.SimpleQueueService.NonExistentQueue",
                    "The specified queue does not exist.",
                );
            }
            let queue_url = format!("http://{local_addr}/{AWS_LOCAL_ACCOUNT_ID}/{q_name}");
            amz_json_response(StatusCode::OK, &json!({ "QueueUrl": queue_url }))
        }
        "ListQueues" => {
            let prefix = obj
                .get("QueueNamePrefix")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let urls: Vec<String> = guard
                .sqs_queues
                .keys()
                .filter(|name| name.starts_with(prefix))
                .map(|name| format!("http://{local_addr}/{AWS_LOCAL_ACCOUNT_ID}/{name}"))
                .collect();
            amz_json_response(StatusCode::OK, &json!({ "QueueUrls": urls }))
        }
        "SendMessage" => {
            let Some(q_name) = resolve_queue_name_from_json(obj) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    "missing QueueUrl or QueueName",
                );
            };
            let Some(msg_body) = obj.get("MessageBody").and_then(Value::as_str) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    "missing MessageBody",
                );
            };
            let group_id = obj
                .get("MessageGroupId")
                .and_then(Value::as_str)
                .map(str::to_string);
            let dedup_id = obj
                .get("MessageDeduplicationId")
                .and_then(Value::as_str)
                .map(str::to_string);

            match sqs_enqueue_message(&mut guard, &q_name, msg_body, group_id, dedup_id) {
                Ok((msg_id, md5_body)) => amz_json_response(
                    StatusCode::OK,
                    &json!({
                        "MessageId": msg_id,
                        "MD5OfMessageBody": md5_body,
                    }),
                ),
                Err(msg) => amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "AWS.SimpleQueueService.NonExistentQueue",
                    &msg,
                ),
            }
        }
        "ReceiveMessage" => {
            let Some(q_name) = resolve_queue_name_from_json(obj) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    "missing QueueUrl or QueueName",
                );
            };
            let max_msgs = obj
                .get("MaxNumberOfMessages")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .clamp(1, 10) as usize;
            let vis_secs = obj
                .get("VisibilityTimeout")
                .and_then(Value::as_u64)
                .unwrap_or(30);

            match sqs_receive_messages(&mut guard, &q_name, max_msgs, vis_secs) {
                Ok(msgs) => {
                    let items: Vec<Value> = msgs
                        .into_iter()
                        .map(|m| {
                            let mut map = Map::new();
                            map.insert("MessageId".to_string(), Value::String(m.message_id));
                            map.insert(
                                "ReceiptHandle".to_string(),
                                Value::String(m.receipt_handle.unwrap_or_default()),
                            );
                            map.insert("MD5OfBody".to_string(), Value::String(m.md5_of_body));
                            map.insert("Body".to_string(), Value::String(m.body));
                            if let Some(gid) = m.message_group_id {
                                map.insert(
                                    "Attributes".to_string(),
                                    json!({ "MessageGroupId": gid }),
                                );
                            }
                            Value::Object(map)
                        })
                        .collect();
                    amz_json_response(StatusCode::OK, &json!({ "Messages": items }))
                }
                Err(msg) => amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "AWS.SimpleQueueService.NonExistentQueue",
                    &msg,
                ),
            }
        }
        "DeleteMessage" => {
            let Some(q_name) = resolve_queue_name_from_json(obj) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    "missing QueueUrl or QueueName",
                );
            };
            let Some(receipt) = obj.get("ReceiptHandle").and_then(Value::as_str) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    "missing ReceiptHandle",
                );
            };
            match sqs_delete_message(&mut guard, &q_name, receipt) {
                Ok(()) => amz_json_response(StatusCode::OK, &json!({})),
                Err(msg) => amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "AWS.SimpleQueueService.NonExistentQueue",
                    &msg,
                ),
            }
        }
        _ => amz_error_json(
            StatusCode::BAD_REQUEST,
            "InvalidAction",
            &format!("unsupported SQS operation `{op}`"),
        ),
    }
}

fn handle_sqs_query(
    server: &AwsEmulatorServer,
    local_addr: SocketAddr,
    path: &str,
    action: &str,
    params: &BTreeMap<String, String>,
) -> Response<Full<Bytes>> {
    let Ok(mut guard) = server.lock_state() else {
        return xml_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "<ErrorResponse><Error><Code>InternalError</Code></Error></ErrorResponse>".to_string(),
        );
    };

    let req_id = next_request_id();

    match action {
        "CreateQueue" => {
            let Some(q_name) = params
                .get("QueueName")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            else {
                return sqs_error_xml(StatusCode::BAD_REQUEST, "MissingParameter", "QueueName");
            };
            let is_fifo =
                q_name.ends_with(".fifo") || has_sqs_query_attr(params, "FifoQueue", "true");
            let content_based_dedup =
                has_sqs_query_attr(params, "ContentBasedDeduplication", "true");

            guard
                .sqs_queues
                .entry(q_name.to_string())
                .or_insert_with(|| SqsQueueState {
                    name: q_name.to_string(),
                    is_fifo,
                    content_based_dedup,
                    seen_dedup_ids: BTreeSet::new(),
                    messages: VecDeque::new(),
                });
            let queue_url = format!("http://{local_addr}/{AWS_LOCAL_ACCOUNT_ID}/{q_name}");
            xml_response(
                StatusCode::OK,
                format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?><CreateQueueResponse xmlns="http://queue.amazonaws.com/doc/2012-11-05/"><CreateQueueResult><QueueUrl>{}</QueueUrl></CreateQueueResult><ResponseMetadata><RequestId>{req_id}</RequestId></ResponseMetadata></CreateQueueResponse>"#,
                    xml_escape(&queue_url)
                ),
            )
        }
        "GetQueueUrl" => {
            let Some(q_name) = params.get("QueueName").map(|s| s.trim()) else {
                return sqs_error_xml(StatusCode::BAD_REQUEST, "MissingParameter", "QueueName");
            };
            if !guard.sqs_queues.contains_key(q_name) {
                return sqs_error_xml(
                    StatusCode::BAD_REQUEST,
                    "AWS.SimpleQueueService.NonExistentQueue",
                    q_name,
                );
            }
            let queue_url = format!("http://{local_addr}/{AWS_LOCAL_ACCOUNT_ID}/{q_name}");
            xml_response(
                StatusCode::OK,
                format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?><GetQueueUrlResponse xmlns="http://queue.amazonaws.com/doc/2012-11-05/"><GetQueueUrlResult><QueueUrl>{}</QueueUrl></GetQueueUrlResult><ResponseMetadata><RequestId>{req_id}</RequestId></ResponseMetadata></GetQueueUrlResponse>"#,
                    xml_escape(&queue_url)
                ),
            )
        }
        "ListQueues" => {
            let prefix = params
                .get("QueueNamePrefix")
                .map(String::as_str)
                .unwrap_or_default();
            let mut urls_xml = String::new();
            for name in guard.sqs_queues.keys().filter(|n| n.starts_with(prefix)) {
                let q_url = format!("http://{local_addr}/{AWS_LOCAL_ACCOUNT_ID}/{name}");
                urls_xml.push_str(&format!("<QueueUrl>{}</QueueUrl>", xml_escape(&q_url)));
            }
            xml_response(
                StatusCode::OK,
                format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?><ListQueuesResponse xmlns="http://queue.amazonaws.com/doc/2012-11-05/"><ListQueuesResult>{urls_xml}</ListQueuesResult><ResponseMetadata><RequestId>{req_id}</RequestId></ResponseMetadata></ListQueuesResponse>"#
                ),
            )
        }
        "SendMessage" => {
            let Some(q_name) = resolve_queue_name_from_params(path, params) else {
                return sqs_error_xml(StatusCode::BAD_REQUEST, "MissingParameter", "QueueUrl");
            };
            let Some(msg_body) = params.get("MessageBody") else {
                return sqs_error_xml(StatusCode::BAD_REQUEST, "MissingParameter", "MessageBody");
            };
            let group_id = params.get("MessageGroupId").cloned();
            let dedup_id = params.get("MessageDeduplicationId").cloned();
            match sqs_enqueue_message(&mut guard, &q_name, msg_body, group_id, dedup_id) {
                Ok((msg_id, md5_body)) => xml_response(
                    StatusCode::OK,
                    format!(
                        r#"<?xml version="1.0" encoding="UTF-8"?><SendMessageResponse xmlns="http://queue.amazonaws.com/doc/2012-11-05/"><SendMessageResult><MD5OfMessageBody>{}</MD5OfMessageBody><MessageId>{}</MessageId></SendMessageResult><ResponseMetadata><RequestId>{req_id}</RequestId></ResponseMetadata></SendMessageResponse>"#,
                        xml_escape(&md5_body),
                        xml_escape(&msg_id)
                    ),
                ),
                Err(msg) => sqs_error_xml(
                    StatusCode::BAD_REQUEST,
                    "AWS.SimpleQueueService.NonExistentQueue",
                    &msg,
                ),
            }
        }
        "ReceiveMessage" => {
            let Some(q_name) = resolve_queue_name_from_params(path, params) else {
                return sqs_error_xml(StatusCode::BAD_REQUEST, "MissingParameter", "QueueUrl");
            };
            let max_msgs = params
                .get("MaxNumberOfMessages")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, 10);
            let vis_secs = params
                .get("VisibilityTimeout")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(30);

            match sqs_receive_messages(&mut guard, &q_name, max_msgs, vis_secs) {
                Ok(msgs) => {
                    let mut msgs_xml = String::new();
                    for m in msgs {
                        msgs_xml.push_str(&format!(
                            "<Message><MessageId>{}</MessageId><ReceiptHandle>{}</ReceiptHandle><MD5OfBody>{}</MD5OfBody><Body>{}</Body></Message>",
                            xml_escape(&m.message_id),
                            xml_escape(&m.receipt_handle.unwrap_or_default()),
                            xml_escape(&m.md5_of_body),
                            xml_escape(&m.body)
                        ));
                    }
                    xml_response(
                        StatusCode::OK,
                        format!(
                            r#"<?xml version="1.0" encoding="UTF-8"?><ReceiveMessageResponse xmlns="http://queue.amazonaws.com/doc/2012-11-05/"><ReceiveMessageResult>{msgs_xml}</ReceiveMessageResult><ResponseMetadata><RequestId>{req_id}</RequestId></ResponseMetadata></ReceiveMessageResponse>"#
                        ),
                    )
                }
                Err(msg) => sqs_error_xml(
                    StatusCode::BAD_REQUEST,
                    "AWS.SimpleQueueService.NonExistentQueue",
                    &msg,
                ),
            }
        }
        "DeleteMessage" => {
            let Some(q_name) = resolve_queue_name_from_params(path, params) else {
                return sqs_error_xml(StatusCode::BAD_REQUEST, "MissingParameter", "QueueUrl");
            };
            let Some(receipt) = params.get("ReceiptHandle") else {
                return sqs_error_xml(StatusCode::BAD_REQUEST, "MissingParameter", "ReceiptHandle");
            };
            match sqs_delete_message(&mut guard, &q_name, receipt) {
                Ok(()) => xml_response(
                    StatusCode::OK,
                    format!(
                        r#"<?xml version="1.0" encoding="UTF-8"?><DeleteMessageResponse xmlns="http://queue.amazonaws.com/doc/2012-11-05/"><ResponseMetadata><RequestId>{req_id}</RequestId></ResponseMetadata></DeleteMessageResponse>"#
                    ),
                ),
                Err(msg) => sqs_error_xml(
                    StatusCode::BAD_REQUEST,
                    "AWS.SimpleQueueService.NonExistentQueue",
                    &msg,
                ),
            }
        }
        _ => sqs_error_xml(StatusCode::BAD_REQUEST, "InvalidAction", action),
    }
}

fn sqs_enqueue_message(
    state: &mut EmulatorState,
    queue_name: &str,
    body: &str,
    group_id: Option<String>,
    dedup_id: Option<String>,
) -> Result<(String, String), String> {
    let queue = state
        .sqs_queues
        .get_mut(queue_name)
        .ok_or_else(|| format!("queue `{queue_name}` does not exist"))?;

    let md5_body = md5_hex_digest(body.as_bytes());
    let seq = AWS_REQ_SEQ.fetch_add(1, Ordering::Relaxed);
    let msg_id = format!(
        "msg-{}",
        &sha256_hex(format!("{}:{}:{}", queue.name, seq, md5_body).as_bytes())[..16]
    );

    if queue.is_fifo {
        let effective_dedup = dedup_id.or_else(|| {
            if queue.content_based_dedup {
                Some(sha256_hex(body.as_bytes()))
            } else {
                None
            }
        });
        if let Some(d_id) = effective_dedup {
            if !queue.seen_dedup_ids.insert(d_id.clone()) {
                let stable_id = format!("msg-dedup-{}", &sha256_hex(d_id.as_bytes())[..12]);
                return Ok((stable_id, md5_body));
            }
        }
    }

    queue.messages.push_back(SqsMessageEntry {
        message_id: msg_id.clone(),
        body: body.to_string(),
        md5_of_body: md5_body.clone(),
        message_group_id: group_id,
        receipt_handle: None,
        invisible_until_ms: 0,
    });

    Ok((msg_id, md5_body))
}

fn sqs_receive_messages(
    state: &mut EmulatorState,
    queue_name: &str,
    max_msgs: usize,
    vis_secs: u64,
) -> Result<Vec<SqsMessageEntry>, String> {
    let queue = state
        .sqs_queues
        .get_mut(queue_name)
        .ok_or_else(|| format!("queue `{queue_name}` does not exist"))?;

    let now_ms = Utc::now().timestamp_millis();
    let vis_ms = i64::try_from(vis_secs.saturating_mul(1_000)).unwrap_or(30_000);
    let mut out = Vec::new();

    for msg in queue.messages.iter_mut() {
        if out.len() >= max_msgs {
            break;
        }
        if msg.invisible_until_ms > now_ms {
            continue;
        }
        let seq = AWS_REQ_SEQ.fetch_add(1, Ordering::Relaxed);
        let receipt = format!(
            "rh-{}",
            &sha256_hex(format!("{}:{}:{}", msg.message_id, now_ms, seq).as_bytes())[..20]
        );
        msg.receipt_handle = Some(receipt);
        msg.invisible_until_ms = now_ms.saturating_add(vis_ms);
        out.push(msg.clone());
    }

    Ok(out)
}

fn sqs_delete_message(
    state: &mut EmulatorState,
    queue_name: &str,
    receipt_handle: &str,
) -> Result<(), String> {
    let queue = state
        .sqs_queues
        .get_mut(queue_name)
        .ok_or_else(|| format!("queue `{queue_name}` does not exist"))?;

    queue
        .messages
        .retain(|m| m.receipt_handle.as_deref() != Some(receipt_handle));
    Ok(())
}

fn resolve_queue_name_from_json(obj: &Map<String, Value>) -> Option<String> {
    if let Some(url) = obj.get("QueueUrl").and_then(Value::as_str) {
        if let Some(seg) = url.trim_end_matches('/').rsplit('/').next() {
            if !seg.is_empty() {
                return Some(seg.to_string());
            }
        }
    }
    obj.get("QueueName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn resolve_queue_name_from_params(path: &str, params: &BTreeMap<String, String>) -> Option<String> {
    if let Some(url) = params.get("QueueUrl") {
        if let Some(seg) = url.trim_end_matches('/').rsplit('/').next() {
            if !seg.is_empty() {
                return Some(seg.to_string());
            }
        }
    }
    if let Some(q_name) = params.get("QueueName").filter(|s| !s.trim().is_empty()) {
        return Some(q_name.trim().to_string());
    }
    let trimmed_path = path.trim_matches('/');
    if !trimmed_path.is_empty() {
        if let Some(seg) = trimmed_path.rsplit('/').next() {
            if !seg.is_empty() {
                return Some(percent_decode(seg));
            }
        }
    }
    None
}

fn has_sqs_query_attr(params: &BTreeMap<String, String>, attr_name: &str, expected: &str) -> bool {
    for idx in 1..=16 {
        let name_key = format!("Attribute.{idx}.Name");
        let val_key = format!("Attribute.{idx}.Value");
        if params.get(&name_key).map(String::as_str) == Some(attr_name)
            && params.get(&val_key).map(String::as_str) == Some(expected)
        {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// DynamoDB Handler (`X-Amz-Target: DynamoDB_20120810.*`)
// ---------------------------------------------------------------------------

fn handle_dynamodb_json(
    server: &AwsEmulatorServer,
    op: &str,
    body: &[u8],
) -> Response<Full<Bytes>> {
    let payload: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => {
            return amz_error_json(
                StatusCode::BAD_REQUEST,
                "com.amazonaws.dynamodb.v20120810#SerializationException",
                &format!("invalid JSON: {e}"),
            )
        }
    };
    let Some(obj) = payload.as_object() else {
        return amz_error_json(
            StatusCode::BAD_REQUEST,
            "com.amazonaws.dynamodb.v20120810#ValidationException",
            "expected JSON object",
        );
    };

    let Ok(mut guard) = server.lock_state() else {
        return amz_error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalServerError",
            "lock poisoned",
        );
    };

    match op {
        "CreateTable" => {
            let Some(table_name) = obj
                .get("TableName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "com.amazonaws.dynamodb.v20120810#ValidationException",
                    "missing TableName",
                );
            };
            if guard.dynamo_tables.contains_key(table_name) {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "com.amazonaws.dynamodb.v20120810#ResourceInUseException",
                    &format!("Table `{table_name}` already exists"),
                );
            }

            let Some(key_schema) = obj.get("KeySchema").and_then(Value::as_array) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "com.amazonaws.dynamodb.v20120810#ValidationException",
                    "missing KeySchema array",
                );
            };

            let mut partition_key: Option<String> = None;
            let mut sort_key: Option<String> = None;
            for entry in key_schema {
                let Some(ks_obj) = entry.as_object() else {
                    continue;
                };
                let attr = ks_obj
                    .get("AttributeName")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim();
                let key_type = ks_obj
                    .get("KeyType")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim();
                if attr.is_empty() {
                    continue;
                }
                if key_type.eq_ignore_ascii_case("HASH") {
                    partition_key = Some(attr.to_string());
                } else if key_type.eq_ignore_ascii_case("RANGE") {
                    sort_key = Some(attr.to_string());
                }
            }

            let Some(pk) = partition_key else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "com.amazonaws.dynamodb.v20120810#ValidationException",
                    "KeySchema must specify a HASH partition key",
                );
            };

            let created_epoch_secs = Utc::now().timestamp();
            guard.dynamo_tables.insert(
                table_name.to_string(),
                DynamoTableState {
                    table_name: table_name.to_string(),
                    partition_key: pk,
                    sort_key,
                    created_epoch_secs,
                    items: BTreeMap::new(),
                },
            );

            amz_json_response(
                StatusCode::OK,
                &json!({
                    "TableDescription": {
                        "TableName": table_name,
                        "TableStatus": "ACTIVE",
                        "TableArn": format!("arn:aws:dynamodb:{AWS_LOCAL_REGION}:{AWS_LOCAL_ACCOUNT_ID}:table/{table_name}"),
                        "CreationDateTime": created_epoch_secs,
                        "ItemCount": 0,
                        "KeySchema": key_schema,
                    }
                }),
            )
        }
        "DescribeTable" => {
            let Some(table_name) = obj.get("TableName").and_then(Value::as_str) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "com.amazonaws.dynamodb.v20120810#ValidationException",
                    "missing TableName",
                );
            };
            let Some(table) = guard.dynamo_tables.get(table_name) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "com.amazonaws.dynamodb.v20120810#ResourceNotFoundException",
                    &format!("Table `{table_name}` not found"),
                );
            };
            amz_json_response(
                StatusCode::OK,
                &json!({
                    "Table": {
                        "TableName": table.table_name,
                        "TableStatus": "ACTIVE",
                        "TableArn": format!("arn:aws:dynamodb:{AWS_LOCAL_REGION}:{AWS_LOCAL_ACCOUNT_ID}:table/{}", table.table_name),
                        "CreationDateTime": table.created_epoch_secs,
                        "ItemCount": table.items.len(),
                    }
                }),
            )
        }
        "ListTables" => {
            let names: Vec<String> = guard.dynamo_tables.keys().cloned().collect();
            amz_json_response(StatusCode::OK, &json!({ "TableNames": names }))
        }
        "PutItem" => {
            let Some(table_name) = obj.get("TableName").and_then(Value::as_str) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "com.amazonaws.dynamodb.v20120810#ValidationException",
                    "missing TableName",
                );
            };
            let Some(item_map) = obj.get("Item").and_then(Value::as_object) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "com.amazonaws.dynamodb.v20120810#ValidationException",
                    "missing Item object",
                );
            };
            let Some(table) = guard.dynamo_tables.get_mut(table_name) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "com.amazonaws.dynamodb.v20120810#ResourceNotFoundException",
                    &format!("Table `{table_name}` not found"),
                );
            };

            let key_tuple = match extract_dynamo_primary_key(
                item_map,
                &table.partition_key,
                table.sort_key.as_deref(),
            ) {
                Ok(k) => k,
                Err(msg) => {
                    return amz_error_json(
                        StatusCode::BAD_REQUEST,
                        "com.amazonaws.dynamodb.v20120810#ValidationException",
                        &msg,
                    )
                }
            };

            if let Err(resp) = check_dynamo_condition_expression(obj, table.items.get(&key_tuple)) {
                return *resp;
            }

            let old = table.items.insert(key_tuple, item_map.clone());
            if obj.get("ReturnValues").and_then(Value::as_str) == Some("ALL_OLD") {
                if let Some(prev) = old {
                    return amz_json_response(StatusCode::OK, &json!({ "Attributes": prev }));
                }
            }
            amz_json_response(StatusCode::OK, &json!({}))
        }
        "UpdateItem" => {
            let Some(table_name) = obj.get("TableName").and_then(Value::as_str) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "com.amazonaws.dynamodb.v20120810#ValidationException",
                    "missing TableName",
                );
            };
            let Some(key_map) = obj.get("Key").and_then(Value::as_object) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "com.amazonaws.dynamodb.v20120810#ValidationException",
                    "missing Key object",
                );
            };
            let Some(table) = guard.dynamo_tables.get_mut(table_name) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "com.amazonaws.dynamodb.v20120810#ResourceNotFoundException",
                    &format!("Table `{table_name}` not found"),
                );
            };

            let key_tuple = match extract_dynamo_primary_key(
                key_map,
                &table.partition_key,
                table.sort_key.as_deref(),
            ) {
                Ok(k) => k,
                Err(msg) => {
                    return amz_error_json(
                        StatusCode::BAD_REQUEST,
                        "com.amazonaws.dynamodb.v20120810#ValidationException",
                        &msg,
                    )
                }
            };

            if let Err(resp) = check_dynamo_condition_expression(obj, table.items.get(&key_tuple)) {
                return *resp;
            }

            let old_item = table.items.get(&key_tuple).cloned();
            let mut updated_item = old_item.clone().unwrap_or_else(|| key_map.clone());

            if let Some(update_expr) = obj.get("UpdateExpression").and_then(Value::as_str) {
                if let Err(msg) =
                    apply_dynamo_update_expression(obj, update_expr, &mut updated_item)
                {
                    return amz_error_json(
                        StatusCode::BAD_REQUEST,
                        "com.amazonaws.dynamodb.v20120810#ValidationException",
                        &msg,
                    );
                }
            }

            // Ensure primary key attributes remain intact on the updated item
            for (k, v) in key_map {
                updated_item.insert(k.clone(), v.clone());
            }

            table.items.insert(key_tuple, updated_item.clone());
            match obj.get("ReturnValues").and_then(Value::as_str) {
                Some("ALL_OLD") => {
                    if let Some(prev) = old_item {
                        return amz_json_response(StatusCode::OK, &json!({ "Attributes": prev }));
                    }
                    amz_json_response(StatusCode::OK, &json!({}))
                }
                Some("ALL_NEW") => {
                    amz_json_response(StatusCode::OK, &json!({ "Attributes": updated_item }))
                }
                _ => amz_json_response(StatusCode::OK, &json!({})),
            }
        }
        "GetItem" => {
            let Some(table_name) = obj.get("TableName").and_then(Value::as_str) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "com.amazonaws.dynamodb.v20120810#ValidationException",
                    "missing TableName",
                );
            };
            let Some(key_map) = obj.get("Key").and_then(Value::as_object) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "com.amazonaws.dynamodb.v20120810#ValidationException",
                    "missing Key object",
                );
            };
            let Some(table) = guard.dynamo_tables.get(table_name) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "com.amazonaws.dynamodb.v20120810#ResourceNotFoundException",
                    &format!("Table `{table_name}` not found"),
                );
            };

            let key_tuple = match extract_dynamo_primary_key(
                key_map,
                &table.partition_key,
                table.sort_key.as_deref(),
            ) {
                Ok(k) => k,
                Err(msg) => {
                    return amz_error_json(
                        StatusCode::BAD_REQUEST,
                        "com.amazonaws.dynamodb.v20120810#ValidationException",
                        &msg,
                    )
                }
            };

            match table.items.get(&key_tuple) {
                Some(item) => amz_json_response(StatusCode::OK, &json!({ "Item": item })),
                None => amz_json_response(StatusCode::OK, &json!({})),
            }
        }
        "DeleteItem" => {
            let Some(table_name) = obj.get("TableName").and_then(Value::as_str) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "com.amazonaws.dynamodb.v20120810#ValidationException",
                    "missing TableName",
                );
            };
            let Some(key_map) = obj.get("Key").and_then(Value::as_object) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "com.amazonaws.dynamodb.v20120810#ValidationException",
                    "missing Key object",
                );
            };
            let Some(table) = guard.dynamo_tables.get_mut(table_name) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "com.amazonaws.dynamodb.v20120810#ResourceNotFoundException",
                    &format!("Table `{table_name}` not found"),
                );
            };

            let key_tuple = match extract_dynamo_primary_key(
                key_map,
                &table.partition_key,
                table.sort_key.as_deref(),
            ) {
                Ok(k) => k,
                Err(msg) => {
                    return amz_error_json(
                        StatusCode::BAD_REQUEST,
                        "com.amazonaws.dynamodb.v20120810#ValidationException",
                        &msg,
                    )
                }
            };

            if let Err(resp) = check_dynamo_condition_expression(obj, table.items.get(&key_tuple)) {
                return *resp;
            }

            let old = table.items.remove(&key_tuple);
            if obj.get("ReturnValues").and_then(Value::as_str) == Some("ALL_OLD") {
                if let Some(prev) = old {
                    return amz_json_response(StatusCode::OK, &json!({ "Attributes": prev }));
                }
            }
            amz_json_response(StatusCode::OK, &json!({}))
        }
        "Scan" => {
            let Some(table_name) = obj.get("TableName").and_then(Value::as_str) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "com.amazonaws.dynamodb.v20120810#ValidationException",
                    "missing TableName",
                );
            };
            let Some(table) = guard.dynamo_tables.get(table_name) else {
                return amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "com.amazonaws.dynamodb.v20120810#ResourceNotFoundException",
                    &format!("Table `{table_name}` not found"),
                );
            };

            let limit = obj
                .get("Limit")
                .and_then(Value::as_u64)
                .and_then(|u| usize::try_from(u).ok())
                .unwrap_or(usize::MAX);
            let scanned_count = table.items.len();
            let items: Vec<&Map<String, Value>> = table.items.values().take(limit).collect();

            amz_json_response(
                StatusCode::OK,
                &json!({
                    "Items": items,
                    "Count": items.len(),
                    "ScannedCount": scanned_count,
                }),
            )
        }
        _ => amz_error_json(
            StatusCode::BAD_REQUEST,
            "com.amazonaws.dynamodb.v20120810#UnknownOperationException",
            &format!("unsupported DynamoDB operation `{op}`"),
        ),
    }
}

fn extract_dynamo_primary_key(
    attrs: &Map<String, Value>,
    pk_name: &str,
    sk_name: Option<&str>,
) -> Result<(String, String), String> {
    let pk_val = attrs
        .get(pk_name)
        .and_then(extract_dynamo_scalar)
        .ok_or_else(|| format!("missing or non-scalar partition key `{pk_name}`"))?;

    let sk_val = match sk_name {
        Some(sk) => attrs
            .get(sk)
            .and_then(extract_dynamo_scalar)
            .ok_or_else(|| format!("missing or non-scalar sort key `{sk}`"))?,
        None => String::new(),
    };

    Ok((pk_val, sk_val))
}

fn extract_dynamo_scalar(attr_val: &Value) -> Option<String> {
    let obj = attr_val.as_object()?;
    for typ in ["S", "N", "B"] {
        if let Some(s) = obj.get(typ).and_then(Value::as_str) {
            return Some(format!("{typ}:{s}"));
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DdbCondToken {
    LParen,
    RParen,
    Eq,
    Neq,
    Lt,
    Lte,
    Gt,
    Gte,
    And,
    Or,
    Not,
    Ident(String),
    ValuePlaceholder(String),
}

fn tokenize_dynamo_condition(input: &str) -> Result<Vec<DdbCondToken>, String> {
    let bytes = input.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match b {
            b'(' => {
                tokens.push(DdbCondToken::LParen);
                i += 1;
            }
            b')' => {
                tokens.push(DdbCondToken::RParen);
                i += 1;
            }
            b'=' => {
                tokens.push(DdbCondToken::Eq);
                i += 1;
            }
            b'<' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                    tokens.push(DdbCondToken::Neq);
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    tokens.push(DdbCondToken::Lte);
                    i += 2;
                } else {
                    tokens.push(DdbCondToken::Lt);
                    i += 1;
                }
            }
            b'>' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    tokens.push(DdbCondToken::Gte);
                    i += 2;
                } else {
                    tokens.push(DdbCondToken::Gt);
                    i += 1;
                }
            }
            b':' => {
                let start = i;
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                if i == start + 1 {
                    return Err(
                        "invalid empty expression attribute value placeholder `:`".to_string()
                    );
                }
                tokens.push(DdbCondToken::ValuePlaceholder(input[start..i].to_string()));
            }
            c if c.is_ascii_alphabetic() || c == b'_' || c == b'#' => {
                let start = i;
                i += 1;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric()
                        || bytes[i] == b'_'
                        || bytes[i] == b'#'
                        || bytes[i] == b'.')
                {
                    i += 1;
                }
                let word = &input[start..i];
                if word.eq_ignore_ascii_case("AND") {
                    tokens.push(DdbCondToken::And);
                } else if word.eq_ignore_ascii_case("OR") {
                    tokens.push(DdbCondToken::Or);
                } else if word.eq_ignore_ascii_case("NOT") {
                    tokens.push(DdbCondToken::Not);
                } else {
                    tokens.push(DdbCondToken::Ident(word.to_string()));
                }
            }
            other => {
                return Err(format!(
                    "unsupported character `{}` in ConditionExpression",
                    other as char
                ));
            }
        }
    }

    if tokens.is_empty() {
        return Err("ConditionExpression must not be empty".to_string());
    }
    Ok(tokens)
}

struct DdbCondParser<'a> {
    tokens: &'a [DdbCondToken],
    pos: usize,
    item: Option<&'a Map<String, Value>>,
    expr_names: Option<&'a Map<String, Value>>,
    expr_values: Option<&'a Map<String, Value>>,
    depth: usize,
}

impl<'a> DdbCondParser<'a> {
    fn peek(&self) -> Option<&'a DdbCondToken> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<&'a DdbCondToken> {
        let tok = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn parse_or(&mut self) -> Result<bool, String> {
        self.depth += 1;
        if self.depth > 64 {
            return Err("ConditionExpression nesting depth exceeded".to_string());
        }
        let mut lhs = self.parse_and()?;
        while matches!(self.peek(), Some(DdbCondToken::Or)) {
            self.next();
            let rhs = self.parse_and()?;
            lhs = lhs || rhs;
        }
        self.depth -= 1;
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<bool, String> {
        let mut lhs = self.parse_not()?;
        while matches!(self.peek(), Some(DdbCondToken::And)) {
            self.next();
            let rhs = self.parse_not()?;
            lhs = lhs && rhs;
        }
        Ok(lhs)
    }

    fn parse_not(&mut self) -> Result<bool, String> {
        if matches!(self.peek(), Some(DdbCondToken::Not)) {
            self.next();
            return Ok(!self.parse_not()?);
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<bool, String> {
        if matches!(self.peek(), Some(DdbCondToken::LParen)) {
            self.next();
            let val = self.parse_or()?;
            if !matches!(self.next(), Some(DdbCondToken::RParen)) {
                return Err("missing closing `)` in ConditionExpression".to_string());
            }
            return Ok(val);
        }

        // Function calls: `attribute_not_exists(path)` or `attribute_exists(path)`
        if let Some(DdbCondToken::Ident(name)) = self.peek() {
            if matches!(self.tokens.get(self.pos + 1), Some(DdbCondToken::LParen)) {
                let fn_name = name.clone();
                self.next(); // consume fn_name
                self.next(); // consume '('
                let path_tok = match self.next() {
                    Some(DdbCondToken::Ident(p)) => p.clone(),
                    _ => return Err(format!("expected attribute path inside `{fn_name}(...)`")),
                };
                if !matches!(self.next(), Some(DdbCondToken::RParen)) {
                    return Err(format!(
                        "expected closing `)` after `{fn_name}({path_tok})`"
                    ));
                }
                let attr_val = self.resolve_attribute_path(&path_tok)?;
                return if fn_name.eq_ignore_ascii_case("attribute_not_exists") {
                    Ok(attr_val.is_none())
                } else if fn_name.eq_ignore_ascii_case("attribute_exists") {
                    Ok(attr_val.is_some())
                } else {
                    Err(format!(
                        "unsupported ConditionExpression function `{fn_name}`"
                    ))
                };
            }
        }

        // Comparison expression: `operand (= | <> | < | <= | > | >=) operand`
        let left_val = self.parse_operand()?;
        let op = match self.next() {
            Some(
                tok @ (DdbCondToken::Eq
                | DdbCondToken::Neq
                | DdbCondToken::Lt
                | DdbCondToken::Lte
                | DdbCondToken::Gt
                | DdbCondToken::Gte),
            ) => tok.clone(),
            Some(other) => {
                return Err(format!(
                    "unsupported or unexpected token `{other:?}` in ConditionExpression comparison"
                ))
            }
            None => return Err("expected comparison operator in ConditionExpression".to_string()),
        };
        let right_val = self.parse_operand()?;
        eval_dynamo_comparison(&op, left_val, right_val)
    }

    fn parse_operand(&mut self) -> Result<Option<&'a Value>, String> {
        match self.next() {
            Some(DdbCondToken::ValuePlaceholder(placeholder)) => {
                let val = self
                    .expr_values
                    .and_then(|m| m.get(placeholder))
                    .ok_or_else(|| {
                        format!("ExpressionAttributeValues missing placeholder `{placeholder}`")
                    })?;
                Ok(Some(val))
            }
            Some(DdbCondToken::Ident(path)) => self.resolve_attribute_path(path),
            Some(other) => Err(format!(
                "unexpected token `{other:?}` where operand was expected in ConditionExpression"
            )),
            None => Err("unexpected end of ConditionExpression".to_string()),
        }
    }

    fn resolve_attribute_path(&self, path: &str) -> Result<Option<&'a Value>, String> {
        let mut resolved_segments = Vec::new();
        for raw_seg in path.split('.') {
            if raw_seg.is_empty() {
                return Err(format!("invalid empty attribute path segment in `{path}`"));
            }
            if raw_seg.starts_with('#') {
                let mapped = self
                    .expr_names
                    .and_then(|m| m.get(raw_seg))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        format!("ExpressionAttributeNames missing placeholder `{raw_seg}`")
                    })?;
                resolved_segments.push(mapped);
            } else {
                resolved_segments.push(raw_seg);
            }
        }

        let Some(mut cur_map) = self.item else {
            return Ok(None);
        };
        for (idx, seg) in resolved_segments.iter().enumerate() {
            let Some(val) = cur_map.get(*seg) else {
                return Ok(None);
            };
            if idx + 1 == resolved_segments.len() {
                return Ok(Some(val));
            }
            let Some(next_map) = val
                .as_object()
                .and_then(|o| o.get("M"))
                .and_then(Value::as_object)
            else {
                return Ok(None);
            };
            cur_map = next_map;
        }
        Ok(None)
    }
}

fn eval_dynamo_comparison(
    op: &DdbCondToken,
    lhs: Option<&Value>,
    rhs: Option<&Value>,
) -> Result<bool, String> {
    let (Some(l), Some(r)) = (lhs, rhs) else {
        // Per DynamoDB semantics, comparison against a non-existent attribute evaluates to false.
        return Ok(false);
    };

    match op {
        DdbCondToken::Eq => Ok(dynamo_attr_values_equal(l, r)),
        DdbCondToken::Neq => Ok(!dynamo_attr_values_equal(l, r)),
        DdbCondToken::Lt | DdbCondToken::Lte | DdbCondToken::Gt | DdbCondToken::Gte => {
            let ord = compare_dynamo_ordered_values(l, r)?;
            Ok(match op {
                DdbCondToken::Lt => ord == std::cmp::Ordering::Less,
                DdbCondToken::Lte => ord != std::cmp::Ordering::Greater,
                DdbCondToken::Gt => ord == std::cmp::Ordering::Greater,
                DdbCondToken::Gte => ord != std::cmp::Ordering::Less,
                _ => unreachable!(),
            })
        }
        _ => Err("unsupported comparison operator in ConditionExpression".to_string()),
    }
}

fn dynamo_attr_values_equal(l: &Value, r: &Value) -> bool {
    if let (Some(ln), Some(rn)) = (
        l.as_object()
            .and_then(|o| o.get("N"))
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<f64>().ok()),
        r.as_object()
            .and_then(|o| o.get("N"))
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<f64>().ok()),
    ) {
        return ln == rn;
    }
    l == r
}

fn compare_dynamo_ordered_values(l: &Value, r: &Value) -> Result<std::cmp::Ordering, String> {
    let Some(lo) = l.as_object() else {
        return Err("DynamoDB AttributeValue must be an object".to_string());
    };
    let Some(ro) = r.as_object() else {
        return Err("DynamoDB AttributeValue must be an object".to_string());
    };
    if let (Some(ls), Some(rs)) = (
        lo.get("S").and_then(Value::as_str),
        ro.get("S").and_then(Value::as_str),
    ) {
        return Ok(ls.cmp(rs));
    }
    if let (Some(ln), Some(rn)) = (
        lo.get("N")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<f64>().ok()),
        ro.get("N")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<f64>().ok()),
    ) {
        return Ok(ln.total_cmp(&rn));
    }
    Err("ordered comparison requires matching S or N DynamoDB attribute types".to_string())
}

fn check_dynamo_condition_expression(
    req_obj: &Map<String, Value>,
    existing_item: Option<&Map<String, Value>>,
) -> Result<(), Box<Response<Full<Bytes>>>> {
    let Some(cond_val) = req_obj.get("ConditionExpression") else {
        return Ok(());
    };
    let Some(cond_str) = cond_val.as_str() else {
        return Err(Box::new(amz_error_json(
            StatusCode::BAD_REQUEST,
            "com.amazonaws.dynamodb.v20120810#ValidationException",
            "ConditionExpression must be a string",
        )));
    };
    let tokens = tokenize_dynamo_condition(cond_str).map_err(|msg| {
        Box::new(amz_error_json(
            StatusCode::BAD_REQUEST,
            "com.amazonaws.dynamodb.v20120810#ValidationException",
            &msg,
        ))
    })?;
    let expr_names = req_obj
        .get("ExpressionAttributeNames")
        .and_then(Value::as_object);
    let expr_values = req_obj
        .get("ExpressionAttributeValues")
        .and_then(Value::as_object);

    let mut parser = DdbCondParser {
        tokens: &tokens,
        pos: 0,
        item: existing_item,
        expr_names,
        expr_values,
        depth: 0,
    };
    let passed = parser.parse_or().map_err(|msg| {
        Box::new(amz_error_json(
            StatusCode::BAD_REQUEST,
            "com.amazonaws.dynamodb.v20120810#ValidationException",
            &msg,
        ))
    })?;
    if parser.pos < tokens.len() {
        return Err(Box::new(amz_error_json(
            StatusCode::BAD_REQUEST,
            "com.amazonaws.dynamodb.v20120810#ValidationException",
            "unexpected trailing tokens in ConditionExpression",
        )));
    }
    if !passed {
        return Err(Box::new(amz_error_json(
            StatusCode::BAD_REQUEST,
            "com.amazonaws.dynamodb.v20120810#ConditionalCheckFailedException",
            "The conditional request failed",
        )));
    }
    Ok(())
}

fn resolve_dynamo_attr_name<'a>(
    raw: &'a str,
    expr_names: Option<&'a Map<String, Value>>,
) -> Result<&'a str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty attribute name in UpdateExpression".to_string());
    }
    if trimmed.starts_with('#') {
        expr_names
            .and_then(|m| m.get(trimmed))
            .and_then(Value::as_str)
            .ok_or_else(|| format!("ExpressionAttributeNames missing placeholder `{trimmed}`"))
    } else {
        Ok(trimmed)
    }
}

fn apply_dynamo_update_expression(
    req_obj: &Map<String, Value>,
    expr: &str,
    item: &mut Map<String, Value>,
) -> Result<(), String> {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return Err("UpdateExpression must not be empty".to_string());
    }
    let expr_names = req_obj
        .get("ExpressionAttributeNames")
        .and_then(Value::as_object);
    let expr_values = req_obj
        .get("ExpressionAttributeValues")
        .and_then(Value::as_object);

    // Split top-level SET / REMOVE clauses
    let upper = trimmed.to_ascii_uppercase();
    if let Some(rest) = upper.strip_prefix("SET ") {
        let body = &trimmed[trimmed.len() - rest.len()..];
        for assign in body.split(',') {
            let (raw_lhs, raw_rhs) = assign
                .split_once('=')
                .ok_or_else(|| format!("invalid SET assignment `{assign}` in UpdateExpression"))?;
            let attr_name = resolve_dynamo_attr_name(raw_lhs, expr_names)?;
            let rhs_key = raw_rhs.trim();
            let val = expr_values.and_then(|m| m.get(rhs_key)).ok_or_else(|| {
                format!("ExpressionAttributeValues missing placeholder `{rhs_key}`")
            })?;
            item.insert(attr_name.to_string(), val.clone());
        }
        Ok(())
    } else if let Some(rest) = upper.strip_prefix("REMOVE ") {
        let body = &trimmed[trimmed.len() - rest.len()..];
        for raw_attr in body.split(',') {
            let attr_name = resolve_dynamo_attr_name(raw_attr, expr_names)?;
            item.remove(attr_name);
        }
        Ok(())
    } else {
        Err(format!("unsupported UpdateExpression clause `{trimmed}`"))
    }
}

// ---------------------------------------------------------------------------
// STS Handler (`Action=GetCallerIdentity` & `Action=AssumeRoleWithWebIdentity`)
// ---------------------------------------------------------------------------

fn handle_sts_action(action: &str, params: &BTreeMap<String, String>) -> Response<Full<Bytes>> {
    let req_id = next_request_id();

    match action {
        "GetCallerIdentity" => {
            let arn = format!(
                "arn:aws:sts::{AWS_LOCAL_ACCOUNT_ID}:assumed-role/makefast-local/makefast-session"
            );
            let xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><GetCallerIdentityResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/"><GetCallerIdentityResult><Arn>{arn}</Arn><UserId>AROA000000000000LOCAL:makefast-session</UserId><Account>{AWS_LOCAL_ACCOUNT_ID}</Account></GetCallerIdentityResult><ResponseMetadata><RequestId>{req_id}</RequestId></ResponseMetadata></GetCallerIdentityResponse>"#
            );
            xml_response(StatusCode::OK, xml)
        }
        "AssumeRoleWithWebIdentity" | "AssumeRole" => {
            let raw_role_arn = params
                .get("RoleArn")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty());

            let role_arn = if action == "AssumeRoleWithWebIdentity" {
                let Some(arn) = raw_role_arn else {
                    return sts_error_xml(
                        StatusCode::BAD_REQUEST,
                        "ValidationError",
                        "RoleArn is required",
                    );
                };
                if !is_valid_iam_role_arn(arn) {
                    return sts_error_xml(
                        StatusCode::BAD_REQUEST,
                        "ValidationError",
                        &format!("Invalid RoleArn format `{arn}`"),
                    );
                }
                arn
            } else if let Some(arn) = raw_role_arn {
                if !is_valid_iam_role_arn(arn) {
                    return sts_error_xml(
                        StatusCode::BAD_REQUEST,
                        "ValidationError",
                        &format!("Invalid RoleArn format `{arn}`"),
                    );
                }
                arn
            } else {
                "arn:aws:iam::000000000000:role/makefast-local"
            };

            let subject = if action == "AssumeRoleWithWebIdentity" {
                let token = params
                    .get("WebIdentityToken")
                    .map(|s| s.trim())
                    .unwrap_or_default();
                match validate_web_identity_jwt(token) {
                    Ok(sub) => sub,
                    Err((code, msg)) => {
                        return sts_error_xml(StatusCode::BAD_REQUEST, code, &msg);
                    }
                }
            } else {
                "repo:makefast/local:ref:refs/heads/main".to_string()
            };

            let role_name = role_arn
                .rsplit('/')
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or("makefast-local");
            let session_name = params
                .get("RoleSessionName")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or("makefast-local-session");
            let duration_secs = params
                .get("DurationSeconds")
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(3_600)
                .clamp(900, 43_200);

            let expiration = (Utc::now() + ChronoDuration::seconds(duration_secs))
                .to_rfc3339_opts(SecondsFormat::Secs, true);
            let assumed_arn = format!(
                "arn:aws:sts::{AWS_LOCAL_ACCOUNT_ID}:assumed-role/{role_name}/{session_name}"
            );

            let mut ak_rand = [0u8; 8];
            let mut sk_rand = [0u8; 24];
            let mut tok_rand = [0u8; 32];
            OsRng.fill_bytes(&mut ak_rand);
            OsRng.fill_bytes(&mut sk_rand);
            OsRng.fill_bytes(&mut tok_rand);

            let access_key_id = format!("ASIA{}", hex::encode(ak_rand).to_ascii_uppercase());
            let secret_access_key = URL_SAFE_NO_PAD.encode(sk_rand);
            let session_token = format!("mf-local-sts-{}", URL_SAFE_NO_PAD.encode(tok_rand));

            if action == "AssumeRole" {
                let xml = format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?><AssumeRoleResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/"><AssumeRoleResult><Credentials><AccessKeyId>{}</AccessKeyId><SecretAccessKey>{}</SecretAccessKey><SessionToken>{}</SessionToken><Expiration>{}</Expiration></Credentials><AssumedRoleUser><AssumedRoleId>AROA000000000000LOCAL:{}</AssumedRoleId><Arn>{}</Arn></AssumedRoleUser></AssumeRoleResult><ResponseMetadata><RequestId>{req_id}</RequestId></ResponseMetadata></AssumeRoleResponse>"#,
                    xml_escape(&access_key_id),
                    xml_escape(&secret_access_key),
                    xml_escape(&session_token),
                    xml_escape(&expiration),
                    xml_escape(session_name),
                    xml_escape(&assumed_arn),
                );
                return xml_response(StatusCode::OK, xml);
            }

            let xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><AssumeRoleWithWebIdentityResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/"><AssumeRoleWithWebIdentityResult><Credentials><AccessKeyId>{}</AccessKeyId><SecretAccessKey>{}</SecretAccessKey><SessionToken>{}</SessionToken><Expiration>{}</Expiration></Credentials><SubjectFromWebIdentityToken>{}</SubjectFromWebIdentityToken><AssumedRoleUser><AssumedRoleId>AROA000000000000LOCAL:{}</AssumedRoleId><Arn>{}</Arn></AssumedRoleUser><Provider>makefast.local</Provider></AssumeRoleWithWebIdentityResult><ResponseMetadata><RequestId>{req_id}</RequestId></ResponseMetadata></AssumeRoleWithWebIdentityResponse>"#,
                xml_escape(&access_key_id),
                xml_escape(&secret_access_key),
                xml_escape(&session_token),
                xml_escape(&expiration),
                xml_escape(&subject),
                xml_escape(session_name),
                xml_escape(&assumed_arn),
            );
            xml_response(StatusCode::OK, xml)
        }
        _ => xml_response(
            StatusCode::BAD_REQUEST,
            r#"<?xml version="1.0" encoding="UTF-8"?><ErrorResponse><Error><Code>InvalidAction</Code></Error></ErrorResponse>"#.to_string(),
        ),
    }
}

fn sts_error_xml(status: StatusCode, code: &str, message: &str) -> Response<Full<Bytes>> {
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><ErrorResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/"><Error><Type>Sender</Type><Code>{}</Code><Message>{}</Message></Error></ErrorResponse>"#,
        xml_escape(code),
        xml_escape(message),
    );
    xml_response(status, xml)
}

fn is_valid_iam_role_arn(arn: &str) -> bool {
    let parts: Vec<&str> = arn.split(':').collect();
    if parts.len() != 6 {
        return false;
    }
    if parts[0] != "arn" {
        return false;
    }
    if !parts[1].starts_with("aws")
        || !parts[1]
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return false;
    }
    if parts[2] != "iam" || !parts[3].is_empty() {
        return false;
    }
    if parts[4].len() != 12 || !parts[4].bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Some(role_path) = parts[5].strip_prefix("role/") else {
        return false;
    };
    !role_path.is_empty() && !role_path.ends_with('/')
}

fn validate_web_identity_jwt(jwt: &str) -> Result<String, (&'static str, String)> {
    let trimmed = jwt.trim();
    if trimmed.is_empty() {
        return Err((
            "InvalidIdentityToken",
            "WebIdentityToken must not be empty".to_string(),
        ));
    }
    let parts: Vec<&str> = trimmed.split('.').collect();
    if parts.len() != 3 || parts.iter().any(|p| p.is_empty()) {
        return Err((
            "InvalidIdentityToken",
            "WebIdentityToken must be a 3-segment JWT (header.payload.signature)".to_string(),
        ));
    }

    let header_bytes = URL_SAFE_NO_PAD
        .decode(parts[0].trim_end_matches('='))
        .map_err(|_| {
            (
                "InvalidIdentityToken",
                "JWT header is not valid base64url".to_string(),
            )
        })?;
    let header_json: Value = serde_json::from_slice(&header_bytes).map_err(|_| {
        (
            "InvalidIdentityToken",
            "JWT header is not valid JSON".to_string(),
        )
    })?;
    let Some(header_obj) = header_json.as_object() else {
        return Err((
            "InvalidIdentityToken",
            "JWT header must be a JSON object".to_string(),
        ));
    };
    if let Some(alg) = header_obj.get("alg").and_then(Value::as_str) {
        if alg.trim().is_empty() || alg.eq_ignore_ascii_case("none") {
            return Err((
                "InvalidIdentityToken",
                "JWT header `alg` must not be empty or `none`".to_string(),
            ));
        }
    }

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(parts[1].trim_end_matches('='))
        .map_err(|_| {
            (
                "InvalidIdentityToken",
                "JWT payload is not valid base64url".to_string(),
            )
        })?;
    let payload_json: Value = serde_json::from_slice(&payload_bytes).map_err(|_| {
        (
            "InvalidIdentityToken",
            "JWT payload is not valid JSON".to_string(),
        )
    })?;
    let Some(payload_obj) = payload_json.as_object() else {
        return Err((
            "InvalidIdentityToken",
            "JWT payload must be a JSON object".to_string(),
        ));
    };

    let Some(sub) = payload_obj
        .get("sub")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err((
            "InvalidIdentityToken",
            "JWT payload missing non-empty `sub` claim".to_string(),
        ));
    };

    if let Some(iss_val) = payload_obj.get("iss") {
        let valid_iss = iss_val
            .as_str()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        if !valid_iss {
            return Err((
                "InvalidIdentityToken",
                "JWT payload `iss` claim must be a non-empty string".to_string(),
            ));
        }
    }

    if let Some(exp_val) = payload_obj.get("exp") {
        let Some(exp_secs) = exp_val.as_i64() else {
            return Err((
                "InvalidIdentityToken",
                "JWT payload `exp` claim must be an integer Unix timestamp".to_string(),
            ));
        };
        if exp_secs <= Utc::now().timestamp() {
            return Err((
                "ExpiredTokenException",
                "WebIdentityToken JWT `exp` claim is expired".to_string(),
            ));
        }
    }

    let sig_part = parts[2].trim_end_matches('=');
    if sig_part.is_empty()
        || !sig_part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err((
            "InvalidIdentityToken",
            "JWT signature segment is not valid base64url".to_string(),
        ));
    }

    Ok(sub.to_string())
}

fn parse_http_byte_range(range_header: &str, total_len: usize) -> Option<(usize, usize)> {
    if total_len == 0 {
        return None;
    }
    let spec = range_header.trim().strip_prefix("bytes=")?;
    // Single byte-range-spec (`start-end`, `start-`, or `-suffix`)
    let first_range = spec.split(',').next()?.trim();
    let (raw_start, raw_end) = first_range.split_once('-')?;
    let start_str = raw_start.trim();
    let end_str = raw_end.trim();

    if start_str.is_empty() {
        let suffix_len: usize = end_str.parse().ok()?;
        if suffix_len == 0 {
            return None;
        }
        let start = total_len.saturating_sub(suffix_len);
        Some((start, total_len - 1))
    } else {
        let start: usize = start_str.parse().ok()?;
        if start >= total_len {
            return None;
        }
        let end = if end_str.is_empty() {
            total_len - 1
        } else {
            let parsed_end: usize = end_str.parse().ok()?;
            if parsed_end < start {
                return None;
            }
            parsed_end.min(total_len - 1)
        };
        Some((start, end))
    }
}

// ---------------------------------------------------------------------------
// KMS Handler (`X-Amz-Target: TrentService.*` — Real AES-256-GCM)
// ---------------------------------------------------------------------------

const KMS_ENVELOPE_MAGIC: &[u8; 6] = b"MFKMS1";

fn create_kms_key_in_state(
    state: &mut EmulatorState,
    description: &str,
    alias: Option<&str>,
) -> KmsKeyRecord {
    let mut raw_key = [0u8; 32];
    OsRng.fill_bytes(&mut raw_key);
    let raw_key_hex = hex::encode(raw_key);

    let mut id_bytes = [0u8; 16];
    OsRng.fill_bytes(&mut id_bytes);
    id_bytes[6] = (id_bytes[6] & 0x0f) | 0x40;
    id_bytes[8] = (id_bytes[8] & 0x3f) | 0x80;
    let key_id = format!(
        "{}-{}-{}-{}-{}",
        hex::encode(&id_bytes[0..4]),
        hex::encode(&id_bytes[4..6]),
        hex::encode(&id_bytes[6..8]),
        hex::encode(&id_bytes[8..10]),
        hex::encode(&id_bytes[10..16]),
    );
    let arn = format!("arn:aws:kms:{AWS_LOCAL_REGION}:{AWS_LOCAL_ACCOUNT_ID}:key/{key_id}");
    let rec = KmsKeyRecord {
        key_id: key_id.clone(),
        arn,
        description: description.to_string(),
        created_epoch_secs: Utc::now().timestamp(),
        enabled: true,
        raw_key_hex,
    };
    state.kms_keys.insert(key_id.clone(), rec.clone());
    if let Some(alias_name) = alias.map(str::trim).filter(|s| !s.is_empty()) {
        let normalized_alias = if alias_name.starts_with("alias/") {
            alias_name.to_string()
        } else {
            format!("alias/{alias_name}")
        };
        state.kms_aliases.insert(normalized_alias, key_id);
    }
    rec
}

fn ensure_default_ssm_kms_key(state: &mut EmulatorState) -> String {
    if let Some(ref existing) = state.default_ssm_kms_key_id {
        if state.kms_keys.contains_key(existing) {
            return existing.clone();
        }
    }
    let rec = create_kms_key_in_state(
        state,
        "Default Makefast SSM Parameter Store AES-256-GCM CMK",
        Some("alias/aws/ssm"),
    );
    state.default_ssm_kms_key_id = Some(rec.key_id.clone());
    rec.key_id
}

fn ensure_default_secrets_kms_key(state: &mut EmulatorState) -> String {
    if let Some(ref existing) = state.default_secrets_kms_key_id {
        if state.kms_keys.contains_key(existing) {
            return existing.clone();
        }
    }
    let rec = create_kms_key_in_state(
        state,
        "Default Makefast Secrets Manager AES-256-GCM CMK",
        Some("alias/aws/secretsmanager"),
    );
    state.default_secrets_kms_key_id = Some(rec.key_id.clone());
    rec.key_id
}

fn resolve_kms_key_record<'a>(state: &'a EmulatorState, key_ref: &str) -> Option<&'a KmsKeyRecord> {
    let trimmed = key_ref.trim();
    if let Some(rec) = state.kms_keys.get(trimmed) {
        return Some(rec);
    }
    if let Some((_, after_key)) = trimmed.rsplit_once(":key/") {
        if let Some(rec) = state.kms_keys.get(after_key) {
            return Some(rec);
        }
    }
    let alias_lookup = if let Some((_, after_alias)) = trimmed.rsplit_once(":alias/") {
        Some(format!("alias/{after_alias}"))
    } else if trimmed.starts_with("alias/") {
        Some(trimmed.to_string())
    } else {
        None
    };
    if let Some(alias_key) = alias_lookup {
        if let Some(target_id) = state.kms_aliases.get(&alias_key) {
            return state.kms_keys.get(target_id);
        }
    }
    None
}

fn canonical_encryption_context_aad(ctx_val: Option<&Value>) -> Result<Vec<u8>, String> {
    let Some(val) = ctx_val else {
        return Ok(Vec::new());
    };
    if val.is_null() {
        return Ok(Vec::new());
    }
    let Some(obj) = val.as_object() else {
        return Err("EncryptionContext must be a JSON string map".to_string());
    };
    if obj.is_empty() {
        return Ok(Vec::new());
    }
    let mut sorted = BTreeMap::new();
    for (k, v) in obj {
        let Some(s) = v.as_str() else {
            return Err(format!(
                "EncryptionContext value for `{k}` must be a string"
            ));
        };
        sorted.insert(k.clone(), s.to_string());
    }
    serde_json::to_vec(&sorted).map_err(|e| e.to_string())
}

fn kms_encrypt_bytes(
    key_rec: &KmsKeyRecord,
    plaintext: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>, String> {
    if !key_rec.enabled {
        return Err(format!("KMS key `{}` is disabled", key_rec.key_id));
    }
    let raw_key_vec =
        hex::decode(&key_rec.raw_key_hex).map_err(|e| format!("corrupt KMS key material: {e}"))?;
    let raw_key_arr: [u8; 32] = raw_key_vec
        .try_into()
        .map_err(|_| "KMS key material must be 32 bytes (256 bits)".to_string())?;

    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&raw_key_arr));
    let mut nonce_bytes = [0u8; 12];
    OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);

    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| "AES-256-GCM encryption failed".to_string())?;

    let key_id_bytes = key_rec.key_id.as_bytes();
    let key_id_len = u16::try_from(key_id_bytes.len())
        .map_err(|_| "KMS key_id exceeds u16 frame limit".to_string())?;

    let mut envelope = Vec::with_capacity(
        KMS_ENVELOPE_MAGIC.len() + 2 + key_id_bytes.len() + 12 + ciphertext.len(),
    );
    envelope.extend_from_slice(KMS_ENVELOPE_MAGIC);
    envelope.extend_from_slice(&key_id_len.to_be_bytes());
    envelope.extend_from_slice(key_id_bytes);
    envelope.extend_from_slice(&nonce_bytes);
    envelope.extend_from_slice(&ciphertext);
    Ok(envelope)
}

fn kms_decrypt_bytes<'a>(
    state: &'a EmulatorState,
    envelope: &[u8],
    expected_key_ref: Option<&str>,
    aad: &[u8],
) -> Result<(&'a KmsKeyRecord, Vec<u8>), String> {
    if envelope.len() < KMS_ENVELOPE_MAGIC.len() + 2 + 12 + 16 {
        return Err("ciphertext blob is too short".to_string());
    }
    if &envelope[..KMS_ENVELOPE_MAGIC.len()] != KMS_ENVELOPE_MAGIC {
        return Err("unrecognized KMS ciphertext envelope header".to_string());
    }
    let key_id_len = u16::from_be_bytes([envelope[6], envelope[7]]) as usize;
    let header_end = 8 + key_id_len;
    if envelope.len() < header_end + 12 + 16 {
        return Err("truncated KMS ciphertext envelope".to_string());
    }
    let key_id = std::str::from_utf8(&envelope[8..header_end])
        .map_err(|_| "invalid UTF-8 key_id in KMS envelope".to_string())?;

    let Some(key_rec) = state.kms_keys.get(key_id) else {
        return Err(format!("KMS key `{key_id}` not found"));
    };

    if let Some(expected_ref) = expected_key_ref.map(str::trim).filter(|s| !s.is_empty()) {
        let Some(expected_rec) = resolve_kms_key_record(state, expected_ref) else {
            return Err(format!("KMS key `{expected_ref}` not found"));
        };
        if expected_rec.key_id != key_rec.key_id {
            return Err("KeyId does not match the CMK used to encrypt ciphertext".to_string());
        }
    }

    if !key_rec.enabled {
        return Err(format!("KMS key `{}` is disabled", key_rec.key_id));
    }

    let raw_key_vec =
        hex::decode(&key_rec.raw_key_hex).map_err(|e| format!("corrupt KMS key material: {e}"))?;
    let raw_key_arr: [u8; 32] = raw_key_vec
        .try_into()
        .map_err(|_| "KMS key material must be 32 bytes".to_string())?;

    let nonce_slice = &envelope[header_end..header_end + 12];
    let ct_slice = &envelope[header_end + 12..];

    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&raw_key_arr));
    let nonce = Nonce::from_slice(nonce_slice);

    let plaintext = cipher
        .decrypt(nonce, Payload { msg: ct_slice, aad })
        .map_err(|_| "AES-256-GCM authentication tag verification failed".to_string())?;

    Ok((key_rec, plaintext))
}

fn handle_kms_json(server: &AwsEmulatorServer, op: &str, body: &[u8]) -> Response<Full<Bytes>> {
    let payload: Value = if body.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(body) {
            Ok(v) => v,
            Err(e) => {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "SerializationException",
                    &format!("invalid JSON: {e}"),
                )
            }
        }
    };
    let Some(obj) = payload.as_object() else {
        return amz_error_json_v1_1(
            StatusCode::BAD_REQUEST,
            "ValidationException",
            "expected JSON object",
        );
    };

    let Ok(mut guard) = server.lock_state() else {
        return amz_error_json_v1_1(
            StatusCode::INTERNAL_SERVER_ERROR,
            "KMSInternalException",
            "lock poisoned",
        );
    };

    match op {
        "CreateKey" => {
            let description = obj
                .get("Description")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let alias = obj.get("Alias").and_then(Value::as_str);
            let rec = create_kms_key_in_state(&mut guard, description, alias);
            amz_json_response_v1_1(
                StatusCode::OK,
                &json!({
                    "KeyMetadata": {
                        "AWSAccountId": AWS_LOCAL_ACCOUNT_ID,
                        "KeyId": rec.key_id,
                        "Arn": rec.arn,
                        "CreationDate": rec.created_epoch_secs,
                        "Enabled": rec.enabled,
                        "Description": rec.description,
                        "KeyUsage": "ENCRYPT_DECRYPT",
                        "KeyState": "Enabled",
                        "KeySpec": "SYMMETRIC_DEFAULT",
                        "CustomerMasterKeySpec": "SYMMETRIC_DEFAULT",
                        "EncryptionAlgorithms": ["SYMMETRIC_DEFAULT"],
                    }
                }),
            )
        }
        "CreateAlias" => {
            let Some(alias_name) = obj
                .get("AliasName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| s.starts_with("alias/"))
            else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    "AliasName must start with `alias/`",
                );
            };
            let Some(target_ref) = obj.get("TargetKeyId").and_then(Value::as_str) else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    "missing TargetKeyId",
                );
            };
            let Some(target_id) =
                resolve_kms_key_record(&guard, target_ref).map(|r| r.key_id.clone())
            else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "NotFoundException",
                    &format!("Key `{target_ref}` not found"),
                );
            };
            guard.kms_aliases.insert(alias_name.to_string(), target_id);
            amz_json_response_v1_1(StatusCode::OK, &json!({}))
        }
        "DescribeKey" => {
            let Some(key_ref) = obj.get("KeyId").and_then(Value::as_str) else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    "missing KeyId",
                );
            };
            let Some(rec) = resolve_kms_key_record(&guard, key_ref) else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "NotFoundException",
                    &format!("Key `{key_ref}` not found"),
                );
            };
            let key_state = if rec.enabled { "Enabled" } else { "Disabled" };
            amz_json_response_v1_1(
                StatusCode::OK,
                &json!({
                    "KeyMetadata": {
                        "AWSAccountId": AWS_LOCAL_ACCOUNT_ID,
                        "KeyId": rec.key_id,
                        "Arn": rec.arn,
                        "CreationDate": rec.created_epoch_secs,
                        "Enabled": rec.enabled,
                        "Description": rec.description,
                        "KeyUsage": "ENCRYPT_DECRYPT",
                        "KeyState": key_state,
                        "KeySpec": "SYMMETRIC_DEFAULT",
                        "EncryptionAlgorithms": ["SYMMETRIC_DEFAULT"],
                    }
                }),
            )
        }
        "DisableKey" | "EnableKey" => {
            let Some(key_ref) = obj.get("KeyId").and_then(Value::as_str) else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    "missing KeyId",
                );
            };
            let Some(key_id) = resolve_kms_key_record(&guard, key_ref).map(|r| r.key_id.clone())
            else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "NotFoundException",
                    &format!("Key `{key_ref}` not found"),
                );
            };
            if let Some(rec) = guard.kms_keys.get_mut(&key_id) {
                rec.enabled = op == "EnableKey";
            }
            amz_json_response_v1_1(StatusCode::OK, &json!({}))
        }
        "ListKeys" => {
            let keys: Vec<Value> = guard
                .kms_keys
                .values()
                .map(|k| json!({ "KeyId": k.key_id, "KeyArn": k.arn }))
                .collect();
            amz_json_response_v1_1(
                StatusCode::OK,
                &json!({
                    "Keys": keys,
                    "Truncated": false,
                }),
            )
        }
        "Encrypt" => {
            let Some(key_ref) = obj.get("KeyId").and_then(Value::as_str) else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    "missing KeyId",
                );
            };
            let Some(pt_b64) = obj.get("Plaintext").and_then(Value::as_str) else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    "missing Base64 Plaintext",
                );
            };
            let Ok(plaintext) = BASE64_STD.decode(pt_b64.trim()) else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "SerializationException",
                    "Plaintext must be valid standard Base64",
                );
            };
            if plaintext.len() > MAX_KMS_ENCRYPT_PLAINTEXT_BYTES {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    &format!(
                        "Plaintext size {} exceeds maximum of {MAX_KMS_ENCRYPT_PLAINTEXT_BYTES} bytes",
                        plaintext.len()
                    ),
                );
            }
            let aad = match canonical_encryption_context_aad(obj.get("EncryptionContext")) {
                Ok(a) => a,
                Err(msg) => {
                    return amz_error_json_v1_1(
                        StatusCode::BAD_REQUEST,
                        "ValidationException",
                        &msg,
                    )
                }
            };
            let Some(key_rec) = resolve_kms_key_record(&guard, key_ref) else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "NotFoundException",
                    &format!("Key `{key_ref}` not found"),
                );
            };
            match kms_encrypt_bytes(key_rec, &plaintext, &aad) {
                Ok(envelope) => amz_json_response_v1_1(
                    StatusCode::OK,
                    &json!({
                        "CiphertextBlob": BASE64_STD.encode(envelope),
                        "KeyId": key_rec.arn,
                        "EncryptionAlgorithm": "SYMMETRIC_DEFAULT",
                    }),
                ),
                Err(msg) => {
                    amz_error_json_v1_1(StatusCode::BAD_REQUEST, "KMSInvalidStateException", &msg)
                }
            }
        }
        "Decrypt" => {
            let Some(ct_b64) = obj.get("CiphertextBlob").and_then(Value::as_str) else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    "missing CiphertextBlob",
                );
            };
            let Ok(envelope) = BASE64_STD.decode(ct_b64.trim()) else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "InvalidCiphertextException",
                    "CiphertextBlob is not valid Base64",
                );
            };
            let aad = match canonical_encryption_context_aad(obj.get("EncryptionContext")) {
                Ok(a) => a,
                Err(msg) => {
                    return amz_error_json_v1_1(
                        StatusCode::BAD_REQUEST,
                        "ValidationException",
                        &msg,
                    )
                }
            };
            let expected_key = obj.get("KeyId").and_then(Value::as_str);
            match kms_decrypt_bytes(&guard, &envelope, expected_key, &aad) {
                Ok((key_rec, plaintext)) => amz_json_response_v1_1(
                    StatusCode::OK,
                    &json!({
                        "KeyId": key_rec.arn,
                        "Plaintext": BASE64_STD.encode(plaintext),
                        "EncryptionAlgorithm": "SYMMETRIC_DEFAULT",
                    }),
                ),
                Err(msg) => {
                    amz_error_json_v1_1(StatusCode::BAD_REQUEST, "InvalidCiphertextException", &msg)
                }
            }
        }
        "GenerateDataKey" => {
            let Some(key_ref) = obj.get("KeyId").and_then(Value::as_str) else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    "missing KeyId",
                );
            };
            let key_len = if let Some(num_bytes) = obj.get("NumberOfBytes").and_then(Value::as_u64)
            {
                if !(1..=1_024).contains(&num_bytes) {
                    return amz_error_json_v1_1(
                        StatusCode::BAD_REQUEST,
                        "ValidationException",
                        "NumberOfBytes must be between 1 and 1024",
                    );
                }
                num_bytes as usize
            } else {
                match obj.get("KeySpec").and_then(Value::as_str) {
                    Some("AES_128") => 16,
                    Some("AES_256") | None => 32,
                    Some(other) => {
                        return amz_error_json_v1_1(
                            StatusCode::BAD_REQUEST,
                            "ValidationException",
                            &format!("unsupported KeySpec `{other}`"),
                        )
                    }
                }
            };
            let aad = match canonical_encryption_context_aad(obj.get("EncryptionContext")) {
                Ok(a) => a,
                Err(msg) => {
                    return amz_error_json_v1_1(
                        StatusCode::BAD_REQUEST,
                        "ValidationException",
                        &msg,
                    )
                }
            };
            let Some(key_rec) = resolve_kms_key_record(&guard, key_ref) else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "NotFoundException",
                    &format!("Key `{key_ref}` not found"),
                );
            };

            let mut data_key = vec![0u8; key_len];
            OsRng.fill_bytes(&mut data_key);

            match kms_encrypt_bytes(key_rec, &data_key, &aad) {
                Ok(envelope) => amz_json_response_v1_1(
                    StatusCode::OK,
                    &json!({
                        "KeyId": key_rec.arn,
                        "Plaintext": BASE64_STD.encode(&data_key),
                        "CiphertextBlob": BASE64_STD.encode(envelope),
                    }),
                ),
                Err(msg) => {
                    amz_error_json_v1_1(StatusCode::BAD_REQUEST, "KMSInvalidStateException", &msg)
                }
            }
        }
        _ => amz_error_json_v1_1(
            StatusCode::BAD_REQUEST,
            "InvalidAction",
            &format!("unsupported KMS operation `{op}`"),
        ),
    }
}

// ---------------------------------------------------------------------------
// Secrets Manager Handler (`X-Amz-Target: secretsmanager.*`)
// ---------------------------------------------------------------------------

fn resolve_secret_key(state: &EmulatorState, secret_id: &str) -> Option<String> {
    let trimmed = secret_id.trim();
    if state.secrets.contains_key(trimmed) {
        return Some(trimmed.to_string());
    }
    state
        .secrets
        .values()
        .find(|s| s.arn == trimmed)
        .map(|s| s.name.clone())
}

fn handle_secretsmanager_json(
    server: &AwsEmulatorServer,
    op: &str,
    body: &[u8],
) -> Response<Full<Bytes>> {
    let payload: Value = if body.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(body) {
            Ok(v) => v,
            Err(e) => {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "SerializationException",
                    &format!("invalid JSON: {e}"),
                )
            }
        }
    };
    let Some(obj) = payload.as_object() else {
        return amz_error_json_v1_1(
            StatusCode::BAD_REQUEST,
            "ValidationException",
            "expected JSON object",
        );
    };

    let Ok(mut guard) = server.lock_state() else {
        return amz_error_json_v1_1(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalServiceError",
            "lock poisoned",
        );
    };

    match op {
        "CreateSecret" => {
            let Some(name) = obj
                .get("Name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "InvalidParameterException",
                    "missing Name",
                );
            };
            if guard.secrets.contains_key(name) {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "ResourceExistsException",
                    &format!("Secret `{name}` already exists"),
                );
            }

            let kms_key_id = if let Some(kref) = obj
                .get("KmsKeyId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let Some(rec) = resolve_kms_key_record(&guard, kref) else {
                    return amz_error_json_v1_1(
                        StatusCode::BAD_REQUEST,
                        "EncryptionFailure",
                        &format!("KMS key `{kref}` not found"),
                    );
                };
                rec.key_id.clone()
            } else {
                ensure_default_secrets_kms_key(&mut guard)
            };

            let suffix = &sha256_hex(format!("{name}:{}", next_request_id()).as_bytes())[..6];
            let arn = format!(
                "arn:aws:secretsmanager:{AWS_LOCAL_REGION}:{AWS_LOCAL_ACCOUNT_ID}:secret:{name}-{suffix}"
            );
            let now_secs = Utc::now().timestamp();

            let secret_str = obj.get("SecretString").and_then(Value::as_str);
            let secret_bin = obj.get("SecretBinary").and_then(Value::as_str);

            let mut versions = BTreeMap::new();
            let mut returned_version_id: Option<String> = None;

            if secret_str.is_some() || secret_bin.is_some() {
                let (raw_bytes, is_binary) = if let Some(s) = secret_str {
                    (s.as_bytes().to_vec(), false)
                } else {
                    let b64 = secret_bin.unwrap_or_default();
                    let Ok(decoded) = BASE64_STD.decode(b64.trim()) else {
                        return amz_error_json_v1_1(
                            StatusCode::BAD_REQUEST,
                            "InvalidParameterException",
                            "SecretBinary must be valid Base64",
                        );
                    };
                    (decoded, true)
                };

                let aad = format!("SECRET_ARN:{arn}");
                let Some(kms_rec) = guard.kms_keys.get(&kms_key_id) else {
                    return amz_error_json_v1_1(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "EncryptionFailure",
                        "missing KMS key",
                    );
                };
                let Ok(ct_env) = kms_encrypt_bytes(kms_rec, &raw_bytes, aad.as_bytes()) else {
                    return amz_error_json_v1_1(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "EncryptionFailure",
                        "failed to encrypt secret",
                    );
                };
                let version_id = obj
                    .get("ClientRequestToken")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        format!(
                            "ver-{}",
                            &sha256_hex(format!("{arn}:1:{}", next_request_id()).as_bytes())[..16]
                        )
                    });
                versions.insert(
                    version_id.clone(),
                    SecretVersionRecord {
                        version_id: version_id.clone(),
                        ciphertext_b64: BASE64_STD.encode(ct_env),
                        is_binary,
                        version_stages: vec!["AWSCURRENT".to_string()],
                        created_epoch_secs: now_secs,
                    },
                );
                returned_version_id = Some(version_id);
            }

            let description = obj
                .get("Description")
                .and_then(Value::as_str)
                .map(str::to_string);

            guard.secrets.insert(
                name.to_string(),
                SecretRecord {
                    name: name.to_string(),
                    arn: arn.clone(),
                    description,
                    kms_key_id,
                    created_epoch_secs: now_secs,
                    last_changed_epoch_secs: now_secs,
                    versions,
                },
            );

            let mut resp = Map::new();
            resp.insert("ARN".to_string(), Value::String(arn));
            resp.insert("Name".to_string(), Value::String(name.to_string()));
            if let Some(vid) = returned_version_id {
                resp.insert("VersionId".to_string(), Value::String(vid));
            }
            amz_json_response_v1_1(StatusCode::OK, &Value::Object(resp))
        }
        "PutSecretValue" => {
            let Some(secret_id) = obj.get("SecretId").and_then(Value::as_str) else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "InvalidParameterException",
                    "missing SecretId",
                );
            };
            let Some(secret_key) = resolve_secret_key(&guard, secret_id) else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "ResourceNotFoundException",
                    &format!("Secret `{secret_id}` not found"),
                );
            };

            let secret_str = obj.get("SecretString").and_then(Value::as_str);
            let secret_bin = obj.get("SecretBinary").and_then(Value::as_str);
            let (raw_bytes, is_binary) = if let Some(s) = secret_str {
                (s.as_bytes().to_vec(), false)
            } else if let Some(b64) = secret_bin {
                let Ok(decoded) = BASE64_STD.decode(b64.trim()) else {
                    return amz_error_json_v1_1(
                        StatusCode::BAD_REQUEST,
                        "InvalidParameterException",
                        "SecretBinary must be valid Base64",
                    );
                };
                (decoded, true)
            } else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "InvalidParameterException",
                    "must provide SecretString or SecretBinary",
                );
            };

            let (arn, kms_key_id) = {
                let s = guard.secrets.get(&secret_key).unwrap();
                (s.arn.clone(), s.kms_key_id.clone())
            };
            let aad = format!("SECRET_ARN:{arn}");
            let Some(kms_rec) = guard.kms_keys.get(&kms_key_id) else {
                return amz_error_json_v1_1(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "EncryptionFailure",
                    "missing KMS key",
                );
            };
            let Ok(ct_env) = kms_encrypt_bytes(kms_rec, &raw_bytes, aad.as_bytes()) else {
                return amz_error_json_v1_1(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "EncryptionFailure",
                    "failed to encrypt secret value",
                );
            };

            let stages: Vec<String> = obj
                .get("VersionStages")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .filter(|v: &Vec<String>| !v.is_empty())
                .unwrap_or_else(|| vec!["AWSCURRENT".to_string()]);

            let version_id = obj
                .get("ClientRequestToken")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    format!(
                        "ver-{}",
                        &sha256_hex(format!("{arn}:{}", next_request_id()).as_bytes())[..16]
                    )
                });
            let now_secs = Utc::now().timestamp();

            let secret = guard.secrets.get_mut(&secret_key).unwrap();
            if stages.iter().any(|st| st == "AWSCURRENT") {
                for ver in secret.versions.values_mut() {
                    if ver.version_stages.iter().any(|st| st == "AWSCURRENT") {
                        ver.version_stages.retain(|st| st != "AWSCURRENT");
                        if !ver.version_stages.iter().any(|st| st == "AWSPREVIOUS") {
                            ver.version_stages.push("AWSPREVIOUS".to_string());
                        }
                    } else {
                        ver.version_stages.retain(|st| st != "AWSPREVIOUS");
                    }
                }
            }
            secret.last_changed_epoch_secs = now_secs;
            secret.versions.insert(
                version_id.clone(),
                SecretVersionRecord {
                    version_id: version_id.clone(),
                    ciphertext_b64: BASE64_STD.encode(ct_env),
                    is_binary,
                    version_stages: stages.clone(),
                    created_epoch_secs: now_secs,
                },
            );

            amz_json_response_v1_1(
                StatusCode::OK,
                &json!({
                    "ARN": arn,
                    "Name": secret_key,
                    "VersionId": version_id,
                    "VersionStages": stages,
                }),
            )
        }
        "GetSecretValue" => {
            let Some(secret_id) = obj.get("SecretId").and_then(Value::as_str) else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "InvalidParameterException",
                    "missing SecretId",
                );
            };
            let Some(secret_key) = resolve_secret_key(&guard, secret_id) else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "ResourceNotFoundException",
                    &format!("Secret `{secret_id}` not found"),
                );
            };
            let secret = guard.secrets.get(&secret_key).unwrap();

            let requested_vid = obj
                .get("VersionId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let requested_stage = obj
                .get("VersionStage")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("AWSCURRENT");

            let version_opt = if let Some(vid) = requested_vid {
                secret.versions.get(vid)
            } else {
                secret
                    .versions
                    .values()
                    .find(|v| v.version_stages.iter().any(|st| st == requested_stage))
            };

            let Some(ver) = version_opt else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "ResourceNotFoundException",
                    "requested secret version not found",
                );
            };

            let Ok(ct_env) = BASE64_STD.decode(&ver.ciphertext_b64) else {
                return amz_error_json_v1_1(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "DecryptionFailure",
                    "corrupt secret ciphertext",
                );
            };
            let aad = format!("SECRET_ARN:{}", secret.arn);
            let Ok((_, plaintext)) =
                kms_decrypt_bytes(&guard, &ct_env, Some(&secret.kms_key_id), aad.as_bytes())
            else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "DecryptionFailure",
                    "KMS failed to decrypt secret value",
                );
            };

            let mut resp = Map::new();
            resp.insert("ARN".to_string(), Value::String(secret.arn.clone()));
            resp.insert("Name".to_string(), Value::String(secret.name.clone()));
            resp.insert(
                "VersionId".to_string(),
                Value::String(ver.version_id.clone()),
            );
            resp.insert(
                "VersionStages".to_string(),
                json!(ver.version_stages.clone()),
            );
            resp.insert("CreatedDate".to_string(), json!(ver.created_epoch_secs));
            if ver.is_binary {
                resp.insert(
                    "SecretBinary".to_string(),
                    Value::String(BASE64_STD.encode(plaintext)),
                );
            } else {
                resp.insert(
                    "SecretString".to_string(),
                    Value::String(String::from_utf8_lossy(&plaintext).into_owned()),
                );
            }
            amz_json_response_v1_1(StatusCode::OK, &Value::Object(resp))
        }
        "ListSecrets" => {
            let max_results = obj
                .get("MaxResults")
                .and_then(Value::as_u64)
                .and_then(|u| usize::try_from(u).ok())
                .unwrap_or(100);
            let list: Vec<Value> = guard
                .secrets
                .values()
                .take(max_results)
                .map(|s| {
                    let mut m = Map::new();
                    m.insert("ARN".to_string(), Value::String(s.arn.clone()));
                    m.insert("Name".to_string(), Value::String(s.name.clone()));
                    if let Some(ref desc) = s.description {
                        m.insert("Description".to_string(), Value::String(desc.clone()));
                    }
                    m.insert("CreatedDate".to_string(), json!(s.created_epoch_secs));
                    m.insert(
                        "LastChangedDate".to_string(),
                        json!(s.last_changed_epoch_secs),
                    );
                    Value::Object(m)
                })
                .collect();
            amz_json_response_v1_1(StatusCode::OK, &json!({ "SecretList": list }))
        }
        _ => amz_error_json_v1_1(
            StatusCode::BAD_REQUEST,
            "InvalidAction",
            &format!("unsupported Secrets Manager operation `{op}`"),
        ),
    }
}

// ---------------------------------------------------------------------------
// SSM Parameter Store Handler (`X-Amz-Target: AmazonSSM.*`)
// ---------------------------------------------------------------------------

fn ssm_parameter_arn(name: &str) -> String {
    let clean = name.trim_start_matches('/');
    format!("arn:aws:ssm:{AWS_LOCAL_REGION}:{AWS_LOCAL_ACCOUNT_ID}:parameter/{clean}")
}

fn decrypt_ssm_parameter_value(
    state: &EmulatorState,
    param: &SsmParameterRecord,
    with_decryption: bool,
) -> Result<String, String> {
    if param.param_type != "SecureString" || !with_decryption {
        return Ok(param.stored_value.clone());
    }
    let env = BASE64_STD
        .decode(param.stored_value.trim())
        .map_err(|_| "corrupt SecureString KMS ciphertext".to_string())?;
    let arn = ssm_parameter_arn(&param.name);
    let aad = format!("PARAMETER_ARN:{arn}");
    let (_, pt) = kms_decrypt_bytes(state, &env, param.kms_key_id.as_deref(), aad.as_bytes())?;
    String::from_utf8(pt).map_err(|_| "SecureString decrypted bytes are not UTF-8".to_string())
}

fn handle_ssm_json(server: &AwsEmulatorServer, op: &str, body: &[u8]) -> Response<Full<Bytes>> {
    let payload: Value = if body.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(body) {
            Ok(v) => v,
            Err(e) => {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "SerializationException",
                    &format!("invalid JSON: {e}"),
                )
            }
        }
    };
    let Some(obj) = payload.as_object() else {
        return amz_error_json_v1_1(
            StatusCode::BAD_REQUEST,
            "ValidationException",
            "expected JSON object",
        );
    };

    let Ok(mut guard) = server.lock_state() else {
        return amz_error_json_v1_1(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalServerError",
            "lock poisoned",
        );
    };

    match op {
        "PutParameter" => {
            let Some(name) = obj
                .get("Name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    "missing Name",
                );
            };
            let Some(value) = obj.get("Value").and_then(Value::as_str) else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    "missing Value",
                );
            };
            let overwrite = obj
                .get("Overwrite")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let prev_version = if let Some(existing) = guard.ssm_parameters.get(name) {
                if !overwrite {
                    return amz_error_json_v1_1(
                        StatusCode::BAD_REQUEST,
                        "ParameterAlreadyExists",
                        &format!("Parameter `{name}` already exists"),
                    );
                }
                existing.version
            } else {
                0
            };

            let param_type = obj
                .get("Type")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("String");

            if !matches!(param_type, "String" | "StringList" | "SecureString") {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    &format!("unsupported SSM parameter Type `{param_type}`"),
                );
            }

            let (stored_value, kms_key_id) = if param_type == "SecureString" {
                let key_id = if let Some(kref) = obj
                    .get("KeyId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let Some(rec) = resolve_kms_key_record(&guard, kref) else {
                        return amz_error_json_v1_1(
                            StatusCode::BAD_REQUEST,
                            "InvalidKeyId",
                            &format!("KMS key `{kref}` not found"),
                        );
                    };
                    rec.key_id.clone()
                } else {
                    ensure_default_ssm_kms_key(&mut guard)
                };

                let arn = ssm_parameter_arn(name);
                let aad = format!("PARAMETER_ARN:{arn}");
                let Some(kms_rec) = guard.kms_keys.get(&key_id) else {
                    return amz_error_json_v1_1(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "InternalServerError",
                        "missing SSM KMS key",
                    );
                };
                let Ok(ct_env) = kms_encrypt_bytes(kms_rec, value.as_bytes(), aad.as_bytes())
                else {
                    return amz_error_json_v1_1(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "InternalServerError",
                        "failed to KMS-encrypt SecureString parameter",
                    );
                };
                (BASE64_STD.encode(ct_env), Some(key_id))
            } else {
                (value.to_string(), None)
            };

            let next_ver = prev_version + 1;
            let description = obj
                .get("Description")
                .and_then(Value::as_str)
                .map(str::to_string);

            guard.ssm_parameters.insert(
                name.to_string(),
                SsmParameterRecord {
                    name: name.to_string(),
                    param_type: param_type.to_string(),
                    stored_value,
                    kms_key_id,
                    version: next_ver,
                    last_modified_epoch_secs: Utc::now().timestamp(),
                    description,
                },
            );

            amz_json_response_v1_1(
                StatusCode::OK,
                &json!({
                    "Version": next_ver,
                    "Tier": "Standard",
                }),
            )
        }
        "GetParameter" => {
            let Some(name) = obj
                .get("Name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    "missing Name",
                );
            };
            let with_decryption = obj
                .get("WithDecryption")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let Some(param) = guard.ssm_parameters.get(name) else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "ParameterNotFound",
                    &format!("Parameter `{name}` not found"),
                );
            };

            let resolved_val = match decrypt_ssm_parameter_value(&guard, param, with_decryption) {
                Ok(v) => v,
                Err(msg) => {
                    return amz_error_json_v1_1(StatusCode::BAD_REQUEST, "InvalidKeyId", &msg)
                }
            };

            amz_json_response_v1_1(
                StatusCode::OK,
                &json!({
                    "Parameter": {
                        "Name": param.name,
                        "Type": param.param_type,
                        "Value": resolved_val,
                        "Version": param.version,
                        "LastModifiedDate": param.last_modified_epoch_secs,
                        "ARN": ssm_parameter_arn(&param.name),
                        "DataType": "text",
                    }
                }),
            )
        }
        "GetParametersByPath" => {
            let Some(raw_path) = obj
                .get("Path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    "missing Path",
                );
            };
            let recursive = obj
                .get("Recursive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let with_decryption = obj
                .get("WithDecryption")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let max_results = obj
                .get("MaxResults")
                .and_then(Value::as_u64)
                .and_then(|u| usize::try_from(u).ok())
                .unwrap_or(100);

            let prefix = if raw_path == "/" {
                "/".to_string()
            } else {
                format!("{}/", raw_path.trim_end_matches('/'))
            };

            let mut params_out = Vec::new();
            for param in guard.ssm_parameters.values() {
                if !param.name.starts_with(&prefix) || param.name == raw_path {
                    continue;
                }
                let remainder = &param.name[prefix.len()..];
                if !recursive && remainder.contains('/') {
                    continue;
                }
                let resolved_val = match decrypt_ssm_parameter_value(&guard, param, with_decryption)
                {
                    Ok(v) => v,
                    Err(msg) => {
                        return amz_error_json_v1_1(StatusCode::BAD_REQUEST, "InvalidKeyId", &msg)
                    }
                };
                params_out.push(json!({
                    "Name": param.name,
                    "Type": param.param_type,
                    "Value": resolved_val,
                    "Version": param.version,
                    "LastModifiedDate": param.last_modified_epoch_secs,
                    "ARN": ssm_parameter_arn(&param.name),
                    "DataType": "text",
                }));
                if params_out.len() >= max_results {
                    break;
                }
            }

            amz_json_response_v1_1(StatusCode::OK, &json!({ "Parameters": params_out }))
        }
        _ => amz_error_json_v1_1(
            StatusCode::BAD_REQUEST,
            "InvalidAction",
            &format!("unsupported SSM operation `{op}`"),
        ),
    }
}

// ---------------------------------------------------------------------------
// IAM Handler (`Action=CreateRole` / `GetRole` / `ListRoles` Query XML)
// ---------------------------------------------------------------------------

fn render_iam_role_xml(role: &IamRoleRecord) -> String {
    let desc_xml = role
        .description
        .as_deref()
        .map(|d| format!("<Description>{}</Description>", xml_escape(d)))
        .unwrap_or_default();
    format!(
        "<Path>{}</Path><RoleName>{}</RoleName><RoleId>{}</RoleId><Arn>{}</Arn><CreateDate>{}</CreateDate><AssumeRolePolicyDocument>{}</AssumeRolePolicyDocument>{}",
        xml_escape(&role.path),
        xml_escape(&role.role_name),
        xml_escape(&role.role_id),
        xml_escape(&role.arn),
        xml_escape(&role.created_at_utc),
        xml_escape(&role.assume_role_policy_document),
        desc_xml,
    )
}

fn iam_error_xml(status: StatusCode, code: &str, message: &str) -> Response<Full<Bytes>> {
    let req_id = next_request_id();
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><ErrorResponse xmlns="https://iam.amazonaws.com/doc/2010-05-08/"><Error><Type>Sender</Type><Code>{}</Code><Message>{}</Message></Error><RequestId>{req_id}</RequestId></ErrorResponse>"#,
        xml_escape(code),
        xml_escape(message),
    );
    xml_response(status, xml)
}

fn handle_iam_action(
    server: &AwsEmulatorServer,
    action: &str,
    params: &BTreeMap<String, String>,
) -> Response<Full<Bytes>> {
    let Ok(mut guard) = server.lock_state() else {
        return iam_error_xml(
            StatusCode::INTERNAL_SERVER_ERROR,
            "ServiceFailure",
            "lock poisoned",
        );
    };
    let req_id = next_request_id();

    match action {
        "CreateRole" => {
            let Some(role_name) = params
                .get("RoleName")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            else {
                return iam_error_xml(
                    StatusCode::BAD_REQUEST,
                    "ValidationError",
                    "RoleName is required",
                );
            };
            if guard.iam_roles.contains_key(role_name) {
                return iam_error_xml(
                    StatusCode::CONFLICT,
                    "EntityAlreadyExists",
                    &format!("Role with name {role_name} already exists."),
                );
            }
            let mut path = params
                .get("Path")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "/".to_string());
            if !path.starts_with('/') {
                path.insert(0, '/');
            }
            if !path.ends_with('/') {
                path.push('/');
            }
            let assume_doc = params
                .get("AssumeRolePolicyDocument")
                .cloned()
                .unwrap_or_else(|| "{}".to_string());
            let description = params
                .get("Description")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());

            let role_digest = sha256_hex(format!("{role_name}:{req_id}").as_bytes());
            let role_id = format!("AROA{}", role_digest[..17].to_ascii_uppercase());
            let arn = format!("arn:aws:iam::{AWS_LOCAL_ACCOUNT_ID}:role{path}{role_name}");
            let role = IamRoleRecord {
                role_name: role_name.to_string(),
                role_id,
                arn,
                path,
                assume_role_policy_document: assume_doc,
                description,
                created_at_utc: now_utc_rfc3339(),
            };
            let role_xml = render_iam_role_xml(&role);
            guard.iam_roles.insert(role_name.to_string(), role);

            let xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><CreateRoleResponse xmlns="https://iam.amazonaws.com/doc/2010-05-08/"><CreateRoleResult><Role>{role_xml}</Role></CreateRoleResult><ResponseMetadata><RequestId>{req_id}</RequestId></ResponseMetadata></CreateRoleResponse>"#
            );
            xml_response(StatusCode::OK, xml)
        }
        "GetRole" => {
            let Some(role_name) = params
                .get("RoleName")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            else {
                return iam_error_xml(
                    StatusCode::BAD_REQUEST,
                    "ValidationError",
                    "RoleName is required",
                );
            };
            let Some(role) = guard.iam_roles.get(role_name) else {
                return iam_error_xml(
                    StatusCode::NOT_FOUND,
                    "NoSuchEntity",
                    &format!("The role with name {role_name} cannot be found."),
                );
            };
            let role_xml = render_iam_role_xml(role);
            let xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><GetRoleResponse xmlns="https://iam.amazonaws.com/doc/2010-05-08/"><GetRoleResult><Role>{role_xml}</Role></GetRoleResult><ResponseMetadata><RequestId>{req_id}</RequestId></ResponseMetadata></GetRoleResponse>"#
            );
            xml_response(StatusCode::OK, xml)
        }
        "ListRoles" => {
            let path_prefix = params
                .get("PathPrefix")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or("/");
            let mut members_xml = String::new();
            for role in guard.iam_roles.values() {
                if role.path.starts_with(path_prefix) {
                    members_xml
                        .push_str(&format!("<member>{}</member>", render_iam_role_xml(role)));
                }
            }
            let xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><ListRolesResponse xmlns="https://iam.amazonaws.com/doc/2010-05-08/"><ListRolesResult><Roles>{members_xml}</Roles><IsTruncated>false</IsTruncated></ListRolesResult><ResponseMetadata><RequestId>{req_id}</RequestId></ResponseMetadata></ListRolesResponse>"#
            );
            xml_response(StatusCode::OK, xml)
        }
        _ => iam_error_xml(StatusCode::BAD_REQUEST, "InvalidAction", action),
    }
}

// ---------------------------------------------------------------------------
// EventBridge Handler (`X-Amz-Target: AWSEvents.*`)
// ---------------------------------------------------------------------------

fn handle_eventbridge_json(
    server: &AwsEmulatorServer,
    op: &str,
    body: &[u8],
) -> Response<Full<Bytes>> {
    let payload: Value = if body.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(body) {
            Ok(v) => v,
            Err(e) => {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "SerializationException",
                    &format!("invalid JSON: {e}"),
                )
            }
        }
    };
    let Some(obj) = payload.as_object() else {
        return amz_error_json_v1_1(
            StatusCode::BAD_REQUEST,
            "ValidationException",
            "expected JSON object",
        );
    };

    let Ok(mut guard) = server.lock_state() else {
        return amz_error_json_v1_1(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalException",
            "lock poisoned",
        );
    };

    match op {
        "PutEvents" => {
            let Some(entries) = obj.get("Entries").and_then(Value::as_array) else {
                return amz_error_json_v1_1(
                    StatusCode::BAD_REQUEST,
                    "ValidationException",
                    "missing Entries array",
                );
            };

            let mut failed_count = 0usize;
            let mut result_entries = Vec::with_capacity(entries.len());

            for entry in entries {
                let Some(e_obj) = entry.as_object() else {
                    failed_count += 1;
                    result_entries.push(json!({
                        "ErrorCode": "MalformedDetail",
                        "ErrorMessage": "Entry must be a JSON object",
                    }));
                    continue;
                };

                let source = e_obj
                    .get("Source")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let detail_type = e_obj
                    .get("DetailType")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let detail = e_obj.get("Detail").and_then(Value::as_str);

                let (Some(src), Some(dt), Some(det)) = (source, detail_type, detail) else {
                    failed_count += 1;
                    result_entries.push(json!({
                        "ErrorCode": "InvalidArgument",
                        "ErrorMessage": "Source, DetailType, and Detail are required",
                    }));
                    continue;
                };

                let bus_name = e_obj
                    .get("EventBusName")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("default")
                    .to_string();
                let resources: Vec<String> = e_obj
                    .get("Resources")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let time_utc = e_obj
                    .get("Time")
                    .and_then(|v| {
                        v.as_str().map(str::to_string).or_else(|| {
                            v.as_f64().and_then(|secs| {
                                chrono::DateTime::<Utc>::from_timestamp_millis(
                                    (secs * 1_000.0).round() as i64,
                                )
                                .map(|d| d.to_rfc3339_opts(SecondsFormat::Millis, true))
                            })
                        })
                    })
                    .unwrap_or_else(now_utc_rfc3339);

                let req_id = next_request_id();
                let digest = sha256_hex(format!("{src}:{dt}:{req_id}").as_bytes());
                let event_id = format!(
                    "{}-{}-{}-{}-{}",
                    &digest[0..8],
                    &digest[8..12],
                    &digest[12..16],
                    &digest[16..20],
                    &digest[20..32]
                );

                guard.eventbridge_events.push(EventBridgeRecord {
                    event_id: event_id.clone(),
                    source: src.to_string(),
                    detail_type: dt.to_string(),
                    detail: det.to_string(),
                    event_bus_name: bus_name,
                    resources,
                    time_utc,
                });
                result_entries.push(json!({ "EventId": event_id }));
            }

            amz_json_response_v1_1(
                StatusCode::OK,
                &json!({
                    "FailedEntryCount": failed_count,
                    "Entries": result_entries,
                }),
            )
        }
        "ListEvents" => {
            let bus_filter = obj
                .get("EventBusName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let source_filter = obj
                .get("Source")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let detail_type_filter = obj
                .get("DetailType")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let limit = obj
                .get("Limit")
                .and_then(Value::as_u64)
                .and_then(|u| usize::try_from(u).ok())
                .unwrap_or(1_000);

            let events: Vec<Value> = guard
                .eventbridge_events
                .iter()
                .filter(|ev| {
                    bus_filter.is_none_or(|b| ev.event_bus_name == b)
                        && source_filter.is_none_or(|s| ev.source == s)
                        && detail_type_filter.is_none_or(|dt| ev.detail_type == dt)
                })
                .take(limit)
                .map(|ev| {
                    json!({
                        "EventId": ev.event_id,
                        "Source": ev.source,
                        "DetailType": ev.detail_type,
                        "Detail": ev.detail,
                        "EventBusName": ev.event_bus_name,
                        "Resources": ev.resources,
                        "Time": ev.time_utc,
                    })
                })
                .collect();

            amz_json_response_v1_1(
                StatusCode::OK,
                &json!({
                    "Events": events,
                    "Count": events.len(),
                }),
            )
        }
        _ => amz_error_json_v1_1(
            StatusCode::BAD_REQUEST,
            "InvalidAction",
            &format!("unsupported EventBridge operation `{op}`"),
        ),
    }
}

fn amz_json_response_v1_1<T: Serialize>(status: StatusCode, payload: &T) -> Response<Full<Bytes>> {
    let bytes = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/x-amz-json-1.1")
        .header(header::CONTENT_LENGTH, bytes.len())
        .body(Full::new(Bytes::from(bytes)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::from_static(b"{}"))))
}

fn amz_error_json_v1_1(status: StatusCode, code: &str, message: &str) -> Response<Full<Bytes>> {
    amz_json_response_v1_1(
        status,
        &json!({
            "__type": code,
            "message": message,
        }),
    )
}

// ---------------------------------------------------------------------------
// Wire & Crypto Utilities (Form decoding, XML escaping, RFC 1321 MD5)
// ---------------------------------------------------------------------------

fn extract_action_params(
    query: Option<&str>,
    headers: &HeaderMap,
    body: &[u8],
) -> BTreeMap<String, String> {
    let mut params = BTreeMap::new();
    if let Some(q) = query {
        parse_urlencoded_into(q, &mut params);
    }

    let is_form = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| {
            ct.to_ascii_lowercase()
                .starts_with("application/x-www-form-urlencoded")
        });

    if is_form || (!params.contains_key("Action") && body.starts_with(b"Action=")) {
        if let Ok(body_str) = std::str::from_utf8(body) {
            parse_urlencoded_into(body_str, &mut params);
        }
    }

    params
}

fn parse_urlencoded_into(raw: &str, out: &mut BTreeMap<String, String>) {
    for pair in raw.split('&') {
        let trimmed = pair.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (k, v) = trimmed.split_once('=').unwrap_or((trimmed, ""));
        out.insert(percent_decode(k), percent_decode(v));
    }
}

fn next_request_id() -> String {
    let seq = AWS_REQ_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("mf-aws-req-{seq:08x}")
}

async fn read_limited_aws_body(body: Incoming) -> Result<Bytes, Box<Response<Full<Bytes>>>> {
    match Limited::new(body, MAX_AWS_BODY_BYTES).collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(err) => {
            if err.downcast_ref::<LengthLimitError>().is_some() {
                Err(Box::new(amz_error_json(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "EntityTooLarge",
                    &format!("request body exceeds {MAX_AWS_BODY_BYTES} byte limit"),
                )))
            } else {
                Err(Box::new(amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "IncompleteBody",
                    &err.to_string(),
                )))
            }
        }
    }
}

fn amz_json_response<T: Serialize>(status: StatusCode, payload: &T) -> Response<Full<Bytes>> {
    let bytes = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/x-amz-json-1.0")
        .header(header::CONTENT_LENGTH, bytes.len())
        .body(Full::new(Bytes::from(bytes)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::from_static(b"{}"))))
}

fn amz_error_json(status: StatusCode, code: &str, message: &str) -> Response<Full<Bytes>> {
    amz_json_response(
        status,
        &json!({
            "__type": code,
            "message": message,
        }),
    )
}

fn xml_response(status: StatusCode, xml: String) -> Response<Full<Bytes>> {
    let bytes = Bytes::from(xml.into_bytes());
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/xml; charset=utf-8")
        .header(header::CONTENT_LENGTH, bytes.len())
        .body(Full::new(bytes.clone()))
        .unwrap_or_else(|_| Response::new(Full::new(bytes)))
}

fn s3_error_xml(status: StatusCode, code: &str, resource: &str) -> Response<Full<Bytes>> {
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><Error><Code>{}</Code><Message>{}</Message><Resource>{}</Resource></Error>"#,
        xml_escape(code),
        xml_escape(code),
        xml_escape(resource)
    );
    xml_response(status, xml)
}

fn sqs_error_xml(status: StatusCode, code: &str, detail: &str) -> Response<Full<Bytes>> {
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><ErrorResponse xmlns="http://queue.amazonaws.com/doc/2012-11-05/"><Error><Type>Sender</Type><Code>{}</Code><Message>{}</Message></Error></ErrorResponse>"#,
        xml_escape(code),
        xml_escape(detail)
    );
    xml_response(status, xml)
}

fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

fn is_macos_system_root_symlink(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        matches!(path.to_str(), Some("/var" | "/tmp" | "/etc"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        false
    }
}

fn reject_symlink_path(path: &Path) -> Result<(), TelemetryError> {
    let mut cur = PathBuf::new();
    for comp in path.components() {
        cur.push(comp);
        if is_macos_system_root_symlink(&cur) {
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                return Err(TelemetryError::UnsafePath {
                    path: cur.display().to_string(),
                    reason: "refusing to read or write through symlink".to_string(),
                });
            }
        }
    }
    Ok(())
}

fn write_atomic_private_file(dst: &Path, data: &[u8]) -> Result<(), TelemetryError> {
    reject_symlink_path(dst)?;
    let parent = dst.parent().ok_or_else(|| TelemetryError::UnsafePath {
        path: dst.display().to_string(),
        reason: "destination path has no parent directory".to_string(),
    })?;
    let file_name = dst
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("snapshot");
    let mut rnd = [0u8; 8];
    OsRng.fill_bytes(&mut rnd);
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}", hex::encode(rnd)));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp_path)?;
    file.write_all(data)?;
    file.flush()?;
    drop(file);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
    }

    if let Err(err) = reject_symlink_path(dst) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp_path, dst) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    Ok(())
}

fn read_bounded_regular_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>, TelemetryError> {
    reject_symlink_path(path)?;
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(TelemetryError::UnsafePath {
            path: path.display().to_string(),
            reason: "refusing to read non-regular file or symlink".to_string(),
        });
    }
    if meta.len() > max_bytes {
        return Err(TelemetryError::PayloadTooLarge(format!(
            "persisted file `{}` size {} exceeds {} byte limit",
            path.display(),
            meta.len(),
            max_bytes
        )));
    }
    let file = File::open(path)?;
    let mut out = Vec::with_capacity((meta.len() as usize).min(64 * 1024));
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut out)?;
    if (out.len() as u64) > max_bytes {
        return Err(TelemetryError::PayloadTooLarge(format!(
            "persisted file `{}` exceeded {} byte limit while reading",
            path.display(),
            max_bytes
        )));
    }
    Ok(out)
}

fn is_hex_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Pure safe-Rust RFC 1321 MD5 digest used solely for AWS S3 `ETag` and SQS `MD5OfMessageBody`
/// wire-compatibility (no external crate required).
pub(crate) fn md5_hex_digest(data: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0x00);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    for chunk in msg.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for (i, word) in m.iter_mut().enumerate() {
            let off = i * 4;
            *word =
                u32::from_le_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        }

        let mut a = a0;
        let mut b = b0;
        let mut c = c0;
        let mut d = d0;

        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = temp;
        }

        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut digest = [0u8; 16];
    digest[0..4].copy_from_slice(&a0.to_le_bytes());
    digest[4..8].copy_from_slice(&b0.to_le_bytes());
    digest[8..12].copy_from_slice(&c0.to_le_bytes());
    digest[12..16].copy_from_slice(&d0.to_le_bytes());
    hex::encode(digest)
}

#[cfg(test)]
mod tests {
    use super::{md5_hex_digest, KmsKeyRecord};

    #[test]
    fn rfc1321_md5_test_vectors_match() {
        assert_eq!(md5_hex_digest(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex_digest(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex_digest(b"The quick brown fox jumps over the lazy dog"),
            "9e107d9d372bb6826bd81d3542a419d6"
        );
    }

    #[test]
    fn kms_key_record_debug_redacts_raw_key_hex() {
        let secret_hex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let rec = KmsKeyRecord {
            key_id: "key-123".to_string(),
            arn: "arn:aws:kms:us-east-1:000000000000:key/key-123".to_string(),
            description: "test".to_string(),
            created_epoch_secs: 1_700_000_000,
            enabled: true,
            raw_key_hex: secret_hex.to_string(),
        };
        let debug_str = format!("{rec:?}");
        assert!(!debug_str.contains(secret_hex));
        assert!(debug_str.contains("[REDACTED]"));
    }
}
