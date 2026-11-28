//! Local in-memory and directory-persisted AWS Emulator (`AwsEmulatorServer`) standing in for
//! S3, SQS, DynamoDB, and STS over HTTP/1.1 with zero cloud account required
//! (`product-plan.md §3.8 & §7 Slice 9`).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::convert::Infallible;
use std::fs;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use bytes::Bytes;
use chrono::{Duration as ChronoDuration, SecondsFormat, Utc};
use http::{header, HeaderMap, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_protocol::{now_utc_rfc3339, sha256_hex};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};

use crate::gateway::{parse_query_param, percent_decode};
use crate::TelemetryError;

/// Maximum permitted HTTP request body size on [`AwsEmulatorServer`] (16 MiB).
pub const MAX_AWS_BODY_BYTES: usize = 16 * 1024 * 1024;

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
}

#[derive(Debug, Clone)]
struct SqsMessageEntry {
    message_id: String,
    body: String,
    md5_of_body: String,
    message_group_id: Option<String>,
    receipt_handle: Option<String>,
    invisible_until_ms: i64,
}

#[derive(Debug, Clone)]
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

#[derive(Default)]
struct EmulatorState {
    s3_buckets: BTreeMap<String, S3BucketState>,
    sqs_queues: BTreeMap<String, SqsQueueState>,
    dynamo_tables: BTreeMap<String, DynamoTableState>,
}

/// Local AWS HTTP/1.1 emulator supporting S3 (with CoW-friendly directory snapshots),
/// SQS (JSON `AmazonSQS.*` and Query/Form `Action=*`), DynamoDB (`DynamoDB_20120810.*`),
/// and STS (`GetCallerIdentity` & `AssumeRoleWithWebIdentity`).
pub struct AwsEmulatorServer {
    state: Mutex<EmulatorState>,
}

impl Default for AwsEmulatorServer {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for AwsEmulatorServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsEmulatorServer").finish_non_exhaustive()
    }
}

impl AwsEmulatorServer {
    /// Creates an empty in-memory [`AwsEmulatorServer`].
    pub fn new() -> Self {
        Self {
            state: Mutex::new(EmulatorState::default()),
        }
    }

    /// Creates an [`AwsEmulatorServer`] initialized from a directory snapshot written by
    /// [`Self::snapshot_to_dir`].
    pub fn open_from_dir<P: AsRef<Path>>(dir: P) -> Result<Self, TelemetryError> {
        let server = Self::new();
        server.load_from_dir(dir)?;
        Ok(server)
    }

