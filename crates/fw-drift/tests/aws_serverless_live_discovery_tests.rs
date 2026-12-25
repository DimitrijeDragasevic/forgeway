use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use fw_drift::{
    detect_drift_and_generate_imports, normalize_aws_resource_type, sign_aws_sigv4_headers,
    AwsCredentials, AwsLiveDiscoveryClient, CloudResourceSnapshot,
};
use fw_protocol::{CloudProvider, DriftKind};
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use rcgen::{generate_simple_self_signed, CertifiedKey};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;

struct TlsMockServer {
    addr: SocketAddr,
    cert_pem: Vec<u8>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: tokio::task::JoinHandle<()>,
}

impl TlsMockServer {
    async fn start<F, Fut>(handler: F) -> Self
    where
        F: Fn(Request<Incoming>, SocketAddr) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Response<Full<Bytes>>> + Send + 'static,
    {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let CertifiedKey { cert, key_pair } =
            generate_simple_self_signed(vec!["localhost".to_string(), "127.0.0.1".to_string()])
                .expect("self-signed cert");
        let cert_pem = cert.pem().into_bytes();
        let cert_der: CertificateDer<'static> = cert.der().clone();
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_pair.serialize_der()));

        let server_cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("TLS 1.3")
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .expect("server config");

        let acceptor = TlsAcceptor::from(Arc::new(server_cfg));
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local_addr");
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let handler = Arc::new(handler);

        let join_handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accepted = listener.accept() => {
                        let Ok((tcp, _)) = accepted else { continue };
                        let acceptor = acceptor.clone();
                        let handler = Arc::clone(&handler);
                        let srv_addr = addr;
                        tokio::spawn(async move {
                            let Ok(tls_stream) = acceptor.accept(tcp).await else { return };
                            let io = TokioIo::new(tls_stream);
                            let svc = service_fn(move |req: Request<Incoming>| {
                                let handler = Arc::clone(&handler);
                                async move { Ok::<_, Infallible>(handler(req, srv_addr).await) }
                            });
                            let _ = http1::Builder::new().serve_connection(io, svc).await;
                        });
                    }
                }
            }
        });

        Self {
            addr,
            cert_pem,
            shutdown_tx: Some(shutdown_tx),
            join_handle,
        }
    }

    async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let _ = self.join_handle.await;
    }
}

async fn collect_req(req: Request<Incoming>) -> (http::request::Parts, Vec<u8>) {
    let (parts, body) = req.into_parts();
    let bytes = body
        .collect()
        .await
        .map(|c| c.to_bytes().to_vec())
        .unwrap_or_default();
    (parts, bytes)
}

fn resp(status: StatusCode, content_type: &str, body: impl Into<Vec<u8>>) -> Response<Full<Bytes>> {
    let bytes = body.into();
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, bytes.len())
        .body(Full::new(Bytes::from(bytes)))
        .expect("response")
}

fn verify_sigv4(
    parts: &http::request::Parts,
    body: &[u8],
    srv_addr: SocketAddr,
    creds: &AwsCredentials,
    region: &str,
    service: &str,
    extra_headers: &BTreeMap<String, String>,
) -> bool {
    let auth = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let amz_date = parts
        .headers
        .get("x-amz-date")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let path = parts.uri.path();
    let full_uri = match parts.uri.query() {
        Some(q) if !q.is_empty() => format!("https://localhost:{}{path}?{q}", srv_addr.port()),
        _ => format!("https://localhost:{}{path}", srv_addr.port()),
    };
    let Ok(expected) = sign_aws_sigv4_headers(
        parts.method.as_str(),
        &full_uri,
        extra_headers,
        body,
        creds,
        region,
        service,
        amz_date,
    ) else {
        return false;
    };
    expected.get("authorization").map(String::as_str) == Some(auth)
}

