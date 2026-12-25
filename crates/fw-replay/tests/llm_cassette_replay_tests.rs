//! E2E tests for canonical JSON LLM cassette matching and SSE streaming replay
//! in `fw-replay`'s network-sealed egress stub server.

use std::collections::BTreeMap;
use std::net::SocketAddr;

use bytes::Bytes;
use fw_protocol::OutboundCall;
use fw_replay::{canonical_json_sha256, start_egress_stub_server_with_options, EgressStubOptions};
use http::{Method, Request};
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;

async fn post_stub(
    addr: SocketAddr,
    path: &str,
    target_origin: &str,
    body: &str,
) -> (u16, BTreeMap<String, String>, String) {
    let stream = TcpStream::connect(addr).await.expect("connect stub");
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("http1 handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let req = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header("host", addr.to_string())
        .header("x-forgeway-target-origin", target_origin)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(body.as_bytes().to_vec())))
        .expect("build request");

    let resp = sender.send_request(req).await.expect("send request");
    let status = resp.status().as_u16();
    let mut headers = BTreeMap::new();
    for (k, v) in resp.headers() {
        if let Ok(s) = v.to_str() {
            headers.insert(k.as_str().to_ascii_lowercase(), s.to_string());
        }
    }
    let collected = resp.into_body().collect().await.expect("read body");
    let text = String::from_utf8(collected.to_bytes().to_vec()).expect("utf8 body");
    (status, headers, text)
}

#[tokio::test]
async fn canonical_json_cassette_matches_volatile_fields_replays_sse_and_blocks_unknown_prompts() {
    let recorded_req = br#"{
        "model": "gpt-4o-mini",
        "stream": true,
        "timestamp": "2026-01-01T00:00:00Z",
        "request_id": "req-old-111",
        "messages": [{"role": "user", "content": "check order 42"}]
    }"#;
    let canon_sha = canonical_json_sha256(recorded_req).expect("canonical sha");

    let mut headers = BTreeMap::new();
    headers.insert("content-type".to_string(), "text/event-stream".to_string());

    let stub = OutboundCall {
        target_origin: "https://api.openai.com".to_string(),
        method: "POST".to_string(),
        path_and_query: "/v1/chat/completions".to_string(),
        request_body_sha256: canon_sha,
        status: 200,
        response_headers: headers,
        response_body_utf8:
            "data: {\"choices\":[{\"delta\":{\"content\":\"Order 42 shipped.\"}}]}\n\ndata: [DONE]"
                .to_string(),
    };

    let server = start_egress_stub_server_with_options(
        "127.0.0.1:0".parse().expect("bind addr"),
        vec![stub],
        EgressStubOptions {
            canonical_json_matching: true,
        },
    )
    .await
    .expect("start cassette stub server");

    // 1. Reordered keys + different volatile fields (`timestamp`, `request_id`, `trace_id`) match!
    let replay_req = r#"{
        "messages": [{"content": "check order 42", "role": "user"}],
        "stream": true,
        "model": "gpt-4o-mini",
        "timestamp": "2026-12-19T01:00:00Z",
        "request_id": "req-new-999",
        "trace_id": "tr-xyz"
    }"#;
    let (status, resp_headers, body) = post_stub(
        server.local_addr(),
        "/v1/chat/completions",
        "https://api.openai.com",
        replay_req,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        resp_headers.get("content-type").map(String::as_str),
        Some("text/event-stream")
    );
    assert_eq!(
        resp_headers.get("cache-control").map(String::as_str),
        Some("no-cache")
    );
    assert!(body.contains("Order 42 shipped."));
    assert!(
        body.ends_with("\n\n"),
        "SSE frame delimiter must be preserved"
    );
    assert_eq!(server.matched_calls(), 1);

    // 2. Different prompt content MUST fail closed with HTTP 599!
    let unknown_req = r#"{
        "model": "gpt-4o-mini",
        "stream": true,
        "messages": [{"role": "user", "content": "delete all rows"}]
    }"#;
    let (blocked_status, _, _) = post_stub(
        server.local_addr(),
        "/v1/chat/completions",
        "https://api.openai.com",
        unknown_req,
    )
    .await;
    assert_eq!(blocked_status, 599);
    assert_eq!(server.unmatched_blocked_calls(), 1);

    server.shutdown();
}
