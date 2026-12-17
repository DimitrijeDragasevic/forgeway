//! Live TLS 1.3 tests for `AuroraCloneClient`:
//! - Verifies real AWS Signature Version 4 (`AWS4-HMAC-SHA256`) headers including STS
//!   `x-amz-security-token`.
//! - Verifies `RestoreDBClusterToPointInTime` (`RestoreType=copy-on-write`,
//!   `UseLatestRestorableTime=true`, Serverless v2 ACUs, `ManagedBy=makefast-aurora-clone`).
//! - Verifies `CreateDBInstance`, `DescribeDBClusters` polling until `available`, and
//!   `DeleteDBInstance` + `DeleteDBCluster` cleanup.
//! - Verifies the hard local safety guardrail refusing to delete any production cluster
//!   lacking the `makefast-fork-` prefix before sending any network traffic.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use chrono::{NaiveDateTime, TimeZone, Utc};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use mf_fork::{
    ensure_aurora_fork_prefix, normalize_aurora_clone_id, sign_aws_rds_sigv4, AuroraCloneClient,
    AuroraCloneRequest, AwsAuroraCredentials, ForkError,
};
use rcgen::{CertificateParams, DnType, KeyPair, SanType};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

fn parse_form(body: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for pair in body.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            map.insert(percent_decode(k), percent_decode(v));
        }
    }
    map
}

