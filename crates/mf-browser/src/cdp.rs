//! Non-deadlocking async WebSocket Chrome DevTools Protocol (CDP) session and
//! deterministic route capturer.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use mf_protocol::{sha256_hex, BrowserPolicyConfig};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

use crate::injection::build_deterministic_preload_js;
use crate::png_codec::{decode_png_to_rgba, PNG_SIGNATURE};
use crate::session::{NetworkReplayMatch, OrderedNetworkReplayer};
use crate::BrowserError;

const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const SCREENSHOT_COMPOSITOR_PUMP_DELAY: Duration = Duration::from_millis(250);
const STOCK_CHROME_LOAD_TIMEOUT: Duration = Duration::from_secs(5);
const DETERMINISTIC_SETTLE_FRAMES: usize = 3;
const FRAME_INTERVAL_MS: f64 = 16.0;

const BEGIN_FRAME_UNKNOWN: u8 = 0;
const BEGIN_FRAME_SUPPORTED: u8 = 1;
const BEGIN_FRAME_UNSUPPORTED: u8 = 2;

/// Artifact captured from a deterministic browser route render.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteCapture {
    pub route: String,
    pub dom_html: String,
    pub dom_sha256: String,
    pub screenshot_bytes: Vec<u8>,
    pub png_sha256: String,
    pub rgba_pixels: Option<Vec<u8>>,
    pub console_errors: Vec<String>,
    pub unmatched_network_requests: usize,
}

#[derive(Debug, Default)]
struct InterceptorState {
    allowed_origin: Option<String>,
    stubs: BTreeMap<String, (u16, String)>,
    ordered_replayer: Option<OrderedNetworkReplayer>,
    replay_schedule_epoch: Option<tokio::time::Instant>,
    last_paced_release: Option<tokio::time::Instant>,
    console_errors: Vec<String>,
    network_replay_errors: Vec<String>,
    unmatched_network_requests: usize,
    network_responses_replayed: usize,
}

enum FetchDecision {
    Immediate(Value),
    Paced {
        release_at: tokio::time::Instant,
        payload: Value,
    },
}

type PendingMap = HashMap<u64, oneshot::Sender<Result<Value, BrowserError>>>;

/// Multiplexed async CDP WebSocket client.
///
/// Splits the WebSocket transport into dedicated writer and reader tasks so
/// incoming `Fetch.requestPaused`, `Runtime.consoleAPICalled`, and
/// `Runtime.exceptionThrown` events are processed immediately on the background
/// reader task without ever deadlocking an in-flight `Page.navigate` or
/// `HeadlessExperimental.beginFrame` request.
pub struct CdpClient {
    outbound_tx: mpsc::UnboundedSender<Message>,
    pending: Arc<Mutex<PendingMap>>,
    interceptor: Arc<Mutex<InterceptorState>>,
    next_id: Arc<AtomicU64>,
    navigation_epoch_seq: AtomicU64,
    load_events: Arc<AtomicU64>,
    load_notify: Arc<Notify>,
    begin_frame_support: AtomicU8,
    command_timeout: Duration,
    reader_task: JoinHandle<()>,
    writer_task: JoinHandle<()>,
    paced_task: JoinHandle<()>,
}

impl CdpClient {
    /// Connects to a `ws://127.0.0.1:<port>/devtools/page/...` CDP target with empty stubs.
    pub async fn connect(ws_url: &str) -> Result<Self, BrowserError> {
        Self::connect_with_stubs(ws_url, BTreeMap::new()).await
    }

