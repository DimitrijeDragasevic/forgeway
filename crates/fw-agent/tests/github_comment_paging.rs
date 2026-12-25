//! `HttpsGitHubForgeAdapter::upsert_pr_proof_comment` against a local HTTP server that pages
//! its comments 30 at a time, as GitHub does when a request names no page size.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use fw_agent::HttpsGitHubForgeAdapter;
use fw_forge_mcp::{ForgeAdapter, PROOF_COMMENT_MARKER};
use http::{header, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use tokio::net::TcpListener;

#[derive(Default)]
struct Comments {
    comments: Vec<(u64, String)>,
    requested_pages: Vec<usize>,
    posts: usize,
    patches: Vec<u64>,
}

async fn spawn_server(state: Arc<Mutex<Comments>>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                continue;
            };
            let state = Arc::clone(&state);
            tokio::spawn(async move {
                let svc = service_fn(move |req: Request<Incoming>| {
                    let state = Arc::clone(&state);
                    async move {
                        let method = req.method().clone();
                        let pq = req.uri().path_and_query().unwrap().as_str().to_string();
                        let body = req.into_body().collect().await.unwrap().to_bytes();
                        let (status, json) = handle(&state, method.as_str(), &pq, &body);
                        Ok::<_, Infallible>(
                            Response::builder()
                                .status(status)
                                .header(header::CONTENT_TYPE, "application/json")
                                .body(Full::new(Bytes::from(json.to_string())))
                                .unwrap(),
                        )
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });
    addr
}

fn handle(state: &Mutex<Comments>, method: &str, pq: &str, body: &[u8]) -> (StatusCode, Value) {
    let mut st = state.lock().unwrap();
    let (path, query) = pq.split_once('?').unwrap_or((pq, ""));
    match (method, path) {
        ("GET", "/repos/acme/checkout/issues/7/comments") => {
            let page: usize = query
                .strip_prefix("page=")
                .map(|p| p.parse().unwrap())
                .unwrap_or(1);
            st.requested_pages.push(page);
            let items: Vec<Value> = st
                .comments
                .iter()
                .skip((page - 1) * 30)
                .take(30)
                .map(|(id, b)| json!({ "id": id, "body": b }))
                .collect();
            (StatusCode::OK, Value::Array(items))
        }
        ("POST", "/repos/acme/checkout/issues/7/comments") => {
            let payload: Value = serde_json::from_slice(body).unwrap();
            st.posts += 1;
            let id = 9000 + st.posts as u64;
            st.comments
                .push((id, payload["body"].as_str().unwrap().to_string()));
            (StatusCode::CREATED, json!({ "id": id }))
        }
        ("PATCH", p) if p.starts_with("/repos/acme/checkout/issues/comments/") => {
            let id: u64 = p.rsplit('/').next().unwrap().parse().unwrap();
            let payload: Value = serde_json::from_slice(body).unwrap();
            st.patches.push(id);
            for (cid, b) in st.comments.iter_mut() {
                if *cid == id {
                    *b = payload["body"].as_str().unwrap().to_string();
                }
            }
            (StatusCode::OK, json!({ "id": id }))
        }
        _ => (StatusCode::NOT_FOUND, json!({ "message": "Not Found" })),
    }
}

#[tokio::test]
async fn proof_comment_beyond_the_first_page_is_updated_not_duplicated() {
    // 40 human comments, one of which quotes the marker mid-body; no proof comment yet.
    let mut comments: Vec<(u64, String)> =
        (1..=40).map(|i| (i, format!("review note {i}"))).collect();
    comments[3].1 = format!("> as the bot said {PROOF_COMMENT_MARKER}\nthanks");
    let state = Arc::new(Mutex::new(Comments {
        comments,
        ..Default::default()
    }));
    let addr = spawn_server(Arc::clone(&state)).await;
    let gh =
        HttpsGitHubForgeAdapter::new(format!("http://{addr}"), "ghs_paging", "agent-test").unwrap();

    let first = gh
        .upsert_pr_proof_comment(
            "acme/checkout",
            7,
            &format!("{PROOF_COMMENT_MARKER}\nproof v1"),
        )
        .await
        .unwrap();
    assert!(first.created, "a quoted marker is not the proof comment");
    assert_eq!(state.lock().unwrap().requested_pages, vec![1, 2]);

    // The new comment is the 41st, on page 2. A re-run must find it there and update it.
    let second = gh
        .upsert_pr_proof_comment(
            "acme/checkout",
            7,
            &format!("{PROOF_COMMENT_MARKER}\nproof v2"),
        )
        .await
        .unwrap();
    assert!(!second.created);
    assert_eq!(second.comment_id, first.comment_id);
    let st = state.lock().unwrap();
    assert_eq!(st.posts, 1);
    assert_eq!(st.patches, vec![first.comment_id]);
    assert_eq!(st.comments.len(), 41);
    assert_eq!(
        st.comments[40].1,
        format!("{PROOF_COMMENT_MARKER}\nproof v2")
    );
    assert!(st.comments[3].1.starts_with("> as the bot said"));
}

#[tokio::test]
async fn proof_comment_omitting_marker_prepends_marker_and_updates_beyond_first_page() {
    let comments: Vec<(u64, String)> = (1..=40).map(|i| (i, format!("human review {i}"))).collect();
    let state = Arc::new(Mutex::new(Comments {
        comments,
        ..Default::default()
    }));
    let addr = spawn_server(Arc::clone(&state)).await;
    let gh =
        HttpsGitHubForgeAdapter::new(format!("http://{addr}"), "ghs_marker_rule", "agent-test")
            .unwrap();

    // Caller omits PROOF_COMMENT_MARKER: adapter must prepend it on create (comment #41 on page 2).
    let first = gh
        .upsert_pr_proof_comment("acme/checkout", 7, "proof v1 without marker")
        .await
        .unwrap();
    assert!(first.created);
    assert_eq!(
        state.lock().unwrap().comments[40].1,
        format!("{PROOF_COMMENT_MARKER}\nproof v1 without marker")
    );

    // Caller omits PROOF_COMMENT_MARKER again: adapter must find comment #41 on page 2 and PATCH it.
    let second = gh
        .upsert_pr_proof_comment("acme/checkout", 7, "proof v2 without marker")
        .await
        .unwrap();
    assert!(!second.created);
    assert!(second.updated());
    assert_eq!(second.comment_id, first.comment_id);

    let st = state.lock().unwrap();
    assert_eq!(st.posts, 1);
    assert_eq!(st.patches, vec![first.comment_id]);
    assert_eq!(st.comments.len(), 41);
    assert_eq!(
        st.comments[40].1,
        format!("{PROOF_COMMENT_MARKER}\nproof v2 without marker")
    );
}

#[tokio::test]
async fn https_github_adapter_redacts_token_in_debug_4xx_5xx_2xx_json_and_caps_response_bytes() {
    const TOKEN: &str = "ghs_superSecretAgentToken0123456789";

    let mode = Arc::new(Mutex::new("401"));
    let mode_srv = Arc::clone(&mode);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let mode_srv = Arc::clone(&mode_srv);
            tokio::spawn(async move {
                let svc = service_fn(move |req: Request<Incoming>| {
                    let mode_srv = Arc::clone(&mode_srv);
                    async move {
                        let auth = req
                            .headers()
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        let cur = *mode_srv.lock().unwrap();
                        let resp = match cur {
                            "401" => Response::builder()
                                .status(StatusCode::UNAUTHORIZED)
                                .header(header::CONTENT_TYPE, "application/json")
                                .body(Full::new(Bytes::from(
                                    json!({ "message": format!("bad credentials: {auth}") })
                                        .to_string(),
                                )))
                                .unwrap(),
                            "502" => Response::builder()
                                .status(StatusCode::BAD_GATEWAY)
                                .header(header::CONTENT_TYPE, "text/plain")
                                .body(Full::new(Bytes::from(format!(
                                    "upstream gateway rejected {auth}"
                                ))))
                                .unwrap(),
                            "200_wrong_number" => Response::builder()
                                .status(StatusCode::OK)
                                .header(header::CONTENT_TYPE, "application/json")
                                .body(Full::new(Bytes::from(
                                    json!({ "number": auth }).to_string(),
                                )))
                                .unwrap(),
                            "200_wrong_comment_id" => Response::builder()
                                .status(StatusCode::OK)
                                .header(header::CONTENT_TYPE, "application/json")
                                .body(Full::new(Bytes::from(json!([{ "id": auth }]).to_string())))
                                .unwrap(),
                            "200_malformed" => Response::builder()
                                .status(StatusCode::OK)
                                .header(header::CONTENT_TYPE, "application/json")
                                .body(Full::new(Bytes::from(format!("{{\"number\": \"{auth}"))))
                                .unwrap(),
                            "oversized" => Response::builder()
                                .status(StatusCode::OK)
                                .header(header::CONTENT_TYPE, "application/json")
                                .body(Full::new(Bytes::from(vec![
                                    b' ';
                                    fw_forge_mcp::MAX_FORGE_RESPONSE_BYTES
                                        + 1024
                                ])))
                                .unwrap(),
                            _ => unreachable!(),
                        };
                        Ok::<_, Infallible>(resp)
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });

    let gh = HttpsGitHubForgeAdapter::new(format!("http://{addr}"), TOKEN, "agent-test").unwrap();
    let dbg = format!("{gh:?}");
    assert!(dbg.contains("[REDACTED]"), "{dbg}");
    assert!(!dbg.contains(TOKEN), "{dbg}");

    // 4xx redaction
    let err_401 = gh
        .upsert_pr_proof_comment("acme/checkout", 7, "proof")
        .await
        .unwrap_err();
    let shown_401 = format!("{err_401} {err_401:?}");
    assert!(shown_401.contains("HTTP 401"), "{shown_401}");
    assert!(shown_401.contains("Bearer [REDACTED]"), "{shown_401}");
    assert!(!shown_401.contains(TOKEN), "{shown_401}");

    // 5xx redaction
    *mode.lock().unwrap() = "502";
    let err_502 = gh
        .open_pull_request("acme/checkout", "fix/a", "main", "t", "b")
        .await
        .unwrap_err();
    let shown_502 = format!("{err_502} {err_502:?}");
    assert!(shown_502.contains("HTTP 502"), "{shown_502}");
    assert!(shown_502.contains("Bearer [REDACTED]"), "{shown_502}");
    assert!(!shown_502.contains(TOKEN), "{shown_502}");

    // 200 OK wrong-typed JSON `{"number": "Bearer ..."}` + `[{"id": "Bearer ..."}]` + malformed JSON
    for case in ["200_wrong_number", "200_wrong_comment_id", "200_malformed"] {
        *mode.lock().unwrap() = case;
        let err_comment = gh
            .upsert_pr_proof_comment("acme/checkout", 7, "proof")
            .await
            .unwrap_err();
        let shown_comment = format!("{err_comment} {err_comment:?}");
        assert!(
            !shown_comment.contains(TOKEN),
            "case {case} leaked token: {shown_comment}"
        );

        let err_pr = gh
            .open_pull_request("acme/checkout", "fix/a", "main", "t", "b")
            .await
            .unwrap_err();
        let shown_pr = format!("{err_pr} {err_pr:?}");
        assert!(
            !shown_pr.contains(TOKEN),
            "case {case} leaked token: {shown_pr}"
        );
    }

    // Oversized response body cap (Content-Length check)
    *mode.lock().unwrap() = "oversized";
    let err_oversized = gh
        .upsert_pr_proof_comment("acme/checkout", 7, "proof")
        .await
        .unwrap_err();
    let shown_oversized = format!("{err_oversized} {err_oversized:?}");
    assert!(shown_oversized.contains("exceeded"), "{shown_oversized}");
    assert!(!shown_oversized.contains(TOKEN), "{shown_oversized}");

    // Transport `.send().await` failure when URL/repo contains token must also redact TOKEN
    let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_addr = closed_listener.local_addr().unwrap();
    drop(closed_listener);
    let gh_closed =
        HttpsGitHubForgeAdapter::new(format!("http://{closed_addr}/{TOKEN}"), TOKEN, "agent-test")
            .unwrap();
    let err_transport = gh_closed
        .upsert_pr_proof_comment("acme/checkout", 7, "proof")
        .await
        .unwrap_err();
    let shown_transport = format!("{err_transport} {err_transport:?}");
    assert!(!shown_transport.contains(TOKEN), "{shown_transport}");
}

#[tokio::test]
async fn https_github_adapter_rejects_schemeless_api_base_url_without_connecting() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let connections = Arc::new(AtomicUsize::new(0));
    let conn_clone = Arc::clone(&connections);
    tokio::spawn(async move {
        while listener.accept().await.is_ok() {
            conn_clone.fetch_add(1, Ordering::SeqCst);
        }
    });

    let schemeless_loopback = addr.to_string();
    for bad_url in [
        schemeless_loopback.as_str(),
        "127.0.0.1:8080",
        "github.corp.example/api/v3",
    ] {
        let err = HttpsGitHubForgeAdapter::new(bad_url, "ghs_no_cleartext_leak", "agent-test")
            .expect_err("schemeless api_base_url must be rejected");
        let shown = format!("{err} {err:?}");
        assert!(!shown.contains("ghs_no_cleartext_leak"), "{shown}");
    }

    tokio::task::yield_now().await;
    assert_eq!(connections.load(Ordering::SeqCst), 0);
}