fn percent_decode(raw: &str) -> String {
    let mut bytes = Vec::with_capacity(raw.len());
    let raw_b = raw.as_bytes();
    let mut i = 0;
    while i < raw_b.len() {
        if raw_b[i] == b'%' && i + 2 < raw_b.len() {
            if let Ok(hex_str) = std::str::from_utf8(&raw_b[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    bytes.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        bytes.push(raw_b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn build_test_tls_cert() -> (String, CertificateDer<'static>, PrivateKeyDer<'static>) {
    let mut params = CertificateParams::new(vec!["localhost".to_string()]).unwrap();
    params
        .distinguished_name
        .push(DnType::CommonName, "localhost");
    params.subject_alt_names.push(SanType::IpAddress(
        "127.0.0.1".parse().expect("loopback ip"),
    ));
    let key = KeyPair::generate().unwrap();
    let cert = params.self_signed(&key).unwrap();
    let ca_pem = cert.pem();
    let cert_der = cert.der().clone();
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
    (ca_pem, cert_der, key_der)
}

#[tokio::test]
async fn aurora_clone_verifies_sigv4_creates_cow_clone_polls_and_deletes_safely() {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let (ca_pem, cert_der, key_der) = build_test_tls_cert();
    let tls_cfg = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .expect("tls server config");
    let acceptor = TlsAcceptor::from(Arc::new(tls_cfg));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let endpoint_url = format!("https://127.0.0.1:{}/", addr.port());

    let creds = AwsAuroraCredentials {
        access_key_id: "AKIAEXAMPLERDSTEST".to_string(),
        secret_access_key: "secret-rds-test-key-value-1234567890".to_string(),
        session_token: Some("sts-session-token-oidc-999".to_string()),
    };

    type RecordedActions = Arc<Mutex<Vec<(String, BTreeMap<String, String>)>>>;
    let recorded_actions: RecordedActions = Arc::new(Mutex::new(Vec::new()));
    let describe_calls: Arc<Mutex<usize>> = Arc::new(Mutex::new(0));

    let srv_creds = creds.clone();
    let srv_endpoint = endpoint_url.clone();
    let srv_actions = Arc::clone(&recorded_actions);
    let srv_desc = Arc::clone(&describe_calls);

    let server_task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let acceptor = acceptor.clone();
            let creds = srv_creds.clone();
            let ep = srv_endpoint.clone();
            let actions = Arc::clone(&srv_actions);
            let desc = Arc::clone(&srv_desc);

            tokio::spawn(async move {
                let Ok(tls_stream) = acceptor.accept(stream).await else {
                    return;
                };
                let io = TokioIo::new(tls_stream);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let creds = creds.clone();
                    let ep = ep.clone();
                    let actions = Arc::clone(&actions);
                    let desc = Arc::clone(&desc);
                    async move {
                        let amz_date = req
                            .headers()
                            .get("x-amz-date")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        let auth_header = req
                            .headers()
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        let sec_tok = req
                            .headers()
                            .get("x-amz-security-token")
                            .and_then(|v| v.to_str().ok())
                            .map(|s| s.to_string());
                        let body_bytes = req.into_body().collect().await.unwrap().to_bytes();

                        // Recompute exact AWS SigV4 signature using timestamp from x-amz-date.
                        let parsed_dt = NaiveDateTime::parse_from_str(&amz_date, "%Y%m%dT%H%M%SZ")
                            .expect("valid x-amz-date");
                        let dt = Utc.from_utc_datetime(&parsed_dt);
                        let expected =
                            sign_aws_rds_sigv4(&ep, "us-east-1", &creds, &body_bytes, dt)
                                .expect("recompute sigv4");

                        if auth_header != expected.authorization
                            || sec_tok != creds.session_token
                        {
                            return Ok::<_, hyper::Error>(
                                Response::builder()
                                    .status(StatusCode::FORBIDDEN)
                                    .body(Full::new(Bytes::from(
                                        "<ErrorResponse><Error><Code>SignatureDoesNotMatch</Code><Message>bad sigv4</Message></Error></ErrorResponse>",
                                    )))
                                    .unwrap(),
                            );
                        }

                        let form = parse_form(&String::from_utf8_lossy(&body_bytes));
                        let action = form.get("Action").cloned().unwrap_or_default();
                        actions.lock().unwrap().push((action.clone(), form.clone()));

                        let xml = match action.as_str() {
                            "RestoreDBClusterToPointInTime" => {
                                let cid = form.get("DBClusterIdentifier").cloned().unwrap_or_default();
                                format!(
                                    "<RestoreDBClusterToPointInTimeResponse><RestoreDBClusterToPointInTimeResult><DBCluster>\
                                     <DBClusterIdentifier>{cid}</DBClusterIdentifier>\
                                     <DBClusterArn>arn:aws:rds:us-east-1:123456789012:cluster:{cid}</DBClusterArn>\
                                     <Engine>aurora-postgresql</Engine>\
                                     <Status>creating</Status>\
                                     <Endpoint>{cid}.cluster-xyz.us-east-1.rds.amazonaws.com</Endpoint>\
                                     <ReaderEndpoint>{cid}.cluster-ro-xyz.us-east-1.rds.amazonaws.com</ReaderEndpoint>\
                                     <Port>5432</Port>\
                                     </DBCluster></RestoreDBClusterToPointInTimeResult></RestoreDBClusterToPointInTimeResponse>"
                                )
                            }
                            "CreateDBInstance" => {
                                "<CreateDBInstanceResponse><CreateDBInstanceResult><DBInstance><DBInstanceStatus>creating</DBInstanceStatus></DBInstance></CreateDBInstanceResult></CreateDBInstanceResponse>".to_string()
                            }
                            "DescribeDBClusters" => {
                                let cid = form.get("DBClusterIdentifier").cloned().unwrap_or_default();
                                let mut n = desc.lock().unwrap();
                                *n += 1;
                                let status = if *n == 1 { "creating" } else { "available" };
                                format!(
                                    "<DescribeDBClustersResponse><DescribeDBClustersResult><DBClusters><DBCluster>\
                                     <DBClusterIdentifier>{cid}</DBClusterIdentifier>\
                                     <DBClusterArn>arn:aws:rds:us-east-1:123456789012:cluster:{cid}</DBClusterArn>\
                                     <Engine>aurora-postgresql</Engine>\
                                     <Status>{status}</Status>\
                                     <Endpoint>{cid}.cluster-xyz.us-east-1.rds.amazonaws.com</Endpoint>\
                                     <ReaderEndpoint>{cid}.cluster-ro-xyz.us-east-1.rds.amazonaws.com</ReaderEndpoint>\
                                     <Port>5432</Port>\
                                     <DBClusterMembers><DBClusterMember><DBInstanceIdentifier>{cid}-writer</DBInstanceIdentifier></DBClusterMember></DBClusterMembers>\
                                     </DBCluster></DBClusters></DescribeDBClustersResult></DescribeDBClustersResponse>"
                                )
                            }
                            "DeleteDBInstance" => {
                                "<DeleteDBInstanceResponse><DeleteDBInstanceResult/></DeleteDBInstanceResponse>".to_string()
                            }
                            "DeleteDBCluster" => {
                                "<DeleteDBClusterResponse><DeleteDBClusterResult/></DeleteDBClusterResponse>".to_string()
                            }
                            _ => "<Unknown/>".to_string(),
                        };

                        Ok(Response::builder()
                            .status(StatusCode::OK)
                            .body(Full::new(Bytes::from(xml)))
                            .unwrap())
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(io, svc)
                    .await;
            });
        }
    });

    let client = AuroraCloneClient::with_endpoint("us-east-1", &endpoint_url, creds)
        .unwrap()
        .with_root_certificate_pem(ca_pem.as_bytes())
        .unwrap()
        .with_poll_interval(Duration::from_millis(10));

    // 1. Safety guardrail: deleting a non-fork production cluster MUST fail locally with zero HTTP calls.
    let err = client
        .delete_clone("prod-billing-aurora")
        .await
        .expect_err("must refuse deleting prod cluster");
    match err {
        ForkError::AuroraApi { code, .. } => assert_eq!(code, "SafetyGuardrailBlocked"),
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(
        recorded_actions.lock().unwrap().is_empty(),
        "guardrail must block before any HTTP request"
    );
    assert!(ensure_aurora_fork_prefix("prod-aurora").is_err());
    assert_eq!(normalize_aurora_clone_id("PR_42").unwrap(), "makefast-fork-pr-42");

    // 2. Create Aurora CoW fast clone with Serverless v2 ACUs + wait until available.
    let handle = client
        .create_clone(&AuroraCloneRequest {
            source_cluster_id: "prod-billing-aurora".to_string(),
            fork_id: "pr-42".to_string(),
            instance_class: Some("db.serverless".to_string()),
            serverless_min_acu: Some(0.5),
            serverless_max_acu: Some(2.0),
            db_subnet_group_name: Some("aurora-private-subnets".to_string()),
            vpc_security_group_ids: vec!["sg-0123456789abcdef0".to_string()],
            kms_key_id: None,
            restore_to_time: None,
            wait_until_available: true,
            wait_timeout_secs: 10,
        })
        .await
        .expect("create Aurora clone");

    assert_eq!(handle.cluster_id, "makefast-fork-pr-42");
    assert_eq!(
        handle.writer_instance_id.as_deref(),
        Some("makefast-fork-pr-42-writer")
    );
    assert_eq!(handle.status, "available");
    assert_eq!(handle.port, 5432);
    assert!(handle.endpoint.contains("makefast-fork-pr-42"));

    // 3. Delete the clone safely (deletes writer instance first, then cluster).
    let del = client
        .delete_clone("makefast-fork-pr-42")
        .await
        .expect("delete clone");
    assert!(del.cluster_deleted);
    assert_eq!(del.deleted_instances, vec!["makefast-fork-pr-42-writer"]);

    // Verify exact AWS API parameters sent.
    let actions = recorded_actions.lock().unwrap();
    let (first_action, first_params) = &actions[0];
    assert_eq!(first_action, "RestoreDBClusterToPointInTime");
    assert_eq!(
        first_params.get("RestoreType").map(String::as_str),
        Some("copy-on-write")
    );
    assert_eq!(
        first_params.get("UseLatestRestorableTime").map(String::as_str),
        Some("true")
    );
    assert_eq!(
        first_params.get("DeletionProtection").map(String::as_str),
        Some("false")
    );
    assert_eq!(
        first_params.get("Tags.Tag.1.Value").map(String::as_str),
        Some("makefast-aurora-clone")
    );
    assert_eq!(
        first_params
            .get("ServerlessV2ScalingConfiguration.MinCapacity")
            .map(String::as_str),
        Some("0.5")
    );
    assert_eq!(
        first_params
            .get("ServerlessV2ScalingConfiguration.MaxCapacity")
            .map(String::as_str),
        Some("2")
    );

    server_task.abort();
}