    fn lock_state(&self) -> Result<MutexGuard<'_, EmulatorState>, TelemetryError> {
        self.state
            .lock()
            .map_err(|e| TelemetryError::LockPoisoned(e.to_string()))
    }

    /// Snapshots all S3 buckets and objects into `dir` (`s3_manifest.json` + content-addressed
    /// `blobs/<sha256>.bin`) so object storage state can be CoW-forked alongside databases.
    pub fn snapshot_to_dir<P: AsRef<Path>>(&self, dir: P) -> Result<(), TelemetryError> {
        let root = dir.as_ref();
        reject_symlink_path(root)?;

        let blobs_dir = root.join("blobs");
        fs::create_dir_all(&blobs_dir)?;
        reject_symlink_path(&blobs_dir)?;

        let snapshot_buckets: Vec<(String, S3BucketState)> = {
            let guard = self.lock_state()?;
            guard
                .s3_buckets
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        };

        let mut written_blobs = BTreeSet::new();
        let mut manifest_buckets = Vec::with_capacity(snapshot_buckets.len());

        for (bucket_name, bucket_state) in snapshot_buckets {
            let mut obj_metas = Vec::with_capacity(bucket_state.objects.len());
            for (key, obj) in bucket_state.objects {
                if written_blobs.insert(obj.sha256.clone()) {
                    let blob_path = blobs_dir.join(format!("{}.bin", obj.sha256));
                    if !blob_path.exists() {
                        fs::write(&blob_path, &obj.body)?;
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
            version: 1,
            buckets: manifest_buckets,
        };
        let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
        let tmp_manifest = root.join(".s3_manifest.json.tmp");
        let dst_manifest = root.join("s3_manifest.json");
        fs::write(&tmp_manifest, manifest_bytes)?;
        fs::rename(&tmp_manifest, &dst_manifest)?;
        Ok(())
    }

    /// Loads S3 buckets and objects from a snapshot directory written by [`Self::snapshot_to_dir`],
    /// replacing the emulator's in-memory S3 bucket state.
    pub fn load_from_dir<P: AsRef<Path>>(&self, dir: P) -> Result<(), TelemetryError> {
        let root = dir.as_ref();
        reject_symlink_path(root)?;

        let manifest_path = root.join("s3_manifest.json");
        if !manifest_path.exists() {
            return Err(TelemetryError::NotFound(format!(
                "S3 snapshot manifest not found at `{}`",
                manifest_path.display()
            )));
        }
        reject_symlink_path(&manifest_path)?;

        let raw_manifest = fs::read(&manifest_path)?;
        let manifest: PersistedS3Manifest = serde_json::from_slice(&raw_manifest)?;
        let blobs_dir = root.join("blobs");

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
                reject_symlink_path(&blob_path)?;
                let data = fs::read(&blob_path)?;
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

        let mut guard = self.lock_state()?;
        guard.s3_buckets = loaded_buckets;
        Ok(())
    }

    /// Binds `bind_addr` and starts serving AWS S3, SQS, DynamoDB, and STS endpoints.
    pub async fn start_http_server(
        self: Arc<Self>,
        bind_addr: SocketAddr,
    ) -> Result<AwsEmulatorHandle, TelemetryError> {
        let listener = TcpListener::bind(bind_addr).await?;
        let local_addr = listener.local_addr()?;

        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let (conn_shutdown_tx, conn_shutdown_rx) = watch::channel(false);

        let join_handle = tokio::spawn(async move {
            let mut conn_tasks = JoinSet::new();

            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => {
                        let _ = conn_shutdown_tx.send(true);
                        break;
                    }
                    accept_res = listener.accept() => {
                        let Ok((stream, _peer)) = accept_res else {
                            continue;
                        };
                        let _ = stream.set_nodelay(true);
                        let io = TokioIo::new(stream);
                        let server = Arc::clone(&self);
                        let mut watch_rx = conn_shutdown_rx.clone();

                        conn_tasks.spawn(async move {
                            let svc = service_fn(move |req: Request<Incoming>| {
                                let server = Arc::clone(&server);
                                async move {
                                    Ok::<_, Infallible>(
                                        handle_aws_request(server, local_addr, req).await,
                                    )
                                }
                            });

                            let conn = http1::Builder::new().serve_connection(io, svc);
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
        });

        Ok(AwsEmulatorHandle {
            local_addr,
            shutdown_tx: Some(shutdown_tx),
            join_handle: Some(join_handle),
        })
    }
}

/// Handle to a running [`AwsEmulatorServer`].
pub struct AwsEmulatorHandle {
    pub local_addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for AwsEmulatorHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsEmulatorHandle")
            .field("local_addr", &self.local_addr)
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
        env.insert(
            "AWS_DEFAULT_REGION".to_string(),
            AWS_LOCAL_REGION.to_string(),
        );
        env.insert("AWS_REGION".to_string(), AWS_LOCAL_REGION.to_string());
        env.insert("AWS_EC2_METADATA_DISABLED".to_string(), "true".to_string());
        env
    }

    /// Gracefully stops the listener and awaits active connections.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.await;
        }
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

    let body = match read_limited_aws_body(req.into_body()).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };

    // 1. Dispatch AWS JSON RPC protocols (`X-Amz-Target`: DynamoDB & SQS JSON 1.0)
    if let Some(amz_target) = headers
        .get("x-amz-target")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
    {
        if let Some(op) = amz_target
            .strip_prefix("DynamoDB_20120810.")
            .or_else(|| amz_target.strip_prefix("DynamoDB."))
        {
            return handle_dynamodb_json(&server, op, &body);
        }
        if let Some(op) = amz_target.strip_prefix("AmazonSQS.") {
            return handle_sqs_json(&server, local_addr, op, &body);
        }
    }

    // 2. Dispatch AWS Query / Form-URL-Encoded `Action=` protocols (STS & SQS XML)
    let form_params = extract_action_params(query.as_deref(), &headers, &body);
    if let Some(action) = form_params.get("Action").map(String::as_str) {
        match action {
            "GetCallerIdentity" | "AssumeRoleWithWebIdentity" | "AssumeRole" => {
                return handle_sts_action(action, &form_params);
            }
            "CreateQueue" | "GetQueueUrl" | "ListQueues" | "SendMessage" | "ReceiveMessage"
            | "DeleteMessage" => {
                return handle_sqs_query(&server, local_addr, &path, action, &form_params);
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
    handle_s3_request(&server, method, &path, query.as_deref(), &headers, body)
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
    let bucket_name = percent_decode(raw_bucket);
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
            let prefix = parse_query_param(query, "prefix").unwrap_or_default();
            let max_keys = parse_query_param(query, "max-keys")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(1_000)
                .max(1);

            let matching: Vec<(&String, &S3ObjectEntry)> = bucket
                .objects
                .iter()
                .filter(|(k, _)| k.starts_with(&prefix))
                .collect();
            let is_truncated = matching.len() > max_keys;
            let page = &matching[..matching.len().min(max_keys)];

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

            let xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Name>{}</Name><Prefix>{}</Prefix><KeyCount>{}</KeyCount><MaxKeys>{}</MaxKeys><IsTruncated>{}</IsTruncated>{}</ListBucketResult>"#,
                xml_escape(&bucket_name),
                xml_escape(&prefix),
                page.len(),
                max_keys,
                is_truncated,
                contents_xml
            );
            xml_response(StatusCode::OK, xml)
        }

        // Object-level operations
        (Method::PUT, Some(raw_key)) => {
            let Some(bucket) = guard.s3_buckets.get_mut(&bucket_name) else {
                return s3_error_xml(StatusCode::NOT_FOUND, "NoSuchBucket", &bucket_name);
            };
            let key = percent_decode(raw_key);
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
            let key = percent_decode(raw_key);
            let Some(obj) = bucket.objects.get(&key) else {
                return s3_error_xml(StatusCode::NOT_FOUND, "NoSuchKey", &key);
            };
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, &obj.content_type)
                .header(header::CONTENT_LENGTH, obj.body.len())
                .header(header::ETAG, &obj.etag)
                .header(header::LAST_MODIFIED, &obj.last_modified)
                .body(Full::new(obj.body.clone()))
                .unwrap_or_else(|_| Response::new(Full::new(obj.body.clone())))
        }
        (Method::HEAD, Some(raw_key)) => {
            let Some(bucket) = guard.s3_buckets.get(&bucket_name) else {
                return s3_error_xml(StatusCode::NOT_FOUND, "NoSuchBucket", &bucket_name);
            };
            let key = percent_decode(raw_key);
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
                .header(header::ETAG, &obj.etag)
                .header(header::LAST_MODIFIED, &obj.last_modified)
                .body(Full::new(Bytes::new()))
                .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
        }
        (Method::DELETE, Some(raw_key)) => {
            let Some(bucket) = guard.s3_buckets.get_mut(&bucket_name) else {
                return s3_error_xml(StatusCode::NOT_FOUND, "NoSuchBucket", &bucket_name);
            };
            let key = percent_decode(raw_key);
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

            let old = table.items.insert(key_tuple, item_map.clone());
            if obj.get("ReturnValues").and_then(Value::as_str) == Some("ALL_OLD") {
                if let Some(prev) = old {
                    return amz_json_response(StatusCode::OK, &json!({ "Attributes": prev }));
                }
            }
            amz_json_response(StatusCode::OK, &json!({}))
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
            if action == "AssumeRoleWithWebIdentity" {
                let token = params
                    .get("WebIdentityToken")
                    .map(|s| s.trim())
                    .unwrap_or_default();
                if token.is_empty() {
                    return xml_response(
                        StatusCode::BAD_REQUEST,
                        r#"<?xml version="1.0" encoding="UTF-8"?><ErrorResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/"><Error><Type>Sender</Type><Code>InvalidIdentityToken</Code><Message>WebIdentityToken must not be empty</Message></Error></ErrorResponse>"#.to_string(),
                    );
                }
            }

            let role_arn = params
                .get("RoleArn")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or("arn:aws:iam::000000000000:role/makefast-local");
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
            let token_digest = sha256_hex(format!("{assumed_arn}:{req_id}").as_bytes());
            let access_key_id = format!("ASIA{}", &token_digest[..16].to_ascii_uppercase());
            let secret_access_key = format!("mf-local-secret-{}", &token_digest[16..48]);
            let session_token = format!("mf-local-sts-token-{token_digest}");

            let subject = params
                .get("WebIdentityToken")
                .and_then(|jwt| extract_jwt_sub(jwt))
                .unwrap_or_else(|| "repo:makefast/local:ref:refs/heads/main".to_string());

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

fn extract_jwt_sub(jwt: &str) -> Option<String> {
    let mut parts = jwt.trim().split('.');
    let _header = parts.next()?;
    let claims_b64 = parts.next()?;
    let claims_bytes = URL_SAFE_NO_PAD.decode(claims_b64).ok()?;
    let claims: Value = serde_json::from_slice(&claims_bytes).ok()?;
    claims
        .get("sub")
        .and_then(Value::as_str)
        .map(str::to_string)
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

async fn read_limited_aws_body(body: Incoming) -> Result<Bytes, Response<Full<Bytes>>> {
    match Limited::new(body, MAX_AWS_BODY_BYTES).collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(err) => {
            if err.downcast_ref::<LengthLimitError>().is_some() {
                Err(amz_error_json(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "EntityTooLarge",
                    &format!("request body exceeds {MAX_AWS_BODY_BYTES} byte limit"),
                ))
            } else {
                Err(amz_error_json(
                    StatusCode::BAD_REQUEST,
                    "IncompleteBody",
                    &err.to_string(),
                ))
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

fn reject_symlink_path(path: &Path) -> Result<(), TelemetryError> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(TelemetryError::UnsafePath {
                path: path.display().to_string(),
                reason: "refusing to read or write through symlink".to_string(),
            });
        }
    }
    Ok(())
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

    for chunk in msg.chunks_exact(64) {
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
    use super::md5_hex_digest;

    #[test]
    fn rfc1321_md5_test_vectors_match() {
        assert_eq!(md5_hex_digest(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex_digest(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex_digest(b"The quick brown fox jumps over the lazy dog"),
            "9e107d9d372bb6826bd81d3542a419d6"
        );
    }
}
