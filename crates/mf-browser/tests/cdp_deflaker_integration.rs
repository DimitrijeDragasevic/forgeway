//! End-to-end integration tests against a mock Chrome DevTools Protocol (CDP)
//! WebSocket server on `127.0.0.1:0` verifying:
//! - Non-deadlocking `Fetch.requestPaused` handling *while* `Page.navigate` is in flight,
//! - Immediate `204` auto-fulfillment of `/favicon.ico`,
//! - Recorded stub fulfillment and `BlockedByClient` rejection of external trackers,
//! - Deterministic `HeadlessExperimental.beginFrame` progression with anchored `frameTimeTicks`,
//! - `0 px` `DeterministicPass`, `TrueCandidateRegression`, and `PreExistingBaseFlake` quarantine.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use mf_browser::{
    encode_rgba_to_png, prove_routes_over_ws, BrowserError, CdpClient, OrderedNetworkReplayer,
    RecordedNetworkEntry,
};
use mf_protocol::{BrowserPolicyConfig, FlakeVerdict};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

#[derive(Debug, Clone)]
struct MockRouteBehavior {
    dom_html: String,
    png_bytes: Vec<u8>,
    paused_urls_during_navigate: Vec<String>,
    emit_console_error: Option<String>,
    emit_runtime_exception: Option<String>,
}

#[derive(Debug, Default)]
struct RecordedServerObservations {
    methods_seen: Vec<String>,
    begin_frame_ticks: Vec<f64>,
    fulfilled_requests: Vec<(String, u16, String)>,
    continued_requests: Vec<String>,
    failed_requests: Vec<(String, String)>,
    preload_scripts: Vec<String>,
}