#[test]
fn normalizes_aws_serverless_cfn_types_and_strips_read_only_import_attributes() {
    assert_eq!(
        normalize_aws_resource_type("AWS::IAM::OIDCProvider"),
        "aws_iam_openid_connect_provider"
    );
    assert_eq!(
        normalize_aws_resource_type("AWS::Lambda::Url"),
        "aws_lambda_function_url"
    );
    assert_eq!(
        normalize_aws_resource_type("AWS::CertificateManager::Certificate"),
        "aws_acm_certificate"
    );

    let snapshots = vec![
        CloudResourceSnapshot {
            resource_type: "aws_lambda_function".to_string(),
            resource_id: "reassistant-web".to_string(),
            suggested_name: Some("reassistant-web".to_string()),
            attributes: BTreeMap::from([
                ("function_name".to_string(), json!("reassistant-web")),
                ("memory_size".to_string(), json!(512)),
                (
                    "arn".to_string(),
                    json!("arn:aws:lambda:us-east-1:123:function:reassistant-web"),
                ),
                (
                    "function_arn".to_string(),
                    json!("arn:aws:lambda:us-east-1:123:function:reassistant-web"),
                ),
                ("creation_date".to_string(), json!("2026-01-01T00:00:00Z")),
                ("last_modified".to_string(), json!("2026-02-01T00:00:00Z")),
                ("etag".to_string(), json!("etag-123")),
                ("status".to_string(), json!("Active")),
            ]),
        },
        CloudResourceSnapshot {
            resource_type: "aws_ecr_repository".to_string(),
            resource_id: "reassistant-web".to_string(),
            suggested_name: Some("reassistant-web".to_string()),
            attributes: BTreeMap::from([
                ("name".to_string(), json!("reassistant-web")),
                ("image_tag_mutability".to_string(), json!("IMMUTABLE")),
                (
                    "repository_url".to_string(),
                    json!("123456789012.dkr.ecr.us-east-1.amazonaws.com/reassistant-web"),
                ),
                (
                    "arn".to_string(),
                    json!("arn:aws:ecr:us-east-1:123456789012:repository/reassistant-web"),
                ),
            ]),
        },
        CloudResourceSnapshot {
            resource_type: "aws_cloudfront_distribution".to_string(),
            resource_id: "E1234567890ABC".to_string(),
            suggested_name: Some("reassistant.ai".to_string()),
            attributes: BTreeMap::from([
                ("enabled".to_string(), json!(true)),
                ("price_class".to_string(), json!("PriceClass_100")),
                (
                    "domain_name".to_string(),
                    json!("d111111abcdef8.cloudfront.net"),
                ),
                ("hosted_zone_id".to_string(), json!("Z2FDTNDATAQYW2")),
                ("status".to_string(), json!("Deployed")),
            ]),
        },
    ];

    let report = detect_drift_and_generate_imports(CloudProvider::Aws, &snapshots, None)
        .expect("import codification succeeds");
    assert!(report.zero_diff_ready);
    assert_eq!(report.findings.len(), 3);

    let hcl = &report.generated_import_hcl;
    // Mutable arguments remain present
    assert!(hcl.contains(r#"function_name = "reassistant-web""#));
    assert!(hcl.contains("memory_size = 512"));
    assert!(hcl.contains(r#"image_tag_mutability = "IMMUTABLE""#));
    assert!(hcl.contains(r#"price_class = "PriceClass_100""#));

    // Computed/read-only AWS attributes MUST be stripped from generated resource stubs
    for forbidden in [
        "  arn =",
        "  function_arn =",
        "  creation_date =",
        "  last_modified =",
        "  etag =",
        "  repository_url =",
        "  domain_name =",
        "  hosted_zone_id =",
        "  status =",
    ] {
        assert!(
            !hcl.contains(forbidden),
            "read-only attribute `{forbidden}` leaked into generated import HCL:\n{hcl}"
        );
    }
}

#[tokio::test]
async fn aws_live_discovery_discovers_all_serverless_and_core_services_with_verified_sigv4() {
    let creds = AwsCredentials::new(
        "AKIA_SERVERLESS_TEST",
        "serverless-secret-key-9876543210",
        Some("sts-serverless-token".to_string()),
    );
    let creds_srv = creds.clone();

    let server = TlsMockServer::start(move |req, srv_addr| {
        let creds = creds_srv.clone();
        async move {
            let (parts, body) = collect_req(req).await;
            let path = parts.uri.path().to_string();
            let query = parts.uri.query().unwrap_or("").to_string();

            // 1. EC2
            if path.starts_with("/ec2") {
                if !verify_sigv4(&parts, &body, srv_addr, &creds, "eu-central-1", "ec2", &BTreeMap::new()) {
                    return resp(StatusCode::FORBIDDEN, "application/xml", b"bad sig".to_vec());
                }
                if query.contains("Action=DescribeVpcs") {
                    return resp(
                        StatusCode::OK,
                        "application/xml",
                        r#"<DescribeVpcsResponse><vpcSet><item><vpcId>vpc-srv1</vpcId><cidrBlock>10.0.0.0/16</cidrBlock></item></vpcSet></DescribeVpcsResponse>"#,
                    );
                }
                if query.contains("Action=DescribeInstances") {
                    return resp(
                        StatusCode::OK,
                        "application/xml",
                        r#"<DescribeInstancesResponse><reservationSet><item><instancesSet><item><instanceId>i-grav1</instanceId><instanceType>t4g.nano</instanceType></item></instancesSet></item></reservationSet></DescribeInstancesResponse>"#,
                    );
                }
            }

            // 2. S3
            if path.starts_with("/s3") {
                if !verify_sigv4(&parts, &body, srv_addr, &creds, "eu-central-1", "s3", &BTreeMap::new()) {
                    return resp(StatusCode::FORBIDDEN, "application/xml", b"bad sig".to_vec());
                }
                return resp(
                    StatusCode::OK,
                    "application/xml",
                    r#"<ListAllMyBucketsResult><Buckets><Bucket><Name>reassistant-assets</Name></Bucket></Buckets></ListAllMyBucketsResult>"#,
                );
            }

            // 3. Lambda Functions + Function URLs
            if path.starts_with("/lambda") {
                if !verify_sigv4(&parts, &body, srv_addr, &creds, "eu-central-1", "lambda", &BTreeMap::new()) {
                    return resp(StatusCode::FORBIDDEN, "application/json", b"{}".to_vec());
                }
                if path == "/lambda/2015-03-31/functions" {
                    return resp(
                        StatusCode::OK,
                        "application/json",
                        json!({
                            "Functions": [
                                {
                                    "FunctionName": "reassistant-web",
                                    "FunctionArn": "arn:aws:lambda:eu-central-1:123456789012:function:reassistant-web",
                                    "PackageType": "Image",
                                    "MemorySize": 512,
                                    "Timeout": 30,
                                    "Architectures": ["arm64"],
                                    "LastModified": "2026-12-01T10:00:00.000+0000"
                                },
                                {
                                    "FunctionName": "reassistant-cron",
                                    "FunctionArn": "arn:aws:lambda:eu-central-1:123456789012:function:reassistant-cron",
                                    "PackageType": "Zip",
                                    "Runtime": "nodejs22.x",
                                    "MemorySize": 256
                                }
                            ]
                        })
                        .to_string(),
                    );
                }
                if path == "/lambda/2021-10-31/functions/reassistant-web/url" {
                    return resp(
                        StatusCode::OK,
                        "application/json",
                        json!({
                            "FunctionUrl": "https://abc123.lambda-url.eu-central-1.on.aws/",
                            "FunctionArn": "arn:aws:lambda:eu-central-1:123456789012:function:reassistant-web",
                            "AuthType": "NONE",
                            "InvokeMode": "RESPONSE_STREAM"
                        })
                        .to_string(),
                    );
                }
                if path == "/lambda/2021-10-31/functions/reassistant-cron/url" {
                    return resp(
                        StatusCode::NOT_FOUND,
                        "application/json",
                        r#"{"Message":"Function URL not found"}"#,
                    );
                }
            }

            // 4. CloudFront (must be signed with us-east-1!)
            if path == "/cloudfront/2020-05-31/distribution" {
                if !verify_sigv4(&parts, &body, srv_addr, &creds, "us-east-1", "cloudfront", &BTreeMap::new()) {
                    return resp(StatusCode::FORBIDDEN, "application/xml", b"bad cf sig".to_vec());
                }
                return resp(
                    StatusCode::OK,
                    "application/xml",
                    r#"<DistributionList><IsTruncated>false</IsTruncated><Items><DistributionSummary><Id>E2REASSIST123</Id><ARN>arn:aws:cloudfront::123456789012:distribution/E2REASSIST123</ARN><Status>Deployed</Status><DomainName>d1234.cloudfront.net</DomainName><Aliases><Quantity>2</Quantity><Items><CNAME>reassistant.ai</CNAME><CNAME>www.reassistant.ai</CNAME></Items></Aliases><PriceClass>PriceClass_100</PriceClass><HttpVersion>http2and3</HttpVersion><Enabled>true</Enabled></DistributionSummary></Items></DistributionList>"#,
                );
            }

            // 5. ECR (POST JSON-RPC)
            if path.starts_with("/ecr") && parts.method == Method::POST {
                let mut extra = BTreeMap::new();
                extra.insert("content-type".to_string(), "application/x-amz-json-1.1".to_string());
                extra.insert(
                    "x-amz-target".to_string(),
                    "AmazonEC2ContainerRegistry_V20150921.DescribeRepositories".to_string(),
                );
                if !verify_sigv4(&parts, &body, srv_addr, &creds, "eu-central-1", "ecr", &extra) {
                    return resp(StatusCode::FORBIDDEN, "application/x-amz-json-1.1", b"{}".to_vec());
                }
                return resp(
                    StatusCode::OK,
                    "application/x-amz-json-1.1",
                    json!({
                        "repositories": [{
                            "repositoryName": "reassistant-web",
                            "repositoryArn": "arn:aws:ecr:eu-central-1:123456789012:repository/reassistant-web",
                            "repositoryUri": "123456789012.dkr.ecr.eu-central-1.amazonaws.com/reassistant-web",
                            "imageTagMutability": "IMMUTABLE"
                        }]
                    })
                    .to_string(),
                );
            }

            // 6. IAM Roles & OIDC Providers (must be signed with us-east-1!)
            if path.starts_with("/iam") {
                if !verify_sigv4(&parts, &body, srv_addr, &creds, "us-east-1", "iam", &BTreeMap::new()) {
                    return resp(StatusCode::FORBIDDEN, "application/xml", b"bad iam sig".to_vec());
                }
                if query.contains("Action=ListRoles") {
                    return resp(
                        StatusCode::OK,
                        "application/xml",
                        r#"<ListRolesResponse><ListRolesResult><IsTruncated>false</IsTruncated><Roles><member><RoleName>reassistant-gh-oidc-deploy</RoleName><Path>/</Path><Arn>arn:aws:iam::123456789012:role/reassistant-gh-oidc-deploy</Arn><CreateDate>2026-05-01T00:00:00Z</CreateDate></member></Roles></ListRolesResult></ListRolesResponse>"#,
                    );
                }
                if query.contains("Action=ListOpenIDConnectProviders") {
                    return resp(
                        StatusCode::OK,
                        "application/xml",
                        r#"<ListOpenIDConnectProvidersResponse><ListOpenIDConnectProvidersResult><OpenIDConnectProviderList><member><Arn>arn:aws:iam::123456789012:oidc-provider/token.actions.githubusercontent.com</Arn></member></OpenIDConnectProviderList></ListOpenIDConnectProvidersResult></ListOpenIDConnectProvidersResponse>"#,
                    );
                }
            }

            // 7. CloudFormation Stacks
            if path.starts_with("/cfn") {
                if !verify_sigv4(&parts, &body, srv_addr, &creds, "eu-central-1", "cloudformation", &BTreeMap::new()) {
                    return resp(StatusCode::FORBIDDEN, "application/xml", b"bad cfn sig".to_vec());
                }
                return resp(
                    StatusCode::OK,
                    "application/xml",
                    r#"<DescribeStacksResponse><DescribeStacksResult><Stacks><member><StackName>reassistant-serverless</StackName><StackId>arn:aws:cloudformation:eu-central-1:123456789012:stack/reassistant-serverless/uuid</StackId><StackStatus>CREATE_COMPLETE</StackStatus><CreationTime>2026-05-01T00:00:00Z</CreationTime></member><member><StackName>deleted-old</StackName><StackStatus>DELETE_COMPLETE</StackStatus></member></Stacks></DescribeStacksResult></DescribeStacksResponse>"#,
                );
            }

            // 8. ACM Certificates (POST JSON-RPC, signed us-east-1!)
            if path.starts_with("/acm") && parts.method == Method::POST {
                let mut extra = BTreeMap::new();
                extra.insert("content-type".to_string(), "application/x-amz-json-1.1".to_string());
                extra.insert(
                    "x-amz-target".to_string(),
                    "CertificateManager.ListCertificates".to_string(),
                );
                if !verify_sigv4(&parts, &body, srv_addr, &creds, "us-east-1", "acm", &extra) {
                    return resp(StatusCode::FORBIDDEN, "application/x-amz-json-1.1", b"{}".to_vec());
                }
                return resp(
                    StatusCode::OK,
                    "application/x-amz-json-1.1",
                    json!({
                        "CertificateSummaryList": [{
                            "CertificateArn": "arn:aws:acm:us-east-1:123456789012:certificate/cert-1",
                            "DomainName": "reassistant.ai",
                            "Status": "ISSUED",
                            "KeyAlgorithm": "RSA-2048"
                        }]
                    })
                    .to_string(),
                );
            }

            // 9. SQS Queues
            if path.starts_with("/sqs") {
                if !verify_sigv4(&parts, &body, srv_addr, &creds, "eu-central-1", "sqs", &BTreeMap::new()) {
                    return resp(StatusCode::FORBIDDEN, "application/xml", b"bad sqs sig".to_vec());
                }
                return resp(
                    StatusCode::OK,
                    "application/xml",
                    r#"<ListQueuesResponse><ListQueuesResult><QueueUrl>https://sqs.eu-central-1.amazonaws.com/123456789012/reassistant-jobs</QueueUrl></ListQueuesResult></ListQueuesResponse>"#,
                );
            }

            resp(StatusCode::NOT_FOUND, "application/json", b"{}".to_vec())
        }
    })
    .await;

    let base = format!("https://localhost:{}", server.addr.port());
    let client = AwsLiveDiscoveryClient::new(creds, "eu-central-1")
        .with_endpoints(format!("{base}/ec2"), format!("{base}/s3"))
        .with_serverless_endpoints(
            format!("{base}/lambda"),
            format!("{base}/cloudfront"),
            format!("{base}/ecr"),
            format!("{base}/iam"),
            format!("{base}/cfn"),
            format!("{base}/acm"),
            format!("{base}/sqs"),
        )
        .with_root_certificate_pem(&server.cert_pem)
        .expect("trust TLS cert");

    let snaps = client
        .discover_all()
        .await
        .expect("discover all AWS services");

    let types: Vec<&str> = snaps.iter().map(|s| s.resource_type.as_str()).collect();
    for expected in [
        "aws_vpc",
        "aws_instance",
        "aws_s3_bucket",
        "aws_lambda_function",
        "aws_lambda_function_url",
        "aws_cloudfront_distribution",
        "aws_ecr_repository",
        "aws_iam_role",
        "aws_iam_openid_connect_provider",
        "aws_cloudformation_stack",
        "aws_acm_certificate",
        "aws_sqs_queue",
    ] {
        assert!(
            types.contains(&expected),
            "missing expected discovered resource type `{expected}` in {types:?}"
        );
    }
    // 1 VPC + 1 EC2 + 1 S3 + 2 Lambda + 1 Lambda URL + 1 CloudFront + 1 ECR + 1 IAM Role + 1 OIDC + 1 CFN (skips DELETE_COMPLETE) + 1 ACM + 1 SQS = 13
    assert_eq!(snaps.len(), 13, "unexpected snapshots: {snaps:?}");

    // Feed directly into drift + HCL import codifier and verify clean read-only attribute stripping
    let drift = detect_drift_and_generate_imports(CloudProvider::Aws, &snaps, None)
        .expect("drift and import codification");
    assert!(drift.zero_diff_ready);
    assert_eq!(drift.findings.len(), 13);
    assert!(drift
        .findings
        .iter()
        .all(|f| f.kind == DriftKind::UnmanagedInCloud));
    assert!(drift
        .generated_import_hcl
        .contains("to = aws_lambda_function_url.reassistant_web_url"));
    assert!(drift
        .generated_import_hcl
        .contains("to = aws_iam_openid_connect_provider.token_actions_githubusercontent_com"));
    assert!(!drift.generated_import_hcl.contains("  repository_url ="));
    assert!(!drift.generated_import_hcl.contains("  function_arn ="));

    server.shutdown().await;
}

#[tokio::test]
async fn aws_live_discovery_skips_403_optional_services_but_fails_closed_when_all_fail() {
    let creds = AwsCredentials::new("AKIA_SCOPED", "secret-scoped", None);

    // Partial access server: S3 succeeds, all optional endpoints return 403 AccessDenied
    let partial_srv = TlsMockServer::start(|req, _| async move {
        let (parts, _) = collect_req(req).await;
        if parts.uri.path().starts_with("/s3") {
            return resp(
                StatusCode::OK,
                "application/xml",
                r#"<ListAllMyBucketsResult><Buckets><Bucket><Name>scoped-bucket</Name></Bucket></Buckets></ListAllMyBucketsResult>"#,
            );
        }
        resp(StatusCode::FORBIDDEN, "application/xml", b"<Error><Code>AccessDenied</Code></Error>".to_vec())
    })
    .await;

    let partial_base = format!("https://localhost:{}", partial_srv.addr.port());
    let partial_client = AwsLiveDiscoveryClient::new(creds.clone(), "us-east-1")
        .with_endpoints(format!("{partial_base}/ec2"), format!("{partial_base}/s3"))
        .with_serverless_endpoints(
            format!("{partial_base}/lambda"),
            format!("{partial_base}/cf"),
            format!("{partial_base}/ecr"),
            format!("{partial_base}/iam"),
            format!("{partial_base}/cfn"),
            format!("{partial_base}/acm"),
            format!("{partial_base}/sqs"),
        )
        .with_root_certificate_pem(&partial_srv.cert_pem)
        .unwrap();

    let partial_snaps = partial_client
        .discover_all()
        .await
        .expect("partial 403 on optional endpoints must still return discovered resources");
    assert_eq!(partial_snaps.len(), 1);
    assert_eq!(partial_snaps[0].resource_type, "aws_s3_bucket");
    assert_eq!(partial_snaps[0].resource_id, "scoped-bucket");
    partial_srv.shutdown().await;

    // Total failure server: EVERY endpoint returns 403 -> MUST fail closed!
    let all_fail_srv = TlsMockServer::start(|_req, _| async move {
        resp(
            StatusCode::FORBIDDEN,
            "application/xml",
            b"<Error><Code>InvalidClientTokenId</Code></Error>".to_vec(),
        )
    })
    .await;

    let fail_base = format!("https://localhost:{}", all_fail_srv.addr.port());
    let fail_client = AwsLiveDiscoveryClient::new(creds, "us-east-1")
        .with_endpoints(format!("{fail_base}/ec2"), format!("{fail_base}/s3"))
        .with_serverless_endpoints(
            format!("{fail_base}/lambda"),
            format!("{fail_base}/cf"),
            format!("{fail_base}/ecr"),
            format!("{fail_base}/iam"),
            format!("{fail_base}/cfn"),
            format!("{fail_base}/acm"),
            format!("{fail_base}/sqs"),
        )
        .with_root_certificate_pem(&all_fail_srv.cert_pem)
        .unwrap();

    let err = fail_client
        .discover_all()
        .await
        .expect_err("when ALL discovery calls fail, client MUST fail closed");
    assert!(err.to_string().contains("HTTP 403"), "got: {err}");
    all_fail_srv.shutdown().await;
}