    /// Connects to a CDP WebSocket target and configures initial L7 egress stubs.
    pub async fn connect_with_stubs(
        ws_url: &str,
        stubs: BTreeMap<String, (u16, String)>,
    ) -> Result<Self, BrowserError> {
        let (ws_stream, _) = tokio_tungstenite::connect_async(ws_url).await?;
        let (mut ws_sink, mut ws_source) = ws_stream.split();

        let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel::<Message>();
        let (paced_tx, mut paced_rx) = mpsc::unbounded_channel::<(tokio::time::Instant, Message)>();
        let pending: Arc<Mutex<PendingMap>> = Arc::new(Mutex::new(HashMap::new()));
        let interceptor = Arc::new(Mutex::new(InterceptorState {
            allowed_origin: None,
            stubs,
            ordered_replayer: None,
            replay_schedule_epoch: None,
            last_paced_release: None,
            console_errors: Vec::new(),
            network_replay_errors: Vec::new(),
            unmatched_network_requests: 0,
            network_responses_replayed: 0,
        }));
        let next_id = Arc::new(AtomicU64::new(1));
        let load_events = Arc::new(AtomicU64::new(0));
        let load_notify = Arc::new(Notify::new());

        let writer_task = tokio::spawn(async move {
            while let Some(msg) = outbound_rx.recv().await {
                if ws_sink.send(msg).await.is_err() {
                    break;
                }
            }
            let _ = ws_sink.close().await;
        });

        // Serialized pacing dispatcher guaranteeing strict monotonic FIFO delivery of Mode-5
        // paced responses according to `scheduled_release_ms`.
        let outbound_paced = outbound_tx.clone();
        let paced_task = tokio::spawn(async move {
            while let Some((release_at, msg)) = paced_rx.recv().await {
                tokio::time::sleep_until(release_at).await;
                if outbound_paced.send(msg).is_err() {
                    break;
                }
            }
        });

        let pending_reader = Arc::clone(&pending);
        let interceptor_reader = Arc::clone(&interceptor);
        let outbound_reader = outbound_tx.clone();
        let paced_reader = paced_tx;
        let next_id_reader = Arc::clone(&next_id);
        let load_events_reader = Arc::clone(&load_events);
        let load_notify_reader = Arc::clone(&load_notify);

        let reader_task = tokio::spawn(async move {
            while let Some(frame_res) = ws_source.next().await {
                let text = match frame_res {
                    Ok(Message::Text(utf8)) => utf8.to_string(),
                    Ok(Message::Binary(bytes)) => match String::from_utf8(bytes.to_vec()) {
                        Ok(s) => s,
                        Err(_) => continue,
                    },
                    Ok(Message::Ping(payload)) => {
                        let _ = outbound_reader.send(Message::Pong(payload));
                        continue;
                    }
                    Ok(Message::Close(_)) | Err(_) => break,
                    Ok(_) => continue,
                };

                let Ok(msg) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };

                if let Some(id) = msg.get("id").and_then(Value::as_u64) {
                    let waiter = pending_reader
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&id);
                    if let Some(tx) = waiter {
                        if let Some(err_obj) = msg.get("error") {
                            let code = err_obj.get("code").and_then(Value::as_i64).unwrap_or(-1);
                            let message = err_obj
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("unknown CDP error")
                                .to_string();
                            let _ = tx.send(Err(BrowserError::CdpCommand {
                                method: String::new(),
                                code,
                                message,
                            }));
                        } else {
                            let result = msg.get("result").cloned().unwrap_or(Value::Null);
                            let _ = tx.send(Ok(result));
                        }
                    }
                } else if let Some(method) = msg.get("method").and_then(Value::as_str) {
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    handle_cdp_event(
                        method,
                        &params,
                        &interceptor_reader,
                        &outbound_reader,
                        &paced_reader,
                        &next_id_reader,
                        &load_events_reader,
                        &load_notify_reader,
                    );
                }
            }

            // Wake any in-flight callers immediately when the WebSocket stream closes.
            let mut map = pending_reader.lock().unwrap_or_else(|e| e.into_inner());
            for (_, tx) in map.drain() {
                let _ = tx.send(Err(BrowserError::SessionClosed));
            }
        });

        Ok(Self {
            outbound_tx,
            pending,
            interceptor,
            next_id,
            navigation_epoch_seq: AtomicU64::new(0),
            load_events,
            load_notify,
            begin_frame_support: AtomicU8::new(BEGIN_FRAME_UNKNOWN),
            command_timeout: DEFAULT_COMMAND_TIMEOUT,
            reader_task,
            writer_task,
            paced_task,
        })
    }

    /// Overrides the per-command timeout used by [`Self::send_command`].
    #[must_use]
    pub fn with_command_timeout(mut self, timeout: Duration) -> Self {
        self.command_timeout = timeout;
        self
    }

    /// Replaces the stub map (`url_or_path -> (status_code, response_body_utf8)`).
    pub fn set_stubs(&self, stubs: BTreeMap<String, (u16, String)>) {
        let mut guard = self.interceptor.lock().unwrap_or_else(|e| e.into_inner());
        guard.stubs = stubs;
    }

    /// Installs or clears a Mode-5 [`OrderedNetworkReplayer`] for ordered two-lane session replay.
    pub fn set_ordered_replayer(&self, replayer: Option<OrderedNetworkReplayer>) {
        let mut guard = self.interceptor.lock().unwrap_or_else(|e| e.into_inner());
        guard.ordered_replayer = replayer;
        guard.replay_schedule_epoch = None;
        guard.last_paced_release = None;
    }

    /// Returns any Mode-5 network replay errors (`LaneOrderMismatch` / `LaneEmpty`) recorded
    /// during this session.
    #[must_use]
    pub fn network_replay_errors(&self) -> Vec<String> {
        let guard = self.interceptor.lock().unwrap_or_else(|e| e.into_inner());
        guard.network_replay_errors.clone()
    }

    /// Sets the target origin allowed to continue over the local loopback network.
    /// Only `http://` and `https://` origins are accepted; invalid schemes clear the origin.
    pub fn set_allowed_origin(&self, origin: Option<String>) {
        let mut guard = self.interceptor.lock().unwrap_or_else(|e| e.into_inner());
        guard.allowed_origin = origin.and_then(|o| extract_origin(&o));
    }

    /// Sends a raw JSON-RPC CDP command and awaits its correlated response.
    pub async fn send_command(&self, method: &str, params: Value) -> Result<Value, BrowserError> {
        if method == "Page.navigate" {
            if let Some(url) = params.get("url").and_then(Value::as_str) {
                let mut guard = self.interceptor.lock().unwrap_or_else(|e| e.into_inner());
                if guard.allowed_origin.is_none() {
                    guard.allowed_origin = extract_origin(url);
                }
            }
        }

        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        {
            let mut map = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            map.insert(id, tx);
        }

        let payload = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        let raw = serde_json::to_string(&payload)?;

        if self.outbound_tx.send(Message::Text(raw.into())).is_err() {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err(BrowserError::SessionClosed);
        }

        match tokio::time::timeout(self.command_timeout, rx).await {
            Ok(Ok(Ok(val))) => Ok(val),
            Ok(Ok(Err(BrowserError::CdpCommand { code, message, .. }))) => {
                Err(BrowserError::CdpCommand {
                    method: method.to_string(),
                    code,
                    message,
                })
            }
            Ok(Ok(Err(other))) => Err(other),
            Ok(Err(_)) => Err(BrowserError::SessionClosed),
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                Err(BrowserError::Timeout(format!(
                    "{method} exceeded {:?}",
                    self.command_timeout
                )))
            }
        }
    }

    /// Deterministically renders and captures a single route against `base_url`.
    pub async fn capture_route(
        &self,
        base_url: &str,
        route: &str,
        policy: &BrowserPolicyConfig,
        fixed_epoch_ms: i64,
    ) -> Result<RouteCapture, BrowserError> {
        let target_origin = extract_origin(base_url).ok_or_else(|| {
            BrowserError::InvalidInput(format!("base_url '{base_url}' is missing scheme://host"))
        })?;
        let target_url = join_base_and_route(base_url, route);

        self.reset_session_telemetry(Some(target_origin));

        // Best-effort domain activation for real Chromium; non-fatal if a minimal
        // mock server omits Page.enable / Runtime.enable handlers.
        let _ = self.send_command("Page.enable", json!({})).await;
        let _ = self.send_command("Runtime.enable", json!({})).await;

        self.send_command(
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": policy.viewport_width,
                "height": policy.viewport_height,
                "deviceScaleFactor": 1.0,
                "mobile": false,
            }),
        )
        .await?;

        let preload_source = build_deterministic_preload_js(policy.seed, fixed_epoch_ms);
        let script_res = self
            .send_command(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({
                    "source": preload_source,
                }),
            )
            .await?;
        let preload_identifier = script_res
            .get("identifier")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);

        self.send_command(
            "Fetch.enable",
            json!({
                "patterns": [
                    {
                        "urlPattern": "*",
                        "requestStage": "Request"
                    }
                ]
            }),
        )
        .await?;

        let pre_nav_loads = self.load_event_count();
        let nav_res = self
            .send_command(
                "Page.navigate",
                json!({
                    "url": target_url,
                }),
            )
            .await?;

        if let Some(err_text) = nav_res.get("errorText").and_then(Value::as_str) {
            if !err_text.is_empty() {
                return Err(BrowserError::CdpProtocol(format!(
                    "Page.navigate to '{target_url}' failed: {err_text}"
                )));
            }
        }

        let pump_tick_ms = self.settle_after_navigation(pre_nav_loads).await?;
        let dom_html = self.capture_dom_outer_html().await?;
        let dom_sha256 = sha256_hex(dom_html.as_bytes());

        let screenshot_bytes = self.capture_png_bytes_at_tick(pump_tick_ms).await?;
        let png_sha256 = sha256_hex(&screenshot_bytes);
        let rgba_pixels = if screenshot_bytes.starts_with(&PNG_SIGNATURE) {
            Some(decode_png_to_rgba(&screenshot_bytes)?.rgba)
        } else {
            None
        };

        if let Some(id_str) = preload_identifier {
            let _ = self
                .send_command(
                    "Page.removeScriptToEvaluateOnNewDocument",
                    json!({ "identifier": id_str }),
                )
                .await;
        }

        let (console_errors, unmatched_network_requests, _) = self.session_telemetry();

        Ok(RouteCapture {
            route: route.to_string(),
            dom_html,
            dom_sha256,
            screenshot_bytes,
            png_sha256,
            rgba_pixels,
            console_errors,
            unmatched_network_requests,
        })
    }

    /// Captures all routes listed in `policy.routes` in deterministic order.
    pub async fn capture_all_routes(
        &self,
        base_url: &str,
        policy: &BrowserPolicyConfig,
        fixed_epoch_ms: i64,
    ) -> Result<Vec<RouteCapture>, BrowserError> {
        let mut captures = Vec::with_capacity(policy.routes.len());
        for route in &policy.routes {
            captures.push(
                self.capture_route(base_url, route, policy, fixed_epoch_ms)
                    .await?,
            );
        }
        Ok(captures)
    }

    pub(crate) fn reset_session_telemetry(&self, allowed_origin: Option<String>) {
        let mut guard = self.interceptor.lock().unwrap_or_else(|e| e.into_inner());
        guard.allowed_origin = allowed_origin.and_then(|o| extract_origin(&o));
        guard.replay_schedule_epoch = None;
        guard.last_paced_release = None;
        guard.console_errors.clear();
        guard.network_replay_errors.clear();
        guard.unmatched_network_requests = 0;
        guard.network_responses_replayed = 0;
    }

    pub(crate) fn session_telemetry(&self) -> (Vec<String>, usize, usize) {
        let guard = self.interceptor.lock().unwrap_or_else(|e| e.into_inner());
        (
            guard.console_errors.clone(),
            guard.unmatched_network_requests,
            guard.network_responses_replayed,
        )
    }

    pub(crate) fn load_event_count(&self) -> u64 {
        self.load_events.load(Ordering::SeqCst)
    }

    pub(crate) async fn settle_after_navigation(
        &self,
        pre_nav_loads: u64,
    ) -> Result<f64, BrowserError> {
        let nav_seq = self.navigation_epoch_seq.fetch_add(1, Ordering::SeqCst);
        let base_ticks_ms = ((nav_seq + 1) * 1_000) as f64;
        let next_tick = base_ticks_ms + (DETERMINISTIC_SETTLE_FRAMES as f64) * FRAME_INTERVAL_MS;

        if self.begin_frame_support.load(Ordering::SeqCst) != BEGIN_FRAME_UNSUPPORTED {
            let mut supported = true;
            for step in 0..DETERMINISTIC_SETTLE_FRAMES {
                let frame_time_ticks = base_ticks_ms + (step as f64) * FRAME_INTERVAL_MS;
                match self
                    .send_command(
                        "HeadlessExperimental.beginFrame",
                        json!({
                            "frameTimeTicks": frame_time_ticks,
                            "interval": FRAME_INTERVAL_MS,
                            "noDisplayUpdates": false,
                        }),
                    )
                    .await
                {
                    Ok(_) => {
                        self.begin_frame_support
                            .store(BEGIN_FRAME_SUPPORTED, Ordering::SeqCst);
                    }
                    Err(BrowserError::CdpCommand { .. }) => {
                        // Stock full Google Chrome (`--headless=new`) omits HeadlessExperimental.beginFrame.
                        self.begin_frame_support
                            .store(BEGIN_FRAME_UNSUPPORTED, Ordering::SeqCst);
                        supported = false;
                        break;
                    }
                    Err(other) => return Err(other),
                }
            }
            if supported {
                return Ok(next_tick);
            }
        }

        // Graceful fallback for stock Google Chrome (`--headless=new`):
        // await `Page.loadEventFired` / `document.readyState === 'complete'` + two compositor frames.
        self.wait_for_stock_chrome_load_and_paint(pre_nav_loads)
            .await?;
        Ok(next_tick)
    }

    pub(crate) async fn settle_interactive_step(&self) -> Result<(), BrowserError> {
        let nav_seq = self.navigation_epoch_seq.fetch_add(1, Ordering::SeqCst);
        let frame_time_ticks = ((nav_seq + 1) * 1_000) as f64;

        if self.begin_frame_support.load(Ordering::SeqCst) != BEGIN_FRAME_UNSUPPORTED {
            match self
                .send_command(
                    "HeadlessExperimental.beginFrame",
                    json!({
                        "frameTimeTicks": frame_time_ticks,
                        "interval": FRAME_INTERVAL_MS,
                        "noDisplayUpdates": false,
                    }),
                )
                .await
            {
                Ok(_) => {
                    self.begin_frame_support
                        .store(BEGIN_FRAME_SUPPORTED, Ordering::SeqCst);
                    return Ok(());
                }
                Err(BrowserError::CdpCommand { .. }) => {
                    self.begin_frame_support
                        .store(BEGIN_FRAME_UNSUPPORTED, Ordering::SeqCst);
                }
                Err(other) => return Err(other),
            }
        }

        let _ = self
            .send_command(
                "Runtime.evaluate",
                json!({
                    "expression": "new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))))",
                    "returnByValue": true,
                    "awaitPromise": true,
                }),
            )
            .await;
        Ok(())
    }

    pub(crate) async fn capture_dom_outer_html(&self) -> Result<String, BrowserError> {
        let eval_res = self
            .send_command(
                "Runtime.evaluate",
                json!({
                    "expression": "document.documentElement ? document.documentElement.outerHTML : ''",
                    "returnByValue": true,
                }),
            )
            .await?;

        Ok(eval_res
            .get("result")
            .and_then(|r| r.get("value"))
            .and_then(Value::as_str)
            .or_else(|| eval_res.get("value").and_then(Value::as_str))
            .unwrap_or_default()
            .to_string())
    }

    pub(crate) async fn capture_screenshot_png_bytes(&self) -> Result<Vec<u8>, BrowserError> {
        let nav_seq = self.navigation_epoch_seq.fetch_add(1, Ordering::SeqCst);
        let pump_tick_ms = ((nav_seq + 1) * 1_000) as f64;
        self.capture_png_bytes_at_tick(pump_tick_ms).await
    }

    async fn capture_png_bytes_at_tick(&self, pump_tick_ms: f64) -> Result<Vec<u8>, BrowserError> {
        let screenshot_res = self.capture_png_with_compositor_pump(pump_tick_ms).await?;
        let png_b64 = screenshot_res
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                BrowserError::CdpProtocol(
                    "Page.captureScreenshot response missing base64 'data' field".to_string(),
                )
            })?;
        Ok(BASE64_STANDARD.decode(png_b64)?)
    }

    async fn wait_for_stock_chrome_load_and_paint(
        &self,
        pre_nav_loads: u64,
    ) -> Result<(), BrowserError> {
        let deadline = tokio::time::Instant::now() + STOCK_CHROME_LOAD_TIMEOUT;
        while self.load_event_count() <= pre_nav_loads {
            let notified = self.load_notify.notified();
            if self.load_event_count() > pre_nav_loads {
                break;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            let wait_slice = (deadline - now).min(Duration::from_millis(120));
            if tokio::time::timeout(wait_slice, notified).await.is_ok() {
                break;
            }
            // Also check `document.readyState === 'complete'` in case load fired inline.
            if let Ok(res) = self
                .send_command(
                    "Runtime.evaluate",
                    json!({
                        "expression": "document.readyState",
                        "returnByValue": true,
                    }),
                )
                .await
            {
                let state = res
                    .get("result")
                    .and_then(|r| r.get("value"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if state == "complete" {
                    break;
                }
            }
        }

        let settle_js = r#"new Promise((resolve) => {
  const flush = () => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true)));
  if (document.readyState === "complete") {
    flush();
  } else {
    window.addEventListener("load", flush, { once: true });
    setTimeout(flush, 1000);
  }
})"#;
        let _ = self
            .send_command(
                "Runtime.evaluate",
                json!({
                    "expression": settle_js,
                    "returnByValue": true,
                    "awaitPromise": true,
                }),
            )
            .await;
        Ok(())
    }

    async fn capture_png_with_compositor_pump(
        &self,
        pump_tick_ms: f64,
    ) -> Result<Value, BrowserError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, mut rx) = oneshot::channel();
        {
            let mut map = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            map.insert(id, tx);
        }

        let payload = json!({
            "id": id,
            "method": "Page.captureScreenshot",
            "params": {
                "format": "png"
            }
        });
        let raw = serde_json::to_string(&payload)?;
        if self.outbound_tx.send(Message::Text(raw.into())).is_err() {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err(BrowserError::SessionClosed);
        }

        // Fast path: mock servers and standard targets respond immediately.
        // If real `chrome-headless-shell --enable-begin-frame-control` is awaiting a
        // compositor frame to flush `CopyOutputRequest`, pump one deterministic BeginFrame.
        tokio::select! {
            biased;
            res = &mut rx => return map_oneshot_result("Page.captureScreenshot", res),
            () = tokio::time::sleep(SCREENSHOT_COMPOSITOR_PUMP_DELAY) => {}
        }

        if self.begin_frame_support.load(Ordering::SeqCst) != BEGIN_FRAME_UNSUPPORTED {
            let _ = self
                .send_command(
                    "HeadlessExperimental.beginFrame",
                    json!({
                        "frameTimeTicks": pump_tick_ms,
                        "interval": FRAME_INTERVAL_MS,
                        "noDisplayUpdates": false,
                    }),
                )
                .await;
        }

        match tokio::time::timeout(self.command_timeout, rx).await {
            Ok(res) => map_oneshot_result("Page.captureScreenshot", res),
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                Err(BrowserError::Timeout(format!(
                    "Page.captureScreenshot exceeded {:?}",
                    self.command_timeout
                )))
            }
        }
    }
}