async fn spawn_mock_cdp_server(
    routes_by_path: BTreeMap<String, MockRouteBehavior>,
) -> (
    String,
    Arc<Mutex<RecordedServerObservations>>,
    JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock CDP server on 127.0.0.1:0");
    let addr = listener.local_addr().expect("local_addr");
    let ws_url = format!("ws://{addr}/devtools/page/mock-target-1");
    let observations = Arc::new(Mutex::new(RecordedServerObservations::default()));
    let obs_clone = Arc::clone(&observations);

    let handle = tokio::spawn(async move {
        let Ok((tcp_stream, _)) = listener.accept().await else {
            return;
        };
        let ws_stream = tokio_tungstenite::accept_async(tcp_stream)
            .await
            .expect("websocket handshake");
        let (mut sink, mut stream) = ws_stream.split();

        let mut active_route = "/".to_string();

        while let Some(Ok(frame)) = stream.next().await {
            let Message::Text(raw_text) = frame else {
                continue;
            };
            let msg: Value = serde_json::from_str(&raw_text).expect("valid JSON-RPC from client");
            let id = msg.get("id").and_then(Value::as_u64).expect("command id");
            let method = msg
                .get("method")
                .and_then(Value::as_str)
                .expect("command method")
                .to_string();
            let params = msg.get("params").cloned().unwrap_or(Value::Null);

            obs_clone.lock().unwrap().methods_seen.push(method.clone());

            match method.as_str() {
                "Page.enable"
                | "Runtime.enable"
                | "Emulation.setDeviceMetricsOverride"
                | "Fetch.enable" => {
                    let reply = json!({ "id": id, "result": {} });
                    sink.send(Message::Text(reply.to_string().into()))
                        .await
                        .unwrap();
                }
                "Page.addScriptToEvaluateOnNewDocument" => {
                    let src = params
                        .get("source")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    obs_clone.lock().unwrap().preload_scripts.push(src);
                    let reply = json!({ "id": id, "result": { "identifier": "1" } });
                    sink.send(Message::Text(reply.to_string().into()))
                        .await
                        .unwrap();
                }
                "Page.navigate" => {
                    let nav_url = params
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or("http://127.0.0.1:3000/");
                    active_route = extract_route_path(nav_url);
                    let route_cfg = routes_by_path
                        .get(&active_route)
                        .cloned()
                        .expect("configured mock route");

                    // CRITICAL NON-DEADLOCK PROOF:
                    // Emit `Fetch.requestPaused` events *before* replying to `Page.navigate`
                    // and REQUIRE the client to respond to every paused request while
                    // `Page.navigate` is still in flight!
                    let mut remaining_req_ids = Vec::new();
                    for (idx, req_url) in route_cfg.paused_urls_during_navigate.iter().enumerate() {
                        let req_id = format!("paused-{active_route}-{idx}");
                        remaining_req_ids.push((req_id.clone(), req_url.clone()));
                        let event = json!({
                            "method": "Fetch.requestPaused",
                            "params": {
                                "requestId": req_id,
                                "request": {
                                    "url": req_url,
                                    "method": "GET"
                                }
                            }
                        });
                        sink.send(Message::Text(event.to_string().into()))
                            .await
                            .unwrap();
                    }

                    let mut resolved_count = 0usize;
                    while resolved_count < remaining_req_ids.len() {
                        let Some(Ok(Message::Text(sub_raw))) = stream.next().await else {
                            panic!("stream closed while waiting for in-flight Fetch.* resolution");
                        };
                        let sub_msg: Value = serde_json::from_str(&sub_raw).unwrap();
                        let sub_id = sub_msg.get("id").and_then(Value::as_u64).unwrap();
                        let sub_method = sub_msg.get("method").and_then(Value::as_str).unwrap();
                        let sub_params = sub_msg.get("params").cloned().unwrap_or(Value::Null);
                        let req_id = sub_params
                            .get("requestId")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();

                        {
                            let mut guard = obs_clone.lock().unwrap();
                            guard.methods_seen.push(sub_method.to_string());
                            match sub_method {
                                "Fetch.fulfillRequest" => {
                                    let code = sub_params
                                        .get("responseCode")
                                        .and_then(Value::as_u64)
                                        .unwrap_or(0)
                                        as u16;
                                    let body = sub_params
                                        .get("body")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string();
                                    guard.fulfilled_requests.push((req_id, code, body));
                                }
                                "Fetch.continueRequest" => {
                                    guard.continued_requests.push(req_id);
                                }
                                "Fetch.failRequest" => {
                                    let reason = sub_params
                                        .get("errorReason")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string();
                                    guard.failed_requests.push((req_id, reason));
                                }
                                other => panic!("unexpected command during navigate: {other}"),
                            }
                        }

                        // Acknowledge the Fetch.* command just like real Chromium.
                        let sub_ack = json!({ "id": sub_id, "result": {} });
                        sink.send(Message::Text(sub_ack.to_string().into()))
                            .await
                            .unwrap();
                        resolved_count += 1;
                    }

                    if let Some(err_msg) = &route_cfg.emit_console_error {
                        let console_ev = json!({
                            "method": "Runtime.consoleAPICalled",
                            "params": {
                                "type": "error",
                                "args": [{ "type": "string", "value": err_msg }]
                            }
                        });
                        sink.send(Message::Text(console_ev.to_string().into()))
                            .await
                            .unwrap();
                    }

                    if let Some(exc_msg) = &route_cfg.emit_runtime_exception {
                        let exc_ev = json!({
                            "method": "Runtime.exceptionThrown",
                            "params": {
                                "exceptionDetails": {
                                    "text": "Uncaught",
                                    "exception": { "description": exc_msg }
                                }
                            }
                        });
                        sink.send(Message::Text(exc_ev.to_string().into()))
                            .await
                            .unwrap();
                    }

                    // Now resolve Page.navigate!
                    let nav_reply = json!({
                        "id": id,
                        "result": { "frameId": "main-frame-1" }
                    });
                    sink.send(Message::Text(nav_reply.to_string().into()))
                        .await
                        .unwrap();
                }
                "HeadlessExperimental.beginFrame" => {
                    let tick = params
                        .get("frameTimeTicks")
                        .and_then(Value::as_f64)
                        .expect("frameTimeTicks must be provided");
                    obs_clone.lock().unwrap().begin_frame_ticks.push(tick);
                    let reply = json!({
                        "id": id,
                        "result": { "hasDamage": true }
                    });
                    sink.send(Message::Text(reply.to_string().into()))
                        .await
                        .unwrap();
                }
                "Runtime.evaluate" => {
                    let route_cfg = routes_by_path.get(&active_route).unwrap();
                    let reply = json!({
                        "id": id,
                        "result": {
                            "result": {
                                "type": "string",
                                "value": route_cfg.dom_html
                            }
                        }
                    });
                    sink.send(Message::Text(reply.to_string().into()))
                        .await
                        .unwrap();
                }
                "Page.captureScreenshot" => {
                    let route_cfg = routes_by_path.get(&active_route).unwrap();
                    let b64 = BASE64_STANDARD.encode(&route_cfg.png_bytes);
                    let reply = json!({
                        "id": id,
                        "result": { "data": b64 }
                    });
                    sink.send(Message::Text(reply.to_string().into()))
                        .await
                        .unwrap();
                }
                other => {
                    let reply = json!({
                        "id": id,
                        "error": { "code": -32601, "message": format!("unknown method {other}") }
                    });
                    sink.send(Message::Text(reply.to_string().into()))
                        .await
                        .unwrap();
                }
            }
        }
    });

    (ws_url, observations, handle)
}

