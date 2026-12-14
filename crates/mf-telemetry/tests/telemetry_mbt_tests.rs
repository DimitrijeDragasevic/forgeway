//! Comprehensive Model-Based Testing (MBT) suite for `mf-telemetry`:
//! 1. `AwsEmulatorServer` multi-service stateful MBT (S3 + SQS + DynamoDB + CoW Snapshot/Restore)
//!    over live HTTP/1.1 against an independent `AwsEmulatorOracle`.
//! 2. `AlarmEngine` + SQLite WAL `AlarmStore` arbitrary-transition state machine (`Firing`,
//!    `Acknowledged`, `Resolved`, re-firing after resolve, unacknowledged escalation, WAL reload)
//!    against an independent `AlarmStateOracle`.
//! 3. `TelemetryStore` SQLite WAL OTLP ingest & SLO/PromQL instant query state machine
//!    (spans, upsert conflicts, metrics, logs, SLO quantiles/error rates, synthesized RED &
//!    explicit PromQL aggregations, WAL reload) against an independent `TelemetryOracle`.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use chrono::{DateTime, Utc};
use http::{header, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use mf_protocol::RiskLevel;
use mf_telemetry::{
    evaluate_promql_instant, format_cli_alarm_banner, AlarmEngine, AlarmState, AlarmStore,
    AwsEmulatorServer, LogRecord, MetricPoint, OncallSchedule, PromEvalResult, SloAlertRule,
    SpanRecord, TelemetryError, TelemetryStore,
};
use proptest::prelude::*;
use serde_json::{json, Map, Value};
use tempfile::tempdir;
use tokio::net::TcpStream;

// ===========================================================================
// Shared HTTP/1.1 helper for live AwsEmulatorServer MBT
// ===========================================================================

async fn send_http1(
    addr: SocketAddr,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: impl Into<Bytes>,
) -> (StatusCode, Bytes) {
    let stream = TcpStream::connect(addr).await.expect("connect http1");
    let _ = stream.set_nodelay(true);
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("http1 handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, addr.to_string());
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let req = builder
        .body(Full::new(body.into()))
        .expect("build http1 request");
    let resp = sender.send_request(req).await.expect("send http1 request");
    let status = resp.status();
    let body = resp
        .into_body()
        .collect()
        .await
        .expect("read http1 body")
        .to_bytes();
    (status, body)
}

fn extract_xml_tag_values(xml: &str, tag: &str) -> Vec<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find(&open) {
        let after_open = &rest[start + open.len()..];
        let Some(end) = after_open.find(&close) else {
            break;
        };
        out.push(after_open[..end].to_string());
        rest = &after_open[end + close.len()..];
    }
    out
}

// ===========================================================================
// MBT Suite 1: AwsEmulator Multi-Service Stateful MBT (S3 + SQS + DynamoDB + Snapshot/Restore)
// ===========================================================================

const S3_BUCKETS: &[&str] = &["alpha-bucket", "beta-bucket", "gamma-bucket"];
const S3_KEYS: &[&str] = &[
    "logs/a.txt",
    "logs/b.bin",
    "data/item.json",
    "data/blob.bin",
    "root.txt",
];
const S3_PREFIXES: &[&str] = &["", "logs/", "data/", "missing/"];
const SQS_QUEUES: &[&str] = &["orders-q", "events-q"];
const DDB_TABLES: &[&str] = &["Users", "Orders"];
const DDB_PKS: &[&str] = &["pk-0", "pk-1", "pk-2", "pk-3"];

#[derive(Debug, Clone)]
enum AwsAction {
    S3CreateBucket {
        bucket_idx: usize,
    },
    S3PutObject {
        bucket_idx: usize,
        key_idx: usize,
        payload: Vec<u8>,
    },
    S3GetObject {
        bucket_idx: usize,
        key_idx: usize,
    },
    S3DeleteObject {
        bucket_idx: usize,
        key_idx: usize,
    },
    S3ListObjects {
        bucket_idx: usize,
        prefix_idx: usize,
    },
    SqsCreateQueue {
        queue_idx: usize,
    },
    SqsSendMessage {
        queue_idx: usize,
        body: String,
    },
    SqsReceiveMessage {
        queue_idx: usize,
        max_msgs: u64,
    },
    SqsDeleteMessage {
        queue_idx: usize,
        receipt_slot: usize,
        use_bogus: bool,
    },
    DdbCreateTable {
        table_idx: usize,
    },
    DdbPutItem {
        table_idx: usize,
        pk_idx: usize,
        val: i64,
        tag: String,
    },
    DdbGetItem {
        table_idx: usize,
        pk_idx: usize,
    },
    DdbDeleteItem {
        table_idx: usize,
        pk_idx: usize,
    },
    SnapshotAndRestore,
}

fn arb_aws_action() -> impl Strategy<Value = AwsAction> {
    prop_oneof![
        2 => (0..S3_BUCKETS.len()).prop_map(|bucket_idx| AwsAction::S3CreateBucket { bucket_idx }),
        3 => (
            0..S3_BUCKETS.len(),
            0..S3_KEYS.len(),
            prop::collection::vec(any::<u8>(), 0..=48),
        )
            .prop_map(|(bucket_idx, key_idx, payload)| AwsAction::S3PutObject {
                bucket_idx,
                key_idx,
                payload,
            }),
        3 => (0..S3_BUCKETS.len(), 0..S3_KEYS.len())
            .prop_map(|(bucket_idx, key_idx)| AwsAction::S3GetObject { bucket_idx, key_idx }),
        2 => (0..S3_BUCKETS.len(), 0..S3_KEYS.len())
            .prop_map(|(bucket_idx, key_idx)| AwsAction::S3DeleteObject { bucket_idx, key_idx }),
        2 => (0..S3_BUCKETS.len(), 0..S3_PREFIXES.len())
            .prop_map(|(bucket_idx, prefix_idx)| AwsAction::S3ListObjects {
                bucket_idx,
                prefix_idx,
            }),
        2 => (0..SQS_QUEUES.len()).prop_map(|queue_idx| AwsAction::SqsCreateQueue { queue_idx }),
        3 => (0..SQS_QUEUES.len(), "[a-z0-9_-]{1,24}")
            .prop_map(|(queue_idx, body)| AwsAction::SqsSendMessage { queue_idx, body }),
        3 => (0..SQS_QUEUES.len(), 1u64..=4u64)
            .prop_map(|(queue_idx, max_msgs)| AwsAction::SqsReceiveMessage {
                queue_idx,
                max_msgs,
            }),
        2 => (0..SQS_QUEUES.len(), 0usize..=4usize, any::<bool>()).prop_map(
            |(queue_idx, receipt_slot, use_bogus)| AwsAction::SqsDeleteMessage {
                queue_idx,
                receipt_slot,
                use_bogus,
            },
        ),
        2 => (0..DDB_TABLES.len()).prop_map(|table_idx| AwsAction::DdbCreateTable { table_idx }),
        3 => (
            0..DDB_TABLES.len(),
            0..DDB_PKS.len(),
            -500i64..=500i64,
            "[a-z]{1,8}",
        )
            .prop_map(|(table_idx, pk_idx, val, tag)| AwsAction::DdbPutItem {
                table_idx,
                pk_idx,
                val,
                tag,
            }),
        3 => (0..DDB_TABLES.len(), 0..DDB_PKS.len())
            .prop_map(|(table_idx, pk_idx)| AwsAction::DdbGetItem { table_idx, pk_idx }),
        2 => (0..DDB_TABLES.len(), 0..DDB_PKS.len())
            .prop_map(|(table_idx, pk_idx)| AwsAction::DdbDeleteItem { table_idx, pk_idx }),
        2 => Just(AwsAction::SnapshotAndRestore),
    ]
}

#[derive(Debug, Clone)]
struct OracleSqsMsg {
    body: String,
    receipt_handle: Option<String>,
    visible: bool,
}

#[derive(Debug, Default)]
struct AwsEmulatorOracle {
    s3_buckets: BTreeMap<String, BTreeMap<String, Vec<u8>>>,
    sqs_queues: BTreeMap<String, Vec<OracleSqsMsg>>,
    ddb_tables: BTreeMap<String, BTreeMap<String, Map<String, Value>>>,
}

impl AwsEmulatorOracle {
    fn total_s3_objects(&self) -> u64 {
        self.s3_buckets.values().map(|b| b.len() as u64).sum()
    }

    fn total_sqs_messages(&self) -> u64 {
        self.sqs_queues.values().map(|q| q.len() as u64).sum()
    }

    fn total_ddb_items(&self) -> u64 {
        self.ddb_tables.values().map(|t| t.len() as u64).sum()
    }
}

fn build_ddb_item(pk: &str, val: i64, tag: &str) -> Map<String, Value> {
    let mut item = Map::new();
    item.insert("pk".to_string(), json!({ "S": pk }));
    item.insert("val".to_string(), json!({ "N": val.to_string() }));
    item.insert("tag".to_string(), json!({ "S": tag }));
    item
}

async fn run_aws_mbt_sequence(actions: Vec<AwsAction>) {
    let snap_root = tempdir().expect("tempdir for AWS snapshots");
    let mut snap_seq = 0usize;

    let mut server = Arc::new(AwsEmulatorServer::new());
    let mut handle = Arc::clone(&server)
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start AwsEmulatorServer");
    let mut addr = handle.local_addr();
    let mut oracle = AwsEmulatorOracle::default();

    for (step, action) in actions.into_iter().enumerate() {
        match action {
            AwsAction::S3CreateBucket { bucket_idx } => {
                let bucket = S3_BUCKETS[bucket_idx];
                let (st, _) =
                    send_http1(addr, Method::PUT, &format!("/{bucket}"), &[], Bytes::new()).await;
                assert_eq!(st, StatusCode::OK, "step {step}: S3CreateBucket({bucket})");
                oracle.s3_buckets.entry(bucket.to_string()).or_default();
            }
            AwsAction::S3PutObject {
                bucket_idx,
                key_idx,
                payload,
            } => {
                let bucket = S3_BUCKETS[bucket_idx];
                let key = S3_KEYS[key_idx];
                let (st, body) = send_http1(
                    addr,
                    Method::PUT,
                    &format!("/{bucket}/{key}"),
                    &[("content-type", "application/octet-stream")],
                    Bytes::from(payload.clone()),
                )
                .await;
                if let Some(b) = oracle.s3_buckets.get_mut(bucket) {
                    assert_eq!(
                        st,
                        StatusCode::OK,
                        "step {step}: S3PutObject({bucket}/{key}) expected 200"
                    );
                    b.insert(key.to_string(), payload);
                } else {
                    assert_eq!(
                        st,
                        StatusCode::NOT_FOUND,
                        "step {step}: S3PutObject({bucket}/{key}) missing bucket expected 404"
                    );
                    let xml = String::from_utf8_lossy(&body);
                    assert!(xml.contains("NoSuchBucket"), "expected NoSuchBucket: {xml}");
                }
            }
            AwsAction::S3GetObject {
                bucket_idx,
                key_idx,
            } => {
                let bucket = S3_BUCKETS[bucket_idx];
                let key = S3_KEYS[key_idx];
                let (st, body) = send_http1(
                    addr,
                    Method::GET,
                    &format!("/{bucket}/{key}"),
                    &[],
                    Bytes::new(),
                )
                .await;
                match oracle.s3_buckets.get(bucket) {
                    None => {
                        assert_eq!(
                            st,
                            StatusCode::NOT_FOUND,
                            "step {step}: S3Get missing bucket"
                        );
                        assert!(String::from_utf8_lossy(&body).contains("NoSuchBucket"));
                    }
                    Some(b) => match b.get(key) {
                        None => {
                            assert_eq!(st, StatusCode::NOT_FOUND, "step {step}: S3Get missing key");
                            assert!(String::from_utf8_lossy(&body).contains("NoSuchKey"));
                        }
                        Some(expected) => {
                            assert_eq!(st, StatusCode::OK, "step {step}: S3Get existing key");
                            assert_eq!(
                                body.as_ref(),
                                expected.as_slice(),
                                "step {step}: S3Get body mismatch for {bucket}/{key}"
                            );
                        }
                    },
                }
            }
            AwsAction::S3DeleteObject {
                bucket_idx,
                key_idx,
            } => {
                let bucket = S3_BUCKETS[bucket_idx];
                let key = S3_KEYS[key_idx];
                let (st, body) = send_http1(
                    addr,
                    Method::DELETE,
                    &format!("/{bucket}/{key}"),
                    &[],
                    Bytes::new(),
                )
                .await;
                if let Some(b) = oracle.s3_buckets.get_mut(bucket) {
                    assert_eq!(
                        st,
                        StatusCode::NO_CONTENT,
                        "step {step}: S3DeleteObject({bucket}/{key}) expected 204"
                    );
                    b.remove(key);
                } else {
                    assert_eq!(
                        st,
                        StatusCode::NOT_FOUND,
                        "step {step}: S3DeleteObject missing bucket expected 404"
                    );
                    assert!(String::from_utf8_lossy(&body).contains("NoSuchBucket"));
                }
            }
            AwsAction::S3ListObjects {
                bucket_idx,
                prefix_idx,
            } => {
                let bucket = S3_BUCKETS[bucket_idx];
                let prefix = S3_PREFIXES[prefix_idx];
                let path = if prefix.is_empty() {
                    format!("/{bucket}?list-type=2")
                } else {
                    format!("/{bucket}?list-type=2&prefix={prefix}")
                };
                let (st, body) = send_http1(addr, Method::GET, &path, &[], Bytes::new()).await;
                let xml = String::from_utf8_lossy(&body);
                match oracle.s3_buckets.get(bucket) {
                    None => {
                        assert_eq!(
                            st,
                            StatusCode::NOT_FOUND,
                            "step {step}: S3List missing bucket"
                        );
                        assert!(xml.contains("NoSuchBucket"));
                    }
                    Some(b) => {
                        assert_eq!(st, StatusCode::OK, "step {step}: S3List existing bucket");
                        let expected_keys: Vec<String> = b
                            .keys()
                            .filter(|k| k.starts_with(prefix))
                            .cloned()
                            .collect();
                        let actual_keys = extract_xml_tag_values(&xml, "Key");
                        assert_eq!(
                            actual_keys, expected_keys,
                            "step {step}: S3List keys mismatch for {bucket} prefix={prefix:?}"
                        );
                        let key_counts = extract_xml_tag_values(&xml, "KeyCount");
                        assert_eq!(
                            key_counts,
                            vec![expected_keys.len().to_string()],
                            "step {step}: S3List KeyCount mismatch"
                        );
                    }
                }
            }
            AwsAction::SqsCreateQueue { queue_idx } => {
                let queue = SQS_QUEUES[queue_idx];
                let (st, body) = send_http1(
                    addr,
                    Method::POST,
                    "/",
                    &[
                        ("content-type", "application/x-amz-json-1.0"),
                        ("x-amz-target", "AmazonSQS.CreateQueue"),
                    ],
                    serde_json::to_vec(&json!({ "QueueName": queue })).unwrap(),
                )
                .await;
                assert_eq!(st, StatusCode::OK, "step {step}: SqsCreateQueue({queue})");
                let v: Value = serde_json::from_slice(&body).expect("parse CreateQueue JSON");
                let url = v["QueueUrl"].as_str().expect("QueueUrl string");
                assert!(
                    url.ends_with(&format!("/{queue}")),
                    "step {step}: unexpected QueueUrl {url}"
                );
                oracle.sqs_queues.entry(queue.to_string()).or_default();
            }
            AwsAction::SqsSendMessage { queue_idx, body } => {
                let queue = SQS_QUEUES[queue_idx];
                let queue_url = format!("http://{addr}/000000000000/{queue}");
                let (st, resp_body) = send_http1(
                    addr,
                    Method::POST,
                    "/",
                    &[
                        ("content-type", "application/x-amz-json-1.0"),
                        ("x-amz-target", "AmazonSQS.SendMessage"),
                    ],
                    serde_json::to_vec(&json!({
                        "QueueUrl": queue_url,
                        "MessageBody": body,
                    }))
                    .unwrap(),
                )
                .await;
                let v: Value = serde_json::from_slice(&resp_body).expect("parse SendMessage JSON");
                if let Some(q) = oracle.sqs_queues.get_mut(queue) {
                    assert_eq!(st, StatusCode::OK, "step {step}: SqsSendMessage({queue})");
                    assert!(
                        !v["MessageId"].as_str().unwrap_or_default().is_empty(),
                        "step {step}: MessageId must be non-empty"
                    );
                    q.push(OracleSqsMsg {
                        body,
                        receipt_handle: None,
                        visible: true,
                    });
                } else {
                    assert_eq!(
                        st,
                        StatusCode::BAD_REQUEST,
                        "step {step}: SqsSendMessage missing queue expected 400"
                    );
                    assert_eq!(
                        v["__type"].as_str(),
                        Some("AWS.SimpleQueueService.NonExistentQueue")
                    );
                }
            }
            AwsAction::SqsReceiveMessage {
                queue_idx,
                max_msgs,
            } => {
                let queue = SQS_QUEUES[queue_idx];
                let queue_url = format!("http://{addr}/000000000000/{queue}");
                let (st, resp_body) = send_http1(
                    addr,
                    Method::POST,
                    "/",
                    &[
                        ("content-type", "application/x-amz-json-1.0"),
                        ("x-amz-target", "AmazonSQS.ReceiveMessage"),
                    ],
                    serde_json::to_vec(&json!({
                        "QueueUrl": queue_url,
                        "MaxNumberOfMessages": max_msgs,
                        "VisibilityTimeout": 60,
                    }))
                    .unwrap(),
                )
                .await;
                let v: Value =
                    serde_json::from_slice(&resp_body).expect("parse ReceiveMessage JSON");
                if let Some(q) = oracle.sqs_queues.get_mut(queue) {
                    assert_eq!(
                        st,
                        StatusCode::OK,
                        "step {step}: SqsReceiveMessage({queue})"
                    );
                    let msgs = v["Messages"].as_array().expect("Messages array");
                    let mut expected_indices = Vec::new();
                    for (idx, m) in q.iter().enumerate() {
                        if expected_indices.len() >= max_msgs as usize {
                            break;
                        }
                        if m.visible {
                            expected_indices.push(idx);
                        }
                    }
                    assert_eq!(
                        msgs.len(),
                        expected_indices.len(),
                        "step {step}: SqsReceiveMessage count mismatch"
                    );
                    for (got, idx) in msgs.iter().zip(expected_indices) {
                        let expected_body = q[idx].body.clone();
                        assert_eq!(
                            got["Body"].as_str(),
                            Some(expected_body.as_str()),
                            "step {step}: SqsReceiveMessage body mismatch"
                        );
                        let rh = got["ReceiptHandle"]
                            .as_str()
                            .expect("ReceiptHandle string")
                            .to_string();
                        assert!(!rh.is_empty());
                        q[idx].receipt_handle = Some(rh);
                        q[idx].visible = false;
                    }
                } else {
                    assert_eq!(
                        st,
                        StatusCode::BAD_REQUEST,
                        "step {step}: SqsReceiveMessage missing queue expected 400"
                    );
                    assert_eq!(
                        v["__type"].as_str(),
                        Some("AWS.SimpleQueueService.NonExistentQueue")
                    );
                }
            }
            AwsAction::SqsDeleteMessage {
                queue_idx,
                receipt_slot,
                use_bogus,
            } => {
                let queue = SQS_QUEUES[queue_idx];
                let queue_url = format!("http://{addr}/000000000000/{queue}");
                let receipt_handle = if use_bogus {
                    "rh-nonexistent-bogus-handle".to_string()
                } else if let Some(q) = oracle.sqs_queues.get(queue) {
                    let inflight: Vec<&str> = q
                        .iter()
                        .filter_map(|m| m.receipt_handle.as_deref())
                        .collect();
                    if inflight.is_empty() {
                        "rh-empty-inflight".to_string()
                    } else {
                        inflight[receipt_slot % inflight.len()].to_string()
                    }
                } else {
                    "rh-missing-queue".to_string()
                };

                let (st, resp_body) = send_http1(
                    addr,
                    Method::POST,
                    "/",
                    &[
                        ("content-type", "application/x-amz-json-1.0"),
                        ("x-amz-target", "AmazonSQS.DeleteMessage"),
                    ],
                    serde_json::to_vec(&json!({
                        "QueueUrl": queue_url,
                        "ReceiptHandle": receipt_handle,
                    }))
                    .unwrap(),
                )
                .await;
                let v: Value =
                    serde_json::from_slice(&resp_body).expect("parse DeleteMessage JSON");
                if let Some(q) = oracle.sqs_queues.get_mut(queue) {
                    assert_eq!(st, StatusCode::OK, "step {step}: SqsDeleteMessage({queue})");
                    q.retain(|m| m.receipt_handle.as_deref() != Some(receipt_handle.as_str()));
                } else {
                    assert_eq!(
                        st,
                        StatusCode::BAD_REQUEST,
                        "step {step}: SqsDeleteMessage missing queue expected 400"
                    );
                    assert_eq!(
                        v["__type"].as_str(),
                        Some("AWS.SimpleQueueService.NonExistentQueue")
                    );
                }
            }
            AwsAction::DdbCreateTable { table_idx } => {
                let table = DDB_TABLES[table_idx];
                let (st, resp_body) = send_http1(
                    addr,
                    Method::POST,
                    "/",
                    &[
                        ("content-type", "application/x-amz-json-1.0"),
                        ("x-amz-target", "DynamoDB_20120810.CreateTable"),
                    ],
                    serde_json::to_vec(&json!({
                        "TableName": table,
                        "KeySchema": [{ "AttributeName": "pk", "KeyType": "HASH" }],
                    }))
                    .unwrap(),
                )
                .await;
                let v: Value = serde_json::from_slice(&resp_body).expect("parse CreateTable JSON");
                if oracle.ddb_tables.contains_key(table) {
                    assert_eq!(
                        st,
                        StatusCode::BAD_REQUEST,
                        "step {step}: duplicate DdbCreateTable({table}) expected 400"
                    );
                    assert_eq!(
                        v["__type"].as_str(),
                        Some("com.amazonaws.dynamodb.v20120810#ResourceInUseException")
                    );
                } else {
                    assert_eq!(st, StatusCode::OK, "step {step}: DdbCreateTable({table})");
                    assert_eq!(v["TableDescription"]["TableName"].as_str(), Some(table));
                    oracle.ddb_tables.insert(table.to_string(), BTreeMap::new());
                }
            }
            AwsAction::DdbPutItem {
                table_idx,
                pk_idx,
                val,
                tag,
            } => {
                let table = DDB_TABLES[table_idx];
                let pk = DDB_PKS[pk_idx];
                let item = build_ddb_item(pk, val, &tag);
                let (st, resp_body) = send_http1(
                    addr,
                    Method::POST,
                    "/",
                    &[
                        ("content-type", "application/x-amz-json-1.0"),
                        ("x-amz-target", "DynamoDB_20120810.PutItem"),
                    ],
                    serde_json::to_vec(&json!({
                        "TableName": table,
                        "Item": item,
                        "ReturnValues": "ALL_OLD",
                    }))
                    .unwrap(),
                )
                .await;
                let v: Value = serde_json::from_slice(&resp_body).expect("parse PutItem JSON");
                if let Some(tbl) = oracle.ddb_tables.get_mut(table) {
                    assert_eq!(st, StatusCode::OK, "step {step}: DdbPutItem({table}/{pk})");
                    let prev = tbl.insert(pk.to_string(), item);
                    match prev {
                        Some(old_item) => assert_eq!(
                            v["Attributes"],
                            Value::Object(old_item),
                            "step {step}: PutItem ALL_OLD mismatch"
                        ),
                        None => assert!(
                            v.get("Attributes").is_none(),
                            "step {step}: PutItem ALL_OLD should be absent on fresh key"
                        ),
                    }
                } else {
                    assert_eq!(
                        st,
                        StatusCode::BAD_REQUEST,
                        "step {step}: DdbPutItem missing table expected 400"
                    );
                    assert_eq!(
                        v["__type"].as_str(),
                        Some("com.amazonaws.dynamodb.v20120810#ResourceNotFoundException")
                    );
                }
            }
            AwsAction::DdbGetItem { table_idx, pk_idx } => {
                let table = DDB_TABLES[table_idx];
                let pk = DDB_PKS[pk_idx];
                let (st, resp_body) = send_http1(
                    addr,
                    Method::POST,
                    "/",
                    &[
                        ("content-type", "application/x-amz-json-1.0"),
                        ("x-amz-target", "DynamoDB_20120810.GetItem"),
                    ],
                    serde_json::to_vec(&json!({
                        "TableName": table,
                        "Key": { "pk": { "S": pk } },
                    }))
                    .unwrap(),
                )
                .await;
                let v: Value = serde_json::from_slice(&resp_body).expect("parse GetItem JSON");
                if let Some(tbl) = oracle.ddb_tables.get(table) {
                    assert_eq!(st, StatusCode::OK, "step {step}: DdbGetItem({table}/{pk})");
                    match tbl.get(pk) {
                        Some(expected) => assert_eq!(
                            v["Item"],
                            Value::Object(expected.clone()),
                            "step {step}: DdbGetItem mismatch"
                        ),
                        None => assert!(
                            v.get("Item").is_none(),
                            "step {step}: DdbGetItem should be absent for missing key"
                        ),
                    }
                } else {
                    assert_eq!(
                        st,
                        StatusCode::BAD_REQUEST,
                        "step {step}: DdbGetItem missing table expected 400"
                    );
                    assert_eq!(
                        v["__type"].as_str(),
                        Some("com.amazonaws.dynamodb.v20120810#ResourceNotFoundException")
                    );
                }
            }
            AwsAction::DdbDeleteItem { table_idx, pk_idx } => {
                let table = DDB_TABLES[table_idx];
                let pk = DDB_PKS[pk_idx];
                let (st, resp_body) = send_http1(
                    addr,
                    Method::POST,
                    "/",
                    &[
                        ("content-type", "application/x-amz-json-1.0"),
                        ("x-amz-target", "DynamoDB_20120810.DeleteItem"),
                    ],
                    serde_json::to_vec(&json!({
                        "TableName": table,
                        "Key": { "pk": { "S": pk } },
                        "ReturnValues": "ALL_OLD",
                    }))
                    .unwrap(),
                )
                .await;
                let v: Value = serde_json::from_slice(&resp_body).expect("parse DeleteItem JSON");
                if let Some(tbl) = oracle.ddb_tables.get_mut(table) {
                    assert_eq!(
                        st,
                        StatusCode::OK,
                        "step {step}: DdbDeleteItem({table}/{pk})"
                    );
                    let prev = tbl.remove(pk);
                    match prev {
                        Some(old_item) => assert_eq!(
                            v["Attributes"],
                            Value::Object(old_item),
                            "step {step}: DeleteItem ALL_OLD mismatch"
                        ),
                        None => assert!(
                            v.get("Attributes").is_none(),
                            "step {step}: DeleteItem ALL_OLD should be absent on missing key"
                        ),
                    }
                } else {
                    assert_eq!(
                        st,
                        StatusCode::BAD_REQUEST,
                        "step {step}: DdbDeleteItem missing table expected 400"
                    );
                    assert_eq!(
                        v["__type"].as_str(),
                        Some("com.amazonaws.dynamodb.v20120810#ResourceNotFoundException")
                    );
                }
            }
            AwsAction::SnapshotAndRestore => {
                snap_seq += 1;
                let snap_dir = snap_root.path().join(format!("snap-{snap_seq}"));
                server
                    .snapshot_to_dir(&snap_dir)
                    .expect("snapshot_to_dir during MBT");
                handle.shutdown().await;

                server = Arc::new(
                    AwsEmulatorServer::open_from_dir(&snap_dir).expect("open_from_dir during MBT"),
                );
                handle = Arc::clone(&server)
                    .start_http_server("127.0.0.1:0".parse().unwrap())
                    .await
                    .expect("restart restored AwsEmulatorServer");
                addr = handle.local_addr();

                // Verify live status resource counts match oracle immediately after restore
                let status = server.status();
                let s3_metric = status
                    .services
                    .iter()
                    .find(|s| s.service == "s3")
                    .expect("s3 status metric");
                assert_eq!(
                    s3_metric.resources,
                    oracle.s3_buckets.len() as u64,
                    "step {step}: restored S3 bucket count mismatch"
                );
                assert_eq!(
                    s3_metric.detail,
                    format!(
                        "{} buckets, {} objects",
                        oracle.s3_buckets.len(),
                        oracle.total_s3_objects()
                    ),
                    "step {step}: restored S3 detail mismatch"
                );
                let sqs_metric = status
                    .services
                    .iter()
                    .find(|s| s.service == "sqs")
                    .expect("sqs status metric");
                assert_eq!(
                    sqs_metric.resources,
                    oracle.sqs_queues.len() as u64,
                    "step {step}: restored SQS queue count mismatch"
                );
                assert_eq!(
                    sqs_metric.detail,
                    format!(
                        "{} queues, {} messages",
                        oracle.sqs_queues.len(),
                        oracle.total_sqs_messages()
                    ),
                    "step {step}: restored SQS detail mismatch"
                );
                let ddb_metric = status
                    .services
                    .iter()
                    .find(|s| s.service == "dynamodb")
                    .expect("dynamodb status metric");
                assert_eq!(
                    ddb_metric.resources,
                    oracle.ddb_tables.len() as u64,
                    "step {step}: restored DynamoDB table count mismatch"
                );
                assert_eq!(
                    ddb_metric.detail,
                    format!(
                        "{} tables, {} items",
                        oracle.ddb_tables.len(),
                        oracle.total_ddb_items()
                    ),
                    "step {step}: restored DynamoDB detail mismatch"
                );
            }
        }
    }

    // Final full-state audit across S3, DynamoDB, and status metrics
    for (bucket, expected_objs) in &oracle.s3_buckets {
        let (st, body) = send_http1(
            addr,
            Method::GET,
            &format!("/{bucket}?list-type=2"),
            &[],
            Bytes::new(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let xml = String::from_utf8_lossy(&body);
        let got_keys = extract_xml_tag_values(&xml, "Key");
        let exp_keys: Vec<String> = expected_objs.keys().cloned().collect();
        assert_eq!(got_keys, exp_keys, "final S3 audit failed for {bucket}");
    }

    for (table, expected_items) in &oracle.ddb_tables {
        let (st, body) = send_http1(
            addr,
            Method::POST,
            "/",
            &[
                ("content-type", "application/x-amz-json-1.0"),
                ("x-amz-target", "DynamoDB_20120810.Scan"),
            ],
            serde_json::to_vec(&json!({ "TableName": table })).unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let v: Value = serde_json::from_slice(&body).expect("parse Scan JSON");
        assert_eq!(
            v["Count"].as_u64(),
            Some(expected_items.len() as u64),
            "final DynamoDB Scan count mismatch for {table}"
        );
    }

    handle.shutdown().await;
}

// ===========================================================================
// MBT Suite 2: AlarmEngine Arbitrary-Transition State Machine (SQLite WAL)
// ===========================================================================

const ALARM_SERVICES: &[(&str, &str)] = &[
    ("auth-svc", "rule-auth-slo"),
    ("pay-svc", "rule-pay-slo"),
    ("search-svc", "rule-search-slo"),
];
const ACK_ACTORS: &[&str] = &["alice@makefast.dev", "bob@makefast.dev", "oncall-bot"];

#[derive(Debug, Clone)]
enum AlarmAction {
    EvaluateBreach { svc_idx: usize, latency_only: bool },
    EvaluateHealthy { svc_idx: usize },
    Acknowledge { svc_idx: usize, actor_idx: usize },
    EscalateCheck { advance_secs: u64 },
    ReloadStore,
}

fn arb_alarm_action() -> impl Strategy<Value = AlarmAction> {
    prop_oneof![
        4 => (0..ALARM_SERVICES.len(), any::<bool>())
            .prop_map(|(svc_idx, latency_only)| AlarmAction::EvaluateBreach {
                svc_idx,
                latency_only,
            }),
        4 => (0..ALARM_SERVICES.len())
            .prop_map(|svc_idx| AlarmAction::EvaluateHealthy { svc_idx }),
        3 => (0..ALARM_SERVICES.len(), 0..ACK_ACTORS.len())
            .prop_map(|(svc_idx, actor_idx)| AlarmAction::Acknowledge { svc_idx, actor_idx }),
        3 => (0u64..=180u64)
            .prop_map(|advance_secs| AlarmAction::EscalateCheck { advance_secs }),
        2 => Just(AlarmAction::ReloadStore),
    ]
}

#[derive(Debug, Clone)]
struct OracleAlarm {
    alarm_id: String,
    rule_id: String,
    service: String,
    state: AlarmState,
    triggered_epoch_s: i64,
    acknowledged_by: Option<String>,
    escalation_level: u32,
    assigned_oncall: Option<String>,
}

#[derive(Debug, Default)]
struct AlarmStateOracle {
    schedules: BTreeMap<String, OncallSchedule>,
    open_by_rule: BTreeMap<String, OracleAlarm>,
    resolved: BTreeMap<String, OracleAlarm>,
    /// Tracks whether each service currently has breaching telemetry in the latest window.
    currently_breaching: BTreeMap<String, bool>,
    /// Tracks whether each service has received >= min_sample_count spans.
    has_samples: BTreeSet<String>,
}

fn build_alarm_rules() -> Vec<SloAlertRule> {
    ALARM_SERVICES
        .iter()
        .map(|(svc, rule_id)| SloAlertRule {
            rule_id: (*rule_id).to_string(),
            service: (*svc).to_string(),
            slo_target_availability: 0.99,
            max_error_rate: 0.10,
            max_p99_ms: 100.0,
            min_sample_count: 3,
            window_limit: 3,
            severity: RiskLevel::High,
        })
        .collect()
}

fn verify_alarm_engine_against_oracle(step: usize, store: &AlarmStore, oracle: &AlarmStateOracle) {
    let active = store.list_active_alarms().expect("list_active_alarms");
    assert_eq!(
        active.len(),
        oracle.open_by_rule.len(),
        "step {step}: active alarm count mismatch"
    );

    for alarm in &active {
        let expected = oracle
            .open_by_rule
            .get(&alarm.rule_id)
            .unwrap_or_else(|| panic!("step {step}: unexpected open alarm for {}", alarm.rule_id));
        assert_eq!(
            alarm.alarm_id, expected.alarm_id,
            "step {step}: alarm_id mismatch"
        );
        assert_eq!(
            alarm.service, expected.service,
            "step {step}: service mismatch"
        );
        assert_eq!(alarm.state, expected.state, "step {step}: state mismatch");
        assert_eq!(
            alarm.acknowledged_by, expected.acknowledged_by,
            "step {step}: acknowledged_by mismatch"
        );
        assert_eq!(
            alarm.escalation_level, expected.escalation_level,
            "step {step}: escalation_level mismatch"
        );
        assert_eq!(
            alarm.assigned_oncall, expected.assigned_oncall,
            "step {step}: assigned_oncall mismatch"
        );
    }

    let any_firing = oracle
        .open_by_rule
        .values()
        .any(|a| a.state == AlarmState::Firing);
    assert_eq!(
        format_cli_alarm_banner(&active).is_some(),
        any_firing,
        "step {step}: CLI alarm banner presence mismatch"
    );

    let resolved = store
        .list_alarms(Some(AlarmState::Resolved))
        .expect("list resolved alarms");
    assert_eq!(
        resolved.len(),
        oracle.resolved.len(),
        "step {step}: resolved alarm history count mismatch"
    );
    for alarm in &resolved {
        let expected = oracle
            .resolved
            .get(&alarm.alarm_id)
            .unwrap_or_else(|| panic!("step {step}: unexpected resolved alarm {}", alarm.alarm_id));
        assert_eq!(alarm.state, AlarmState::Resolved);
        assert_eq!(alarm.rule_id, expected.rule_id);
        assert_eq!(alarm.service, expected.service);
    }
}

fn run_alarm_mbt_sequence(actions: Vec<AlarmAction>) {
    let dir = tempdir().expect("tempdir for AlarmStore");
    let alarm_db_path = dir.path().join("alarms.sqlite");
    let telemetry = TelemetryStore::open_in_memory().expect("open TelemetryStore");

    let mut alarm_store = Arc::new(AlarmStore::open(&alarm_db_path).expect("open WAL AlarmStore"));
    assert_eq!(
        alarm_store.journal_mode().expect("journal_mode"),
        "wal",
        "file-backed AlarmStore must use WAL mode"
    );
    let mut engine = AlarmEngine::new(Arc::clone(&alarm_store));

    let rules = build_alarm_rules();
    let mut oracle = AlarmStateOracle::default();

    // Configure schedules for auth-svc (60s) and pay-svc (120s); leave search-svc unscheduled
    let schedules = [
        OncallSchedule {
            schedule_id: "sched-auth".to_string(),
            service: "auth-svc".to_string(),
            primary_actor: "auth-primary@makefast.dev".to_string(),
            secondary_actor: "auth-secondary@makefast.dev".to_string(),
            escalate_after_secs: 60,
        },
        OncallSchedule {
            schedule_id: "sched-pay".to_string(),
            service: "pay-svc".to_string(),
            primary_actor: "pay-primary@makefast.dev".to_string(),
            secondary_actor: "pay-secondary@makefast.dev".to_string(),
            escalate_after_secs: 120,
        },
    ];
    for sched in &schedules {
        engine.upsert_schedule(sched).expect("upsert schedule");
        oracle
            .schedules
            .insert(sched.service.clone(), sched.clone());
    }

    let mut span_epoch_secs: i64 = 1_700_000_000;
    let mut span_seq: u64 = 0;
    // Start escalation clock slightly ahead of real wall clock so any newly triggered alarm has
    // deterministic non-negative elapsed time once advanced.
    let mut escalation_now_secs: i64 = Utc::now().timestamp() + 10;

    for (step, action) in actions.into_iter().enumerate() {
        match action {
            AlarmAction::EvaluateBreach {
                svc_idx,
                latency_only,
            } => {
                let (svc, _) = ALARM_SERVICES[svc_idx];
                span_epoch_secs += 10;
                let ts_rfc = DateTime::from_timestamp(span_epoch_secs, 0)
                    .unwrap()
                    .to_rfc3339();
                let mut batch = Vec::with_capacity(3);
                for _ in 0..3 {
                    span_seq += 1;
                    batch.push(SpanRecord {
                        trace_id: format!("tr-{span_seq:06}"),
                        span_id: format!("sp-{span_seq:06}"),
                        service_name: svc.to_string(),
                        operation_name: "POST /work".to_string(),
                        http_route: Some("/work".to_string()),
                        status_code: if latency_only { 200 } else { 503 },
                        duration_ms: 450.0,
                        is_error: !latency_only,
                        attributes: BTreeMap::new(),
                        recorded_at_utc: ts_rfc.clone(),
                    });
                }
                telemetry.insert_spans(&batch).expect("insert breach spans");
                oracle.has_samples.insert(svc.to_string());
                oracle.currently_breaching.insert(svc.to_string(), true);

                let active_returned = engine
                    .evaluate_service_rules(&telemetry, &rules)
                    .expect("evaluate_service_rules breach");

                // Update oracle for all rules
                for rule in &rules {
                    let has_s = oracle.has_samples.contains(&rule.service);
                    let breaching = oracle
                        .currently_breaching
                        .get(&rule.service)
                        .copied()
                        .unwrap_or(false);
                    if has_s && breaching {
                        if let Some(existing) = oracle.open_by_rule.get_mut(&rule.rule_id) {
                            // Idempotent re-evaluation keeps alarm_id and state
                            let got = active_returned
                                .iter()
                                .find(|a| a.rule_id == rule.rule_id)
                                .expect("existing open alarm returned");
                            assert_eq!(
                                got.alarm_id, existing.alarm_id,
                                "step {step}: idempotent re-eval must keep alarm_id"
                            );
                            if existing.assigned_oncall.is_none() {
                                existing.assigned_oncall = oracle
                                    .schedules
                                    .get(&rule.service)
                                    .map(|s| s.primary_actor.clone());
                            }
                        } else {
                            // Fresh Firing alarm (or re-firing after a previous Resolve)
                            let got = active_returned
                                .iter()
                                .find(|a| a.rule_id == rule.rule_id)
                                .expect("new firing alarm returned");
                            assert!(
                                !oracle.resolved.contains_key(&got.alarm_id),
                                "step {step}: re-fired alarm must have a fresh alarm_id"
                            );
                            let trig_epoch = DateTime::parse_from_rfc3339(&got.triggered_at_utc)
                                .expect("parse triggered_at_utc")
                                .with_timezone(&Utc)
                                .timestamp();
                            oracle.open_by_rule.insert(
                                rule.rule_id.clone(),
                                OracleAlarm {
                                    alarm_id: got.alarm_id.clone(),
                                    rule_id: rule.rule_id.clone(),
                                    service: rule.service.clone(),
                                    state: AlarmState::Firing,
                                    triggered_epoch_s: trig_epoch,
                                    acknowledged_by: None,
                                    escalation_level: 0,
                                    assigned_oncall: oracle
                                        .schedules
                                        .get(&rule.service)
                                        .map(|s| s.primary_actor.clone()),
                                },
                            );
                        }
                    } else if has_s {
                        if let Some(mut closed) = oracle.open_by_rule.remove(&rule.rule_id) {
                            closed.state = AlarmState::Resolved;
                            oracle.resolved.insert(closed.alarm_id.clone(), closed);
                        }
                    }
                }
            }
            AlarmAction::EvaluateHealthy { svc_idx } => {
                let (svc, _) = ALARM_SERVICES[svc_idx];
                span_epoch_secs += 10;
                let ts_rfc = DateTime::from_timestamp(span_epoch_secs, 0)
                    .unwrap()
                    .to_rfc3339();
                let mut batch = Vec::with_capacity(3);
                for _ in 0..3 {
                    span_seq += 1;
                    batch.push(SpanRecord {
                        trace_id: format!("tr-{span_seq:06}"),
                        span_id: format!("sp-{span_seq:06}"),
                        service_name: svc.to_string(),
                        operation_name: "POST /work".to_string(),
                        http_route: Some("/work".to_string()),
                        status_code: 200,
                        duration_ms: 12.0,
                        is_error: false,
                        attributes: BTreeMap::new(),
                        recorded_at_utc: ts_rfc.clone(),
                    });
                }
                telemetry
                    .insert_spans(&batch)
                    .expect("insert healthy spans");
                oracle.has_samples.insert(svc.to_string());
                oracle.currently_breaching.insert(svc.to_string(), false);

                let _active_returned = engine
                    .evaluate_service_rules(&telemetry, &rules)
                    .expect("evaluate_service_rules healthy");

                for rule in &rules {
                    let has_s = oracle.has_samples.contains(&rule.service);
                    let breaching = oracle
                        .currently_breaching
                        .get(&rule.service)
                        .copied()
                        .unwrap_or(false);
                    if has_s && !breaching {
                        if let Some(mut closed) = oracle.open_by_rule.remove(&rule.rule_id) {
                            closed.state = AlarmState::Resolved;
                            oracle.resolved.insert(closed.alarm_id.clone(), closed);
                        }
                    }
                }
            }
            AlarmAction::Acknowledge { svc_idx, actor_idx } => {
                let (_, rule_id) = ALARM_SERVICES[svc_idx];
                let actor = ACK_ACTORS[actor_idx];
                if let Some(open) = oracle.open_by_rule.get_mut(rule_id) {
                    let acked = engine
                        .acknowledge_alarm(&open.alarm_id, actor)
                        .expect("acknowledge open alarm");
                    open.state = AlarmState::Acknowledged;
                    open.acknowledged_by = Some(actor.to_string());
                    assert_eq!(acked.state, AlarmState::Acknowledged);
                    assert_eq!(acked.acknowledged_by.as_deref(), Some(actor));
                    assert!(acked.acknowledged_at_utc.is_some());
                } else {
                    let err = engine
                        .acknowledge_alarm("alm-does-not-exist", actor)
                        .expect_err("nonexistent alarm must fail");
                    assert!(
                        matches!(err, TelemetryError::NotFound(_)),
                        "step {step}: expected NotFound, got {err:?}"
                    );
                }
            }
            AlarmAction::EscalateCheck { advance_secs } => {
                // Ensure escalation_now_secs is always >= max triggered_epoch_s of open alarms
                // before advancing, so wall-clock progression during the test never causes drift.
                let max_trig = oracle
                    .open_by_rule
                    .values()
                    .map(|a| a.triggered_epoch_s)
                    .max()
                    .unwrap_or(escalation_now_secs);
                if escalation_now_secs < max_trig {
                    escalation_now_secs = max_trig;
                }
                escalation_now_secs += advance_secs as i64;

                let escalated = engine
                    .escalate_unacknowledged(escalation_now_secs)
                    .expect("escalate_unacknowledged");

                let mut expected_escalated_ids = BTreeSet::new();
                for alarm in oracle.open_by_rule.values_mut() {
                    if alarm.state != AlarmState::Firing {
                        continue;
                    }
                    let Some(sched) = oracle.schedules.get(&alarm.service) else {
                        continue;
                    };
                    let elapsed_i64 = escalation_now_secs - alarm.triggered_epoch_s;
                    if elapsed_i64 < 0 {
                        continue;
                    }
                    let elapsed = elapsed_i64 as u64;
                    if elapsed < sched.escalate_after_secs {
                        continue;
                    }
                    let target_level = match elapsed.checked_div(sched.escalate_after_secs) {
                        Some(steps) => u32::try_from(steps.max(1)).unwrap_or(u32::MAX),
                        None => alarm.escalation_level.max(1),
                    };
                    if target_level > alarm.escalation_level
                        || alarm.assigned_oncall.as_deref() != Some(sched.secondary_actor.as_str())
                    {
                        alarm.escalation_level = target_level.max(alarm.escalation_level + 1).min(
                            if sched.escalate_after_secs == 0 {
                                1
                            } else {
                                target_level
                            },
                        );
                        alarm.assigned_oncall = Some(sched.secondary_actor.clone());
                        expected_escalated_ids.insert(alarm.alarm_id.clone());
                    }
                }

                let actual_escalated_ids: BTreeSet<String> =
                    escalated.iter().map(|a| a.alarm_id.clone()).collect();
                assert_eq!(
                    actual_escalated_ids, expected_escalated_ids,
                    "step {step}: escalated alarm set mismatch at now={escalation_now_secs}"
                );
            }
            AlarmAction::ReloadStore => {
                drop(engine);
                drop(alarm_store);
                alarm_store =
                    Arc::new(AlarmStore::open(&alarm_db_path).expect("reopen WAL AlarmStore"));
                assert_eq!(alarm_store.journal_mode().expect("journal_mode"), "wal");
                engine = AlarmEngine::new(Arc::clone(&alarm_store));

                // Schedules must survive SQLite WAL reload intact
                let reloaded_schedules = alarm_store.list_schedules().expect("list_schedules");
                assert_eq!(reloaded_schedules.len(), oracle.schedules.len());
            }
        }

        verify_alarm_engine_against_oracle(step, &alarm_store, &oracle);
    }
}

// ===========================================================================
// MBT Suite 3: TelemetryStore OTLP Ingest & SLO/PromQL State Machine (SQLite WAL)
// ===========================================================================

const TEL_SERVICES: &[&str] = &["api-gw", "billing", "worker"];
const TEL_ROUTES: &[&str] = &["/v1/checkout", "/v1/orders", "/v1/health"];
const TEL_METRICS: &[&str] = &["cpu_busy_pct", "mem_used_mb"];
const TEL_INSTANCES: &[&str] = &["inst-a", "inst-b", "inst-c"];
const TEL_SEVERITIES: &[&str] = &["INFO", "WARN", "ERROR"];

#[derive(Debug, Clone)]
enum TelemetryAction {
    IngestSpan {
        svc_idx: usize,
        route_idx: usize,
        status_code: u16,
        is_error: bool,
        duration_ms_x10: u32,
        upsert_prev: bool,
    },
    IngestMetric {
        svc_idx: usize,
        metric_idx: usize,
        instance_idx: usize,
        value_x10: u32,
    },
    IngestLog {
        svc_idx: usize,
        severity_idx: usize,
        msg: String,
    },
    QuerySloSummary {
        svc_idx: usize,
        window_limit: usize,
    },
    QueryPromqlInstant {
        svc_idx: usize,
        metric_idx: usize,
    },
    ReloadAndAudit,
}

fn arb_telemetry_action() -> impl Strategy<Value = TelemetryAction> {
    prop_oneof![
        5 => (
            0..TEL_SERVICES.len(),
            0..TEL_ROUTES.len(),
            prop_oneof![Just(200u16), Just(201u16), Just(404u16), Just(500u16), Just(503u16)],
            any::<bool>(),
            1u32..=20_000u32,
            prop::bool::weighted(0.15),
        )
            .prop_map(
                |(svc_idx, route_idx, status_code, is_error, duration_ms_x10, upsert_prev)| {
                    TelemetryAction::IngestSpan {
                        svc_idx,
                        route_idx,
                        status_code,
                        is_error,
                        duration_ms_x10,
                        upsert_prev,
                    }
                },
            ),
        4 => (
            0..TEL_SERVICES.len(),
            0..TEL_METRICS.len(),
            0..TEL_INSTANCES.len(),
            1u32..=10_000u32,
        )
            .prop_map(
                |(svc_idx, metric_idx, instance_idx, value_x10)| TelemetryAction::IngestMetric {
                    svc_idx,
                    metric_idx,
                    instance_idx,
                    value_x10,
                },
            ),
        2 => (0..TEL_SERVICES.len(), 0..TEL_SEVERITIES.len(), "[a-z0-9 ]{1,20}")
            .prop_map(|(svc_idx, severity_idx, msg)| TelemetryAction::IngestLog {
                svc_idx,
                severity_idx,
                msg,
            }),
        3 => (0..TEL_SERVICES.len(), 0usize..=25usize)
            .prop_map(|(svc_idx, window_limit)| TelemetryAction::QuerySloSummary {
                svc_idx,
                window_limit,
            }),
        3 => (0..TEL_SERVICES.len(), 0..TEL_METRICS.len())
            .prop_map(|(svc_idx, metric_idx)| TelemetryAction::QueryPromqlInstant {
                svc_idx,
                metric_idx,
            }),
        2 => Just(TelemetryAction::ReloadAndAudit),
    ]
}

#[derive(Debug, Clone)]
struct OracleSpan {
    service_name: String,
    http_route: String,
    status_code: u16,
    duration_ms: f64,
    is_error: bool,
    recorded_epoch_ms: i64,
    order_seq: u64,
}

#[derive(Debug, Default)]
struct TelemetryOracle {
    /// Keyed by `(trace_id, span_id)` to mirror SQLite PRIMARY KEY upsert semantics.
    spans: BTreeMap<(String, String), OracleSpan>,
    /// Chronological list of inserted `(trace_id, span_id)` keys for upsert targeting.
    span_keys: Vec<(String, String)>,
    /// Keyed by `(service, metric, instance)` -> latest `(epoch_ms, value)`.
    latest_metrics: BTreeMap<(String, String, String), (i64, f64)>,
    total_metric_rows: u64,
    /// Per-service log count.
    logs_by_service: BTreeMap<String, Vec<(String, String)>>,
    total_log_rows: u64,
}

fn oracle_nearest_rank(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = (q.clamp(0.0, 1.0) * (sorted.len() as f64)).ceil() as usize;
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[idx]
}

impl TelemetryOracle {
    fn discovered_services(&self) -> Vec<String> {
        let mut set = BTreeSet::new();
        for s in self.spans.values() {
            set.insert(s.service_name.clone());
        }
        for (svc, _, _) in self.latest_metrics.keys() {
            set.insert(svc.clone());
        }
        for svc in self.logs_by_service.keys() {
            set.insert(svc.clone());
        }
        set.into_iter().collect()
    }

    fn expected_slo(
        &self,
        service: &str,
        window_limit: usize,
    ) -> (u64, u64, f64, f64, f64, f64, Option<String>) {
        if window_limit == 0 {
            return (0, 0, 0.0, 0.0, 0.0, 0.0, None);
        }
        let mut svc_spans: Vec<&OracleSpan> = self
            .spans
            .values()
            .filter(|s| s.service_name == service)
            .collect();
        svc_spans.sort_by(|a, b| {
            b.recorded_epoch_ms
                .cmp(&a.recorded_epoch_ms)
                .then_with(|| b.order_seq.cmp(&a.order_seq))
        });
        svc_spans.truncate(window_limit);

        if svc_spans.is_empty() {
            return (0, 0, 0.0, 0.0, 0.0, 0.0, None);
        }

        let total = svc_spans.len() as u64;
        let mut errors = 0u64;
        let mut durations = Vec::with_capacity(svc_spans.len());
        let mut failing_routes: BTreeMap<String, u64> = BTreeMap::new();
        for s in &svc_spans {
            durations.push(s.duration_ms);
            if s.is_error || s.status_code >= 500 {
                errors += 1;
                *failing_routes.entry(s.http_route.clone()).or_insert(0) += 1;
            }
        }
        durations.sort_by(|a, b| a.total_cmp(b));
        let err_rate = ((errors as f64) / (total as f64)).clamp(0.0, 1.0);
        let p50 = oracle_nearest_rank(&durations, 0.50);
        let p95 = oracle_nearest_rank(&durations, 0.95);
        let p99 = oracle_nearest_rank(&durations, 0.99);
        let top_route = failing_routes
            .into_iter()
            .max_by(|(ra, ca), (rb, cb)| ca.cmp(cb).then_with(|| rb.cmp(ra)))
            .map(|(r, _)| r);
        (total, errors, err_rate, p50, p95, p99, top_route)
    }
}

fn extract_optional_single_vector(res: PromEvalResult) -> Option<f64> {
    match res {
        PromEvalResult::Vector(samples) => {
            if samples.is_empty() {
                None
            } else {
                assert_eq!(
                    samples.len(),
                    1,
                    "expected 0 or 1 vector sample, got {samples:?}"
                );
                Some(samples[0].value)
            }
        }
        other => panic!("expected PromEvalResult::Vector, got {other:?}"),
    }
}

fn run_telemetry_mbt_sequence(actions: Vec<TelemetryAction>) {
    let dir = tempdir().expect("tempdir for TelemetryStore");
    let db_path = dir.path().join("telemetry.sqlite");

    let mut store = TelemetryStore::open(&db_path).expect("open WAL TelemetryStore");
    assert_eq!(
        store.journal_mode().expect("journal_mode"),
        "wal",
        "file-backed TelemetryStore must use WAL mode"
    );
    let mut oracle = TelemetryOracle::default();

    let mut clock_ms: i64 = 1_700_000_000_000;
    let mut span_seq: u64 = 0;

    for (step, action) in actions.into_iter().enumerate() {
        match action {
            TelemetryAction::IngestSpan {
                svc_idx,
                route_idx,
                status_code,
                is_error,
                duration_ms_x10,
                upsert_prev,
            } => {
                clock_ms += 1_000;
                span_seq += 1;
                let (trace_id, span_id) = if upsert_prev && !oracle.span_keys.is_empty() {
                    let idx = (span_seq as usize) % oracle.span_keys.len();
                    oracle.span_keys[idx].clone()
                } else {
                    let key = (format!("tr-{span_seq:05}"), format!("sp-{span_seq:05}"));
                    oracle.span_keys.push(key.clone());
                    key
                };

                let svc = TEL_SERVICES[svc_idx];
                let route = TEL_ROUTES[route_idx];
                let duration_ms = f64::from(duration_ms_x10) / 10.0;
                let ts_rfc = DateTime::from_timestamp_millis(clock_ms)
                    .unwrap()
                    .to_rfc3339();

                let rec = SpanRecord {
                    trace_id: trace_id.clone(),
                    span_id: span_id.clone(),
                    service_name: svc.to_string(),
                    operation_name: format!("GET {route}"),
                    http_route: Some(route.to_string()),
                    status_code,
                    duration_ms,
                    is_error,
                    attributes: BTreeMap::new(),
                    recorded_at_utc: ts_rfc,
                };
                let inserted = store.insert_spans(&[rec]).expect("insert_spans");
                assert_eq!(inserted, 1);

                let effective_error = is_error || status_code >= 500;
                oracle.spans.insert(
                    (trace_id, span_id),
                    OracleSpan {
                        service_name: svc.to_string(),
                        http_route: route.to_string(),
                        status_code,
                        duration_ms,
                        is_error: effective_error,
                        recorded_epoch_ms: clock_ms,
                        order_seq: span_seq,
                    },
                );
            }
            TelemetryAction::IngestMetric {
                svc_idx,
                metric_idx,
                instance_idx,
                value_x10,
            } => {
                clock_ms += 1_000;
                let svc = TEL_SERVICES[svc_idx];
                let metric = TEL_METRICS[metric_idx];
                let inst = TEL_INSTANCES[instance_idx];
                let val = f64::from(value_x10) / 10.0;
                let ts_rfc = DateTime::from_timestamp_millis(clock_ms)
                    .unwrap()
                    .to_rfc3339();

                let mut labels = BTreeMap::new();
                labels.insert("instance".to_string(), inst.to_string());
                let pt = MetricPoint {
                    service_name: svc.to_string(),
                    metric_name: metric.to_string(),
                    labels,
                    value: val,
                    recorded_at_utc: ts_rfc,
                };
                let inserted = store.insert_metrics(&[pt]).expect("insert_metrics");
                assert_eq!(inserted, 1);

                oracle.latest_metrics.insert(
                    (svc.to_string(), metric.to_string(), inst.to_string()),
                    (clock_ms, val),
                );
                oracle.total_metric_rows += 1;
            }
            TelemetryAction::IngestLog {
                svc_idx,
                severity_idx,
                msg,
            } => {
                clock_ms += 1_000;
                let svc = TEL_SERVICES[svc_idx];
                let sev = TEL_SEVERITIES[severity_idx];
                let ts_rfc = DateTime::from_timestamp_millis(clock_ms)
                    .unwrap()
                    .to_rfc3339();

                let log = LogRecord {
                    service_name: svc.to_string(),
                    severity_text: sev.to_string(),
                    body: msg.clone(),
                    trace_id: None,
                    attributes: BTreeMap::new(),
                    recorded_at_utc: ts_rfc,
                };
                let inserted = store.insert_logs(&[log]).expect("insert_logs");
                assert_eq!(inserted, 1);

                oracle
                    .logs_by_service
                    .entry(svc.to_string())
                    .or_default()
                    .push((sev.to_string(), msg));
                oracle.total_log_rows += 1;
            }
            TelemetryAction::QuerySloSummary {
                svc_idx,
                window_limit,
            } => {
                let svc = TEL_SERVICES[svc_idx];
                let actual = store
                    .service_slo_summary(svc, window_limit)
                    .expect("service_slo_summary");
                let (exp_total, exp_err, exp_rate, exp_p50, exp_p95, exp_p99, exp_route) =
                    oracle.expected_slo(svc, window_limit);

                assert_eq!(
                    actual.total_spans, exp_total,
                    "step {step}: total_spans mismatch"
                );
                assert_eq!(
                    actual.error_spans, exp_err,
                    "step {step}: error_spans mismatch"
                );
                assert!(
                    (actual.error_rate - exp_rate).abs() < 1e-12,
                    "step {step}: error_rate mismatch: {} vs {}",
                    actual.error_rate,
                    exp_rate
                );
                assert!(
                    (actual.p50_ms - exp_p50).abs() < 1e-9,
                    "step {step}: p50 mismatch: {} vs {}",
                    actual.p50_ms,
                    exp_p50
                );
                assert!(
                    (actual.p95_ms - exp_p95).abs() < 1e-9,
                    "step {step}: p95 mismatch: {} vs {}",
                    actual.p95_ms,
                    exp_p95
                );
                assert!(
                    (actual.p99_ms - exp_p99).abs() < 1e-9,
                    "step {step}: p99 mismatch: {} vs {}",
                    actual.p99_ms,
                    exp_p99
                );
                assert_eq!(
                    actual.top_failing_route, exp_route,
                    "step {step}: top_failing_route mismatch"
                );
            }
            TelemetryAction::QueryPromqlInstant {
                svc_idx,
                metric_idx,
            } => {
                let svc = TEL_SERVICES[svc_idx];
                let metric = TEL_METRICS[metric_idx];
                let eval_ts = clock_ms;

                // 1. Synthesized RED total requests counter
                let exp_req_total = oracle
                    .spans
                    .values()
                    .filter(|s| s.service_name == svc)
                    .count();
                let prom_req = extract_optional_single_vector(
                    evaluate_promql_instant(
                        &store,
                        &format!(r#"sum(http_requests_total{{service="{svc}"}})"#),
                        Some(eval_ts),
                    )
                    .expect("promql http_requests_total"),
                );
                if exp_req_total == 0 {
                    assert_eq!(
                        prom_req, None,
                        "step {step}: expected empty http_requests_total"
                    );
                } else {
                    assert!(
                        (prom_req.unwrap() - (exp_req_total as f64)).abs() < 1e-9,
                        "step {step}: http_requests_total mismatch: {prom_req:?} vs {exp_req_total}"
                    );
                }

                // 2. Synthesized RED error counter
                let exp_err_total = oracle
                    .spans
                    .values()
                    .filter(|s| s.service_name == svc && s.is_error)
                    .count();
                let prom_err = extract_optional_single_vector(
                    evaluate_promql_instant(
                        &store,
                        &format!(r#"sum(http_request_errors_total{{service="{svc}"}})"#),
                        Some(eval_ts),
                    )
                    .expect("promql http_request_errors_total"),
                );
                if exp_err_total == 0 {
                    assert_eq!(
                        prom_err, None,
                        "step {step}: expected empty http_request_errors_total"
                    );
                } else {
                    assert!(
                        (prom_err.unwrap() - (exp_err_total as f64)).abs() < 1e-9,
                        "step {step}: http_request_errors_total mismatch: {prom_err:?} vs {exp_err_total}"
                    );
                }

                // 3. Explicit metric sum / count / avg across instances
                let live_vals: Vec<f64> = oracle
                    .latest_metrics
                    .iter()
                    .filter(|((s, m, _), (ts, _))| {
                        s == svc && m == metric && (eval_ts - *ts) <= 5 * 60 * 1_000
                    })
                    .map(|(_, (_, v))| *v)
                    .collect();

                let prom_sum = extract_optional_single_vector(
                    evaluate_promql_instant(
                        &store,
                        &format!(r#"sum({metric}{{service="{svc}"}})"#),
                        Some(eval_ts),
                    )
                    .expect("promql sum"),
                );
                let prom_count = extract_optional_single_vector(
                    evaluate_promql_instant(
                        &store,
                        &format!(r#"count({metric}{{service="{svc}"}})"#),
                        Some(eval_ts),
                    )
                    .expect("promql count"),
                );
                let prom_avg = extract_optional_single_vector(
                    evaluate_promql_instant(
                        &store,
                        &format!(r#"avg({metric}{{service="{svc}"}})"#),
                        Some(eval_ts),
                    )
                    .expect("promql avg"),
                );

                if live_vals.is_empty() {
                    assert_eq!(prom_sum, None);
                    assert_eq!(prom_count, None);
                    assert_eq!(prom_avg, None);
                } else {
                    let ref_sum: f64 = live_vals.iter().sum();
                    let ref_count = live_vals.len() as f64;
                    let ref_avg = ref_sum / ref_count;
                    assert!(
                        (prom_sum.unwrap() - ref_sum).abs() < 1e-6,
                        "step {step}: prom sum mismatch: {prom_sum:?} vs {ref_sum}"
                    );
                    assert!(
                        (prom_count.unwrap() - ref_count).abs() < 1e-9,
                        "step {step}: prom count mismatch: {prom_count:?} vs {ref_count}"
                    );
                    assert!(
                        (prom_avg.unwrap() - ref_avg).abs() < 1e-6,
                        "step {step}: prom avg mismatch: {prom_avg:?} vs {ref_avg}"
                    );
                }
            }
            TelemetryAction::ReloadAndAudit => {
                drop(store);
                store = TelemetryStore::open(&db_path).expect("reopen WAL TelemetryStore");
                assert_eq!(store.journal_mode().expect("journal_mode"), "wal");

                assert_eq!(
                    store.discovered_services().expect("discovered_services"),
                    oracle.discovered_services(),
                    "step {step}: discovered_services mismatch after WAL reload"
                );
                let console = store.console_summary().expect("console_summary");
                assert_eq!(
                    console.total_spans,
                    oracle.spans.len() as u64,
                    "step {step}: console total_spans mismatch"
                );
                assert_eq!(
                    console.total_metrics, oracle.total_metric_rows,
                    "step {step}: console total_metrics mismatch"
                );
                assert_eq!(
                    console.total_logs, oracle.total_log_rows,
                    "step {step}: console total_logs mismatch"
                );
                for (svc, exp_logs) in &oracle.logs_by_service {
                    let got_logs = store.list_logs(svc, exp_logs.len() + 5).expect("list_logs");
                    assert_eq!(
                        got_logs.len(),
                        exp_logs.len(),
                        "step {step}: log count mismatch for {svc}"
                    );
                }
            }
        }
    }
}

// ===========================================================================
// Proptest Entrypoints
// ===========================================================================

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    #[test]
    fn mbt_aws_emulator_multi_service_state_machine_and_snapshot_restore(
        actions in prop::collection::vec(arb_aws_action(), 12..=35),
    ) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build tokio runtime");
        rt.block_on(run_aws_mbt_sequence(actions));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(20))]

    #[test]
    fn mbt_alarm_engine_arbitrary_transitions_and_wal_persistence(
        actions in prop::collection::vec(arb_alarm_action(), 10..=30),
    ) {
        run_alarm_mbt_sequence(actions);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    #[test]
    fn mbt_telemetry_store_otlp_ingest_slo_and_promql_state_machine(
        actions in prop::collection::vec(arb_telemetry_action(), 12..=35),
    ) {
        run_telemetry_mbt_sequence(actions);
    }
}
