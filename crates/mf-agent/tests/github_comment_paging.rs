//! `HttpsGitHubForgeAdapter::upsert_pr_proof_comment` against a local HTTP server that pages
//! its comments 30 at a time, as GitHub does when a request names no page size.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{header, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_agent::HttpsGitHubForgeAdapter;
use mf_forge_mcp::{ForgeAdapter, PROOF_COMMENT_MARKER};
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