fn extract_route_path(url: &str) -> String {
    if let Some(idx) = url.find("://") {
        let rest = &url[idx + 3..];
        if let Some(slash) = rest.find('/') {
            return rest[slash..].to_string();
        }
    }
    "/".to_string()
}

#[tokio::test]
async fn cdp_client_resolves_inflight_fetch_paused_favicon_stubs_and_trackers_without_deadlock() {
    let mut stubs = BTreeMap::new();
    stubs.insert(
        "https://api.stripe.example/v1/charges".to_string(),
        (200, r#"{"status":"succeeded"}"#.to_string()),
    );

    let mut routes = BTreeMap::new();
    routes.insert(
        "/checkout".to_string(),
        MockRouteBehavior {
            dom_html: "<html><body><h1>Checkout Ready</h1></body></html>".to_string(),
            png_bytes: encode_rgba_to_png(
                2,
                2,
                &[
                    10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255,
                ],
            )
            .expect("encode deterministic checkout PNG"),
            paused_urls_during_navigate: vec![
                "http://127.0.0.1:4100/checkout".to_string(),
                "http://127.0.0.1:4100/static/bundle.js".to_string(),
                "http://127.0.0.1:4100/favicon.ico".to_string(),
                "https://api.stripe.example/v1/charges".to_string(),
                "https://telemetry.unrecorded-tracker.invalid/pixel".to_string(),
            ],
            emit_console_error: Some("Hydration warning promoted to error".to_string()),
            emit_runtime_exception: Some("ReferenceError: tracker is not defined".to_string()),
        },
    );

    let (ws_url, obs, server_task) = spawn_mock_cdp_server(routes).await;
    let policy = BrowserPolicyConfig {
        viewport_width: 1280,
        viewport_height: 720,
        seed: 0x4d41_4b45_4641_5354,
        max_pixel_diff: 0,
        routes: vec!["/checkout".to_string()],
        binary_path: None,
    };

    let client = CdpClient::connect_with_stubs(&ws_url, stubs)
        .await
        .expect("connect mock CDP");
    let capture = client
        .capture_route(
            "http://127.0.0.1:4100",
            "/checkout",
            &policy,
            1_700_000_000_000,
        )
        .await
        .expect("capture_route completes with zero deadlock");

    drop(client);
    let _ = server_task.await;

    assert_eq!(capture.route, "/checkout");
    assert_eq!(
        capture.dom_html,
        "<html><body><h1>Checkout Ready</h1></body></html>"
    );
    assert_eq!(capture.unmatched_network_requests, 1);
    assert_eq!(capture.console_errors.len(), 2);

    let recorded = obs.lock().unwrap();
    // 1. Target-origin document + bundle continued
    assert_eq!(recorded.continued_requests.len(), 2);
    // 2. /favicon.ico fulfilled with 204 empty body + Stripe stub fulfilled with 200 base64 JSON
    assert_eq!(recorded.fulfilled_requests.len(), 2);
    let favicon_fulfill = recorded
        .fulfilled_requests
        .iter()
        .find(|(_, code, _)| *code == 204)
        .expect("favicon 204 fulfillment");
    assert_eq!(favicon_fulfill.2, "");

    let stripe_fulfill = recorded
        .fulfilled_requests
        .iter()
        .find(|(_, code, _)| *code == 200)
        .expect("stripe stub 200 fulfillment");
    let decoded_stub = BASE64_STANDARD.decode(&stripe_fulfill.2).unwrap();
    assert_eq!(decoded_stub, br#"{"status":"succeeded"}"#);

    // 3. Unrecorded third-party tracker blocked with BlockedByClient
    assert_eq!(
        recorded.failed_requests,
        vec![(
            "paused-/checkout-4".to_string(),
            "BlockedByClient".to_string()
        )]
    );

    // 4. Deterministic BeginFrame progression with strictly increasing anchored ticks
    assert!(recorded.begin_frame_ticks.len() >= 3);
    for pair in recorded.begin_frame_ticks.windows(2) {
        assert!(
            pair[1] > pair[0],
            "frameTimeTicks must increase monotonically"
        );
    }
    assert!(recorded.preload_scripts[0].contains("caret-color: transparent !important;"));
}

#[tokio::test]
async fn twin_fork_ws_orchestrator_proves_zero_px_pass_true_regression_and_flake_quarantine() {
    let policy = BrowserPolicyConfig {
        binary_path: None,
        viewport_width: 1280,
        viewport_height: 720,
        seed: 42,
        max_pixel_diff: 0,
        routes: vec!["/".to_string(), "/pricing".to_string()],
    };

    let clean_routes = || {
        let mut m = BTreeMap::new();
        m.insert(
            "/".to_string(),
            MockRouteBehavior {
                dom_html: "<html><body>Home</body></html>".to_string(),
                png_bytes: b"\x89PNG_HOME_CLEAN".to_vec(),
                paused_urls_during_navigate: vec![
                    "http://127.0.0.1:5000/".to_string(),
                    "http://127.0.0.1:5000/favicon.ico".to_string(),
                ],
                emit_console_error: None,
                emit_runtime_exception: None,
            },
        );
        m.insert(
            "/pricing".to_string(),
            MockRouteBehavior {
                dom_html: "<html><body>Pricing $99</body></html>".to_string(),
                png_bytes: b"\x89PNG_PRICING_CLEAN".to_vec(),
                paused_urls_during_navigate: vec![
                    "http://127.0.0.1:5000/pricing".to_string(),
                    "http://127.0.0.1:5000/favicon.ico".to_string(),
                ],
                emit_console_error: None,
                emit_runtime_exception: None,
            },
        );
        m
    };

    // Case A: 0 px DeterministicPass across all routes
    let (b1_ws, _, b1_h) = spawn_mock_cdp_server(clean_routes()).await;
    let (cand_ws, _, cand_h) = spawn_mock_cdp_server(clean_routes()).await;
    let pass_report = prove_routes_over_ws(
        &policy,
        &b1_ws,
        None,
        &cand_ws,
        "http://127.0.0.1:5000",
        "http://127.0.0.1:5000",
        BTreeMap::new(),
        1_700_000_000_000,
    )
    .await
    .expect("0 px pass proof");
    let _ = tokio::join!(b1_h, cand_h);

    assert!(pass_report.passed);
    assert_eq!(pass_report.routes_checked, 2);
    assert_eq!(pass_report.pixel_identical_routes, 2);
    assert_eq!(pass_report.true_regressions, 0);
    assert_eq!(pass_report.flakes_quarantined, 0);
    assert!(pass_report
        .route_proofs
        .iter()
        .all(|p| p.verdict == FlakeVerdict::DeterministicPass && p.diff_pixels == 0));

    // Case B: TrueCandidateRegression when Base-1 == Base-2 and Candidate regresses UI
    let mut regressed_cand = clean_routes();
    regressed_cand.get_mut("/pricing").unwrap().png_bytes = b"\x89PNG_PRICING_SHIFTED_CTA".to_vec();
    regressed_cand.get_mut("/pricing").unwrap().dom_html =
        "<html><body>Pricing BROKEN</body></html>".to_string();

    let (b1_ws, _, b1_h) = spawn_mock_cdp_server(clean_routes()).await;
    let (b2_ws, _, b2_h) = spawn_mock_cdp_server(clean_routes()).await;
    let (cand_ws, _, cand_h) = spawn_mock_cdp_server(regressed_cand).await;

    let reg_report = prove_routes_over_ws(
        &policy,
        &b1_ws,
        Some(&b2_ws),
        &cand_ws,
        "http://127.0.0.1:5000",
        "http://127.0.0.1:5000",
        BTreeMap::new(),
        1_700_000_000_000,
    )
    .await
    .expect("regression proof");
    let _ = tokio::join!(b1_h, b2_h, cand_h);

    assert!(!reg_report.passed);
    assert_eq!(reg_report.true_regressions, 1);
    assert_eq!(reg_report.flakes_quarantined, 0);
    assert_eq!(
        reg_report.route_proofs[0].verdict,
        FlakeVerdict::DeterministicPass
    );
    assert_eq!(
        reg_report.route_proofs[1].verdict,
        FlakeVerdict::TrueCandidateRegression
    );
    assert!(reg_report.route_proofs[1].diff_pixels > 0);

    // Case C: PreExistingBaseFlake quarantined when Base-1 != Base-2 on main
    let mut flaky_b2 = clean_routes();
    flaky_b2.get_mut("/pricing").unwrap().png_bytes = b"\x89PNG_PRICING_FLAKY_MAIN_2".to_vec();
    let mut flaky_cand = clean_routes();
    flaky_cand.get_mut("/pricing").unwrap().png_bytes = b"\x89PNG_PRICING_FLAKY_CAND".to_vec();

    let (b1_ws, _, b1_h) = spawn_mock_cdp_server(clean_routes()).await;
    let (b2_ws, _, b2_h) = spawn_mock_cdp_server(flaky_b2).await;
    let (cand_ws, _, cand_h) = spawn_mock_cdp_server(flaky_cand).await;

    let flake_report = prove_routes_over_ws(
        &policy,
        &b1_ws,
        Some(&b2_ws),
        &cand_ws,
        "http://127.0.0.1:5000",
        "http://127.0.0.1:5000",
        BTreeMap::new(),
        1_700_000_000_000,
    )
    .await
    .expect("flake quarantine proof");
    let _ = tokio::join!(b1_h, b2_h, cand_h);

    assert!(
        flake_report.passed,
        "pre-existing base flake must NOT fail the PR"
    );
    assert_eq!(flake_report.true_regressions, 0);
    assert_eq!(flake_report.flakes_quarantined, 1);
    assert_eq!(
        flake_report.route_proofs[1].verdict,
        FlakeVerdict::PreExistingBaseFlake
    );
}

#[tokio::test]
async fn unrecorded_candidate_tracker_triggers_regression_even_when_pixels_match() {
    let policy = BrowserPolicyConfig {
        binary_path: None,
        viewport_width: 1280,
        viewport_height: 720,
        seed: 7,
        max_pixel_diff: 0,
        routes: vec!["/".to_string()],
    };

    let mut base_routes = BTreeMap::new();
    base_routes.insert(
        "/".to_string(),
        MockRouteBehavior {
            dom_html: "<html><body>Landing</body></html>".to_string(),
            png_bytes: b"\x89PNG_LANDING_IDENTICAL".to_vec(),
            paused_urls_during_navigate: vec![
                "http://127.0.0.1:6000/".to_string(),
                "http://127.0.0.1:6000/favicon.ico".to_string(),
            ],
            emit_console_error: None,
            emit_runtime_exception: None,
        },
    );

    let mut cand_routes = base_routes.clone();
    cand_routes
        .get_mut("/")
        .unwrap()
        .paused_urls_during_navigate
        .push("https://adtech.external.invalid/beacon".to_string());

    let (b1_ws, _, b1_h) = spawn_mock_cdp_server(base_routes.clone()).await;
    let (b2_ws, _, b2_h) = spawn_mock_cdp_server(base_routes).await;
    let (cand_ws, _, cand_h) = spawn_mock_cdp_server(cand_routes).await;

    let report = prove_routes_over_ws(
        &policy,
        &b1_ws,
        Some(&b2_ws),
        &cand_ws,
        "http://127.0.0.1:6000",
        "http://127.0.0.1:6000",
        BTreeMap::new(),
        1_700_000_000_000,
    )
    .await
    .expect("tracker regression proof");
    let _ = tokio::join!(b1_h, b2_h, cand_h);

    assert!(!report.passed);
    assert_eq!(report.pixel_identical_routes, 1);
    assert_eq!(report.route_proofs[0].diff_pixels, 0);
    assert_eq!(report.route_proofs[0].unmatched_network_requests, 1);
    assert_eq!(
        report.route_proofs[0].verdict,
        FlakeVerdict::TrueCandidateRegression
    );
}

#[tokio::test]
async fn capture_route_propagates_png_decode_errors_instead_of_silently_falling_back() {
    let mut routes = BTreeMap::new();
    routes.insert(
        "/corrupt".to_string(),
        MockRouteBehavior {
            dom_html: "<html><body>Corrupt PNG</body></html>".to_string(),
            // Starts with exact 8-byte PNG_SIGNATURE but has truncated/corrupted payload.
            png_bytes: b"\x89PNG\r\n\x1a\nCORRUPT_NOT_VALID_CHUNKS".to_vec(),
            paused_urls_during_navigate: vec!["http://127.0.0.1:4100/corrupt".to_string()],
            emit_console_error: None,
            emit_runtime_exception: None,
        },
    );

    let (ws_url, _obs, server_task) = spawn_mock_cdp_server(routes).await;
    let policy = BrowserPolicyConfig {
        viewport_width: 800,
        viewport_height: 600,
        seed: 1,
        max_pixel_diff: 0,
        routes: vec!["/corrupt".to_string()],
        binary_path: None,
    };

    let client = CdpClient::connect(&ws_url).await.expect("connect mock CDP");
    let err = client
        .capture_route(
            "http://127.0.0.1:4100",
            "/corrupt",
            &policy,
            1_700_000_000_000,
        )
        .await
        .expect_err("corrupted PNG bytes starting with PNG_SIGNATURE must return Err");
    drop(client);
    let _ = server_task.await;

    assert!(
        matches!(err, BrowserError::PngCodec(_)),
        "expected BrowserError::PngCodec, got {err:?}"
    );
}

#[tokio::test]
async fn mode5_replayer_fails_closed_on_lane_order_mismatch_and_lane_empty() {
    let mut routes = BTreeMap::new();
    routes.insert(
        "/orders".to_string(),
        MockRouteBehavior {
            dom_html: "<html><body>Orders</body></html>".to_string(),
            png_bytes: encode_rgba_to_png(1, 1, &[1, 2, 3, 255]).expect("encode 1x1 PNG"),
            paused_urls_during_navigate: vec![
                // 1. Out of order: `/api/second` arrives before `/api/first` -> LaneOrderMismatch -> MUST fail closed!
                "http://127.0.0.1:4100/api/second".to_string(),
                // 2. Correct FIFO head: `/api/first` -> fulfilled 200
                "http://127.0.0.1:4100/api/first".to_string(),
                // 3. Next FIFO head: `/api/second` -> fulfilled 200
                "http://127.0.0.1:4100/api/second".to_string(),
                // 4. Extra unrecorded request after lane drains -> LaneEmpty -> MUST fail closed!
                "http://127.0.0.1:4100/api/third".to_string(),
            ],
            emit_console_error: None,
            emit_runtime_exception: None,
        },
    );

    let (ws_url, obs, server_task) = spawn_mock_cdp_server(routes).await;
    let policy = BrowserPolicyConfig {
        viewport_width: 800,
        viewport_height: 600,
        seed: 9,
        max_pixel_diff: 0,
        routes: vec!["/orders".to_string()],
        binary_path: None,
    };

    let replayer = OrderedNetworkReplayer::new(vec![
        RecordedNetworkEntry::new(
            "/api/first",
            "GET",
            "fetch",
            200,
            "application/json",
            r#"{"step":1}"#,
        ),
        RecordedNetworkEntry::new(
            "/api/second",
            "GET",
            "fetch",
            200,
            "application/json",
            r#"{"step":2}"#,
        ),
    ])
    .with_pacing_gap_ms(0);

    let client = CdpClient::connect(&ws_url).await.expect("connect mock CDP");
    client.set_ordered_replayer(Some(replayer));

    let capture = client
        .capture_route(
            "http://127.0.0.1:4100",
            "/orders",
            &policy,
            1_700_000_000_000,
        )
        .await
        .expect("capture completes while failing closed on mismatched/empty Mode-5 requests");
    let replay_errors = client.network_replay_errors();
    drop(client);
    let _ = server_task.await;

    assert_eq!(
        capture.unmatched_network_requests, 2,
        "both LaneOrderMismatch and LaneEmpty must be recorded as unmatched violations"
    );
    assert_eq!(replay_errors.len(), 2);
    assert!(replay_errors[0].contains("lane order mismatch"));
    assert!(replay_errors[1].contains("empty"));

    let recorded = obs.lock().unwrap();
    assert!(
        recorded.continued_requests.is_empty(),
        "Mode-5 mismatch/empty must NEVER fall through to Fetch.continueRequest; saw {:?}",
        recorded.continued_requests
    );
    assert_eq!(recorded.fulfilled_requests.len(), 2);
    assert_eq!(
        recorded.failed_requests,
        vec![
            (
                "paused-/orders-0".to_string(),
                "BlockedByClient".to_string()
            ),
            (
                "paused-/orders-3".to_string(),
                "BlockedByClient".to_string()
            ),
        ]
    );
}

#[tokio::test]
async fn mode5_pacing_serializes_burst_responses_monotonically_using_scheduled_release_ms() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock pacing CDP server");
    let addr = listener.local_addr().expect("local_addr");
    let ws_url = format!("ws://{addr}/devtools/page/pacing-test");

    let server_task = tokio::spawn(async move {
        let (tcp_stream, _) = listener.accept().await.expect("accept client");
        let ws_stream = tokio_tungstenite::accept_async(tcp_stream)
            .await
            .expect("ws handshake");
        let (mut sink, mut stream) = ws_stream.split();

        // Wait for Fetch.enable command from client, then emit 4 simultaneous paused requests.
        while let Some(Ok(Message::Text(raw))) = stream.next().await {
            let msg: Value = serde_json::from_str(&raw).unwrap();
            let id = msg.get("id").and_then(Value::as_u64).unwrap();
            let method = msg.get("method").and_then(Value::as_str).unwrap();
            if method == "Fetch.enable" {
                let ack = json!({ "id": id, "result": {} });
                sink.send(Message::Text(ack.to_string().into()))
                    .await
                    .unwrap();

                for idx in 0..4 {
                    let ev = json!({
                        "method": "Fetch.requestPaused",
                        "params": {
                            "requestId": format!("burst-{idx}"),
                            "resourceType": "Fetch",
                            "request": {
                                "url": format!("http://127.0.0.1:4100/api/r{idx}"),
                                "method": "GET"
                            }
                        }
                    });
                    sink.send(Message::Text(ev.to_string().into()))
                        .await
                        .unwrap();
                }

                let mut arrivals: Vec<(String, tokio::time::Instant)> = Vec::new();
                while arrivals.len() < 4 {
                    let Some(Ok(Message::Text(reply_raw))) = stream.next().await else {
                        panic!("stream closed before all 4 paced responses arrived");
                    };
                    let reply: Value = serde_json::from_str(&reply_raw).unwrap();
                    assert_eq!(
                        reply.get("method").and_then(Value::as_str),
                        Some("Fetch.fulfillRequest")
                    );
                    let req_id = reply["params"]["requestId"].as_str().unwrap().to_string();
                    arrivals.push((req_id, tokio::time::Instant::now()));
                }
                return arrivals;
            }
        }
        panic!("did not receive Fetch.enable");
    });

    let pacing_gap_ms = 15u64;
    let replayer = OrderedNetworkReplayer::new((0..4).map(|idx| {
        RecordedNetworkEntry::new(
            format!("/api/r{idx}"),
            "GET",
            "fetch",
            200,
            "application/json",
            format!("{{\"idx\":{idx}}}"),
        )
    }))
    .with_pacing_gap_ms(pacing_gap_ms);

    let client = CdpClient::connect(&ws_url)
        .await
        .expect("connect pacing server");
    client.set_allowed_origin(Some("http://127.0.0.1:4100".to_string()));
    client.set_ordered_replayer(Some(replayer));
    client
        .send_command("Fetch.enable", json!({}))
        .await
        .expect("Fetch.enable");

    let arrivals = server_task.await.expect("server task finishes");
    drop(client);

    let order: Vec<&str> = arrivals.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(order, vec!["burst-0", "burst-1", "burst-2", "burst-3"]);

    // Total span from burst-0 (t=0ms) to burst-3 (t=45ms) must be >= 35ms (3 * 15ms = 45ms
    // minus small timer granularity tolerance), proving serialized `scheduled_release_ms`
    // rather than all 3 delayed responses waking together at ~15ms.
    let total_span = arrivals[3].1.saturating_duration_since(arrivals[0].1);
    assert!(
        total_span >= std::time::Duration::from_millis(35),
        "expected cumulative serialized pacing span >= 35ms (3 x 15ms), got {total_span:?}"
    );
}