impl Drop for CdpClient {
    fn drop(&mut self) {
        self.reader_task.abort();
        self.writer_task.abort();
        self.paced_task.abort();
    }
}

fn map_oneshot_result(
    method: &str,
    res: Result<Result<Value, BrowserError>, oneshot::error::RecvError>,
) -> Result<Value, BrowserError> {
    match res {
        Ok(Ok(val)) => Ok(val),
        Ok(Err(BrowserError::CdpCommand { code, message, .. })) => Err(BrowserError::CdpCommand {
            method: method.to_string(),
            code,
            message,
        }),
        Ok(Err(other)) => Err(other),
        Err(_) => Err(BrowserError::SessionClosed),
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_cdp_event(
    method: &str,
    params: &Value,
    interceptor: &Arc<Mutex<InterceptorState>>,
    outbound_tx: &mpsc::UnboundedSender<Message>,
    paced_tx: &mpsc::UnboundedSender<(tokio::time::Instant, Message)>,
    next_id: &Arc<AtomicU64>,
    load_events: &Arc<AtomicU64>,
    load_notify: &Arc<Notify>,
) {
    match method {
        "Page.loadEventFired" => {
            load_events.fetch_add(1, Ordering::SeqCst);
            load_notify.notify_waiters();
        }
        "Fetch.requestPaused" => {
            let Some(request_id) = params.get("requestId").and_then(Value::as_str) else {
                return;
            };
            let url = params
                .get("request")
                .and_then(|r| r.get("url"))
                .and_then(Value::as_str)
                .or_else(|| params.get("url").and_then(Value::as_str))
                .unwrap_or_default();
            let req_method = params
                .get("request")
                .and_then(|r| r.get("method"))
                .and_then(Value::as_str)
                .unwrap_or("GET");
            let resource_type = params.get("resourceType").and_then(Value::as_str);

            let decision = {
                let mut state = interceptor.lock().unwrap_or_else(|e| e.into_inner());
                decide_fetch_action(
                    request_id,
                    req_method,
                    url,
                    resource_type,
                    &mut state,
                    next_id,
                )
            };

            match decision {
                FetchDecision::Immediate(cmd) => {
                    if let Ok(raw) = serde_json::to_string(&cmd) {
                        let _ = outbound_tx.send(Message::Text(raw.into()));
                    }
                }
                FetchDecision::Paced {
                    release_at,
                    payload,
                } => {
                    if let Ok(raw) = serde_json::to_string(&payload) {
                        let _ = paced_tx.send((release_at, Message::Text(raw.into())));
                    }
                }
            }
        }
        "Runtime.exceptionThrown" => {
            let description = extract_exception_message(params);
            let mut state = interceptor.lock().unwrap_or_else(|e| e.into_inner());
            state.console_errors.push(description);
        }
        "Runtime.consoleAPICalled" => {
            let call_type = params
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if call_type == "error" || call_type == "assert" {
                let msg = extract_console_args_message(params);
                let mut state = interceptor.lock().unwrap_or_else(|e| e.into_inner());
                state.console_errors.push(msg);
            }
        }
        _ => {}
    }
}

fn decide_fetch_action(
    request_id: &str,
    req_method: &str,
    url: &str,
    resource_type: Option<&str>,
    state: &mut InterceptorState,
    next_id: &AtomicU64,
) -> FetchDecision {
    let id = next_id.fetch_add(1, Ordering::SeqCst);
    let (path, path_and_query) = extract_path_and_query(url);

    // 1. Immediately fulfill `/favicon.ico` with 204 empty body so pending favicon
    //    requests never stall deterministic virtual time.
    if path.eq_ignore_ascii_case("/favicon.ico") {
        return FetchDecision::Immediate(json!({
            "id": id,
            "method": "Fetch.fulfillRequest",
            "params": {
                "requestId": request_id,
                "responseCode": 204,
                "responseHeaders": [],
                "body": ""
            }
        }));
    }

    let is_target_origin = is_allowed_target_url(url, state.allowed_origin.as_deref());

    // 2. Check Mode-5 two-lane OrderedNetworkReplayer when active.
    //    Fail closed on `LaneOrderMismatch` and `LaneEmpty` (never fall through to live
    //    `Fetch.continueRequest`). Target-origin GET `Document` navigations pass through only
    //    when the recorded network tape contains no `Document` entries (i.e. API/subresource-only
    //    session mocks running against a live candidate app server).
    if let Some(replayer) = &mut state.ordered_replayer {
        let is_unrecorded_target_document = !replayer.has_recorded_documents()
            && is_target_origin
            && req_method.eq_ignore_ascii_case("GET")
            && resource_type.is_some_and(|rt| rt.trim().eq_ignore_ascii_case("document"));

        if !is_unrecorded_target_document {
            match replayer.dequeue_matching(req_method, url, resource_type) {
                NetworkReplayMatch::ExemptFavicon(_) => {
                    return FetchDecision::Immediate(json!({
                        "id": id,
                        "method": "Fetch.fulfillRequest",
                        "params": {
                            "requestId": request_id,
                            "responseCode": 204,
                            "responseHeaders": [],
                            "body": ""
                        }
                    }));
                }
                NetworkReplayMatch::Matched(sched) => {
                    state.network_responses_replayed += 1;
                    let encoded_body = BASE64_STANDARD.encode(sched.body_utf8.as_bytes());
                    let cmd = json!({
                        "id": id,
                        "method": "Fetch.fulfillRequest",
                        "params": {
                            "requestId": request_id,
                            "responseCode": sched.status,
                            "responseHeaders": [
                                { "name": "content-type", "value": sched.content_type },
                                { "name": "access-control-allow-origin", "value": "*" }
                            ],
                            "body": encoded_body
                        }
                    });
                    let now = tokio::time::Instant::now();
                    let epoch = *state.replay_schedule_epoch.get_or_insert(now);
                    let release_at = compute_paced_release_instant(
                        now,
                        epoch,
                        state.last_paced_release,
                        sched.scheduled_release_ms,
                        sched.pacing_delay_ms,
                    );
                    state.last_paced_release = Some(release_at);
                    return FetchDecision::Paced {
                        release_at,
                        payload: cmd,
                    };
                }
                NetworkReplayMatch::LaneOrderMismatch {
                    lane,
                    expected_url,
                    actual_url,
                } => {
                    state.unmatched_network_requests += 1;
                    state.network_replay_errors.push(format!(
                        "Mode-5 lane order mismatch in {lane:?}: expected '{expected_url}', got '{actual_url}'"
                    ));
                    return FetchDecision::Immediate(json!({
                        "id": id,
                        "method": "Fetch.failRequest",
                        "params": {
                            "requestId": request_id,
                            "errorReason": "BlockedByClient"
                        }
                    }));
                }
                NetworkReplayMatch::LaneEmpty { lane } => {
                    state.unmatched_network_requests += 1;
                    state.network_replay_errors.push(format!(
                        "Mode-5 lane {lane:?} empty: unexpected request '{req_method} {url}'"
                    ));
                    return FetchDecision::Immediate(json!({
                        "id": id,
                        "method": "Fetch.failRequest",
                        "params": {
                            "requestId": request_id,
                            "errorReason": "BlockedByClient"
                        }
                    }));
                }
            }
        }
    }

    // 3. Check recorded L7 stub map (exact URL, fragment-stripped URL, or target-origin path).
    let url_no_frag = url.split('#').next().unwrap_or(url);

    let matched_stub = state
        .stubs
        .get(url)
        .or_else(|| state.stubs.get(url_no_frag))
        .or_else(|| {
            if is_target_origin {
                state
                    .stubs
                    .get(&path_and_query)
                    .or_else(|| state.stubs.get(&path))
            } else {
                None
            }
        })
        .cloned();

    if let Some((status, body_utf8)) = matched_stub {
        let trimmed = body_utf8.trim_start();
        let content_type = if trimmed.starts_with('{') || trimmed.starts_with('[') {
            "application/json"
        } else {
            "text/plain; charset=utf-8"
        };
        let encoded_body = BASE64_STANDARD.encode(body_utf8.as_bytes());
        return FetchDecision::Immediate(json!({
            "id": id,
            "method": "Fetch.fulfillRequest",
            "params": {
                "requestId": request_id,
                "responseCode": status,
                "responseHeaders": [
                    { "name": "content-type", "value": content_type },
                    { "name": "access-control-allow-origin", "value": "*" }
                ],
                "body": encoded_body
            }
        }));
    }

    // 4. Continue target-origin / inline document requests.
    if is_target_origin {
        return FetchDecision::Immediate(json!({
            "id": id,
            "method": "Fetch.continueRequest",
            "params": {
                "requestId": request_id
            }
        }));
    }

    // 5. Block unrecorded external third-party egress and count the violation.
    state.unmatched_network_requests += 1;
    FetchDecision::Immediate(json!({
        "id": id,
        "method": "Fetch.failRequest",
        "params": {
            "requestId": request_id,
            "errorReason": "BlockedByClient"
        }
    }))
}

pub(crate) fn compute_paced_release_instant(
    now: tokio::time::Instant,
    epoch: tokio::time::Instant,
    last_release: Option<tokio::time::Instant>,
    scheduled_release_ms: u64,
    pacing_delay_ms: u64,
) -> tokio::time::Instant {
    let by_schedule = epoch + Duration::from_millis(scheduled_release_ms);
    let by_monotonic = match last_release {
        Some(prev) => prev + Duration::from_millis(pacing_delay_ms),
        None => now,
    };
    by_schedule.max(by_monotonic).max(now)
}

pub(crate) fn is_allowed_target_url(url: &str, allowed_origin: Option<&str>) -> bool {
    if url.starts_with("data:") || url.starts_with("about:") || url.starts_with("blob:") {
        return true;
    }
    // Allow strictly single-slash root-relative paths, never protocol-relative `//host` or `/\host`.
    if url.starts_with('/') && !url.starts_with("//") && !url.starts_with("/\\") {
        return true;
    }
    match (extract_origin(url), allowed_origin) {
        (Some(req_origin), Some(allowed)) => req_origin == allowed,
        _ => false,
    }
}

pub(crate) fn extract_origin(url: &str) -> Option<String> {
    let scheme_sep = url.find("://")?;
    let scheme = url[..scheme_sep].to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let rest = &url[scheme_sep + 3..];
    let authority_end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    let authority = rest[..authority_end].to_ascii_lowercase();
    if authority.is_empty()
        || authority.contains('@')
        || authority
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    Some(format!("{scheme}://{authority}"))
}

pub(crate) fn extract_path_and_query(url: &str) -> (String, String) {
    let no_frag = url.split('#').next().unwrap_or(url);
    if let Some(scheme_sep) = no_frag.find("://") {
        let rest = &no_frag[scheme_sep + 3..];
        if let Some(slash_idx) = rest.find('/') {
            let pq = &rest[slash_idx..];
            let path = pq.split('?').next().unwrap_or("/");
            return (path.to_string(), pq.to_string());
        }
        if let Some(q_idx) = rest.find('?') {
            let pq = format!("/{}", &rest[q_idx..]);
            return ("/".to_string(), pq);
        }
        return ("/".to_string(), "/".to_string());
    }

    if no_frag.starts_with('/') {
        let path = no_frag.split('?').next().unwrap_or("/");
        return (path.to_string(), no_frag.to_string());
    }

    (no_frag.to_string(), no_frag.to_string())
}

pub(crate) fn join_base_and_route(base_url: &str, route: &str) -> String {
    let trimmed_base = base_url.trim_end_matches('/');
    if route.is_empty() || route == "/" {
        format!("{trimmed_base}/")
    } else if route.starts_with('/') {
        format!("{trimmed_base}{route}")
    } else {
        format!("{trimmed_base}/{route}")
    }
}

fn extract_exception_message(params: &Value) -> String {
    if let Some(details) = params.get("exceptionDetails") {
        let text = details
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("Uncaught exception");
        let desc = details
            .get("exception")
            .and_then(|e| {
                e.get("description")
                    .and_then(Value::as_str)
                    .or_else(|| e.get("value").and_then(Value::as_str))
            })
            .unwrap_or_default();
        if desc.is_empty() {
            return text.to_string();
        }
        if desc.contains(text) {
            return desc.to_string();
        }
        return format!("{text}: {desc}");
    }
    params.to_string()
}

fn extract_console_args_message(params: &Value) -> String {
    let Some(args) = params.get("args").and_then(Value::as_array) else {
        return "console.error".to_string();
    };
    let mut parts = Vec::with_capacity(args.len());
    for arg in args {
        if let Some(s) = arg.get("value").and_then(Value::as_str) {
            parts.push(s.to_string());
        } else if let Some(desc) = arg.get("description").and_then(Value::as_str) {
            parts.push(desc.to_string());
        } else if let Some(val) = arg.get("value") {
            parts.push(val.to_string());
        }
    }
    if parts.is_empty() {
        "console.error".to_string()
    } else {
        parts.join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::Strategy;

    #[test]
    fn extract_origin_strictly_allows_http_and_https_only() {
        assert_eq!(
            extract_origin("http://127.0.0.1:3000/checkout?x=1#top"),
            Some("http://127.0.0.1:3000".to_string())
        );
        assert_eq!(
            extract_origin("HTTPS://App.Example.COM:8443/path"),
            Some("https://app.example.com:8443".to_string())
        );

        for rejected in [
            "file:///etc/passwd",
            "file://localhost/etc/passwd",
            "javascript:alert(1)",
            "javascript://comment/%0aalert(1)",
            "data:text/html,<script>alert(1)</script>",
            "data://text/html,hi",
            "blob:http://127.0.0.1:3000/1234",
            "blob://127.0.0.1:3000/1234",
            "ws://127.0.0.1:9222/devtools/browser/1",
            "wss://evil.example/socket",
            "ftp://evil.example/file",
            "chrome://settings",
            "http://",
            "https://",
            "http://127.0.0.1:3000@evil.example/path",
            "http://127.0.0.1:3000 evil.example/path",
            "http://127.0.0.1:3000\r\nHost: evil.example",
        ] {
            assert_eq!(
                extract_origin(rejected),
                None,
                "extract_origin must reject '{rejected}'"
            );
        }
    }

    #[test]
    fn is_allowed_target_url_rejects_protocol_relative_and_disallowed_schemes() {
        let allowed = Some("http://127.0.0.1:4100");
        assert!(is_allowed_target_url("/", allowed));
        assert!(is_allowed_target_url("/api/pricing?qty=2", allowed));
        assert!(is_allowed_target_url(
            "http://127.0.0.1:4100/app.js",
            allowed
        ));
        assert!(is_allowed_target_url("about:blank", allowed));

        for rejected in [
            "//evil.example/steal.js",
            "///evil.example/steal.js",
            "/\\evil.example/steal.js",
            "https://evil.example/steal.js",
            "http://127.0.0.1:4101/other-port",
            "file:///etc/passwd",
            "ws://127.0.0.1:4100/ws",
            "javascript:alert(1)",
        ] {
            assert!(
                !is_allowed_target_url(rejected, allowed),
                "is_allowed_target_url must reject '{rejected}'"
            );
        }
    }

    #[test]
    fn compute_paced_release_instant_preserves_scheduled_release_ms_and_monotonic_gaps() {
        let t0 = tokio::time::Instant::now();

        // Burst of 4 requests arriving simultaneously at t0 with 5ms spacing:
        // must schedule at t0+0ms, t0+5ms, t0+10ms, t0+15ms (NOT all at t0+5ms!).
        let r0 = compute_paced_release_instant(t0, t0, None, 0, 0);
        let r1 = compute_paced_release_instant(t0, t0, Some(r0), 5, 5);
        let r2 = compute_paced_release_instant(t0, t0, Some(r1), 10, 5);
        let r3 = compute_paced_release_instant(t0, t0, Some(r2), 15, 5);

        assert_eq!(r0, t0);
        assert_eq!(r1, t0 + Duration::from_millis(5));
        assert_eq!(r2, t0 + Duration::from_millis(10));
        assert_eq!(r3, t0 + Duration::from_millis(15));

        // Burst after idle gap (t = t0 + 100ms): first releases at t0+100ms, second at t0+105ms.
        let t_idle = t0 + Duration::from_millis(100);
        let r4 = compute_paced_release_instant(t_idle, t0, Some(r3), 20, 5);
        let r5 = compute_paced_release_instant(t_idle, t0, Some(r4), 25, 5);
        assert_eq!(r4, t_idle);
        assert_eq!(r5, t_idle + Duration::from_millis(5));
    }

    proptest::proptest! {
        #[test]
        fn extract_origin_rejects_arbitrary_non_http_schemes(
            scheme in "[a-zA-Z][a-zA-Z0-9+.-]{0,12}".prop_filter("non-http(s)", |s| {
                !s.eq_ignore_ascii_case("http") && !s.eq_ignore_ascii_case("https")
            }),
            host in "[a-z0-9.-]{1,24}",
        ) {
            let url = format!("{scheme}://{host}/path");
            proptest::prop_assert_eq!(extract_origin(&url), None);
        }

        #[test]
        fn is_allowed_target_url_always_rejects_protocol_relative_and_backslash_prefixes(
            suffix in ".{0,64}",
        ) {
            let allowed = Some("http://127.0.0.1:4100");
            let double_slash = format!("//{suffix}");
            let slash_backslash = format!("/\\{suffix}");
            proptest::prop_assert!(!is_allowed_target_url(&double_slash, allowed));
            proptest::prop_assert!(!is_allowed_target_url(&slash_backslash, allowed));
        }
    }
}
