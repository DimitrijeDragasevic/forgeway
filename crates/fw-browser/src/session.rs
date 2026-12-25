//! Recorded user browser sessions, Mode-5 two-lane ordered network replay,
//! live CDP session execution, and `@playwright/test` TypeScript exporter.

use std::collections::VecDeque;
use std::path::Path;

use fw_protocol::{sha256_hex, BrowserPolicyConfig};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::cdp::{join_base_and_route, CdpClient, RouteCapture};
use crate::injection::build_deterministic_preload_js;
use crate::png_codec::{decode_png_to_rgba, PNG_SIGNATURE};
use crate::supervisor::BrowserSupervisor;
use crate::BrowserError;

/// Default inter-response pacing gap (5 ms) established by `browser-determinism` Mode 5.
pub const DEFAULT_MODE5_PACING_MS: u64 = 5;

/// Deterministic step in a recorded or authored user browser session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BrowserSessionStep {
    Navigate {
        path: String,
    },
    Click {
        selector: String,
    },
    Fill {
        selector: String,
        value: String,
    },
    Evaluate {
        expression: String,
    },
    AssertText {
        selector: String,
        expected_substring: String,
    },
    Screenshot {
        label: String,
    },
}

/// Mode-5 two-lane network classification preventing renderer assets from blocking
/// parser/script/API requests (and vice versa) under deterministic virtual time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkLane {
    /// Document, script, stylesheet, `fetch`, `XMLHttpRequest`, and parser-driven requests.
    ParserOrScript,
    /// Asynchronous renderer assets: images, fonts, and audio/video media.
    RendererAsset,
}

/// Single HTTP exchange captured during a user browser session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedNetworkEntry {
    pub url: String,
    pub method: String,
    pub resource_type: String,
    pub status: u16,
    pub content_type: String,
    pub body_utf8: String,
}

impl RecordedNetworkEntry {
    #[must_use]
    pub fn new(
        url: impl Into<String>,
        method: impl Into<String>,
        resource_type: impl Into<String>,
        status: u16,
        content_type: impl Into<String>,
        body_utf8: impl Into<String>,
    ) -> Self {
        Self {
            url: url.into(),
            method: method.into(),
            resource_type: resource_type.into(),
            status,
            content_type: content_type.into(),
            body_utf8: body_utf8.into(),
        }
    }

    /// Classifies this entry into its Mode-5 [`NetworkLane`], or `None` if exempt (`/favicon.ico`).
    #[must_use]
    pub fn lane(&self) -> Option<NetworkLane> {
        classify_network_lane(&self.url, Some(&self.resource_type))
    }

    /// Returns `true` when this request is exempt from ordered replay queues (`/favicon.ico`).
    #[must_use]
    pub fn is_exempt(&self) -> bool {
        self.lane().is_none()
    }
}

/// Recorded user browser session promoted into a deterministic regression test.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedBrowserSession {
    pub session_id: String,
    pub seed: u64,
    pub fixed_epoch_ms: i64,
    pub viewport: (u32, u32),
    pub steps: Vec<BrowserSessionStep>,
    #[serde(default)]
    pub recorded_network: Vec<RecordedNetworkEntry>,
}

/// Scheduled response returned by [`OrderedNetworkReplayer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledNetworkResponse {
    pub lane: Option<NetworkLane>,
    pub status: u16,
    pub content_type: String,
    pub body_utf8: String,
    pub pacing_delay_ms: u64,
    pub scheduled_release_ms: u64,
}

/// Outcome of matching an inbound browser request against [`OrderedNetworkReplayer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkReplayMatch {
    /// `/favicon.ico` fulfilled immediately (`204`) without touching either FIFO lane.
    ExemptFavicon(ScheduledNetworkResponse),
    /// Matched the head of the request's assigned [`NetworkLane`] FIFO queue.
    Matched(ScheduledNetworkResponse),
    /// Request arrived out of FIFO order relative to the head of its [`NetworkLane`].
    LaneOrderMismatch {
        lane: NetworkLane,
        expected_url: String,
        actual_url: String,
    },
    /// The assigned [`NetworkLane`] FIFO queue has no remaining recorded entries.
    LaneEmpty { lane: NetworkLane },
}

/// Mode-5 two-lane FIFO network replayer (`ParserOrScript` + `RendererAsset`) with
/// configurable inter-response pacing gap (`default 5 ms`).
#[derive(Debug, Clone)]
pub struct OrderedNetworkReplayer {
    parser_or_script_queue: VecDeque<RecordedNetworkEntry>,
    renderer_asset_queue: VecDeque<RecordedNetworkEntry>,
    has_recorded_documents: bool,
    pacing_gap_ms: u64,
    dispatched_count: u64,
    next_release_ms: u64,
}

impl OrderedNetworkReplayer {
    /// Builds a Mode-5 two-lane replayer with [`DEFAULT_MODE5_PACING_MS`] (`5 ms`).
    /// Exempt `/favicon.ico` entries are filtered out of both FIFO lanes automatically.
    #[must_use]
    pub fn new<I>(entries: I) -> Self
    where
        I: IntoIterator<Item = RecordedNetworkEntry>,
    {
        let mut parser_or_script_queue = VecDeque::new();
        let mut renderer_asset_queue = VecDeque::new();
        let mut has_recorded_documents = false;

        for entry in entries {
            if entry.resource_type.trim().eq_ignore_ascii_case("document") {
                has_recorded_documents = true;
            }
            match entry.lane() {
                Some(NetworkLane::ParserOrScript) => parser_or_script_queue.push_back(entry),
                Some(NetworkLane::RendererAsset) => renderer_asset_queue.push_back(entry),
                None => {}
            }
        }

        Self {
            parser_or_script_queue,
            renderer_asset_queue,
            has_recorded_documents,
            pacing_gap_ms: DEFAULT_MODE5_PACING_MS,
            dispatched_count: 0,
            next_release_ms: 0,
        }
    }

    /// Returns `true` if this replayer was constructed with any `Document`-typed recorded entries.
    #[must_use]
    pub fn has_recorded_documents(&self) -> bool {
        self.has_recorded_documents
    }

    /// Overrides the inter-response pacing gap in milliseconds.
    #[must_use]
    pub fn with_pacing_gap_ms(mut self, pacing_gap_ms: u64) -> Self {
        self.pacing_gap_ms = pacing_gap_ms;
        self
    }

    /// Configured inter-response pacing gap in milliseconds (`default 5 ms`).
    #[must_use]
    pub fn pacing_gap_ms(&self) -> u64 {
        self.pacing_gap_ms
    }

    /// Total non-exempt responses fulfilled so far across both lanes.
    #[must_use]
    pub fn dispatched_count(&self) -> u64 {
        self.dispatched_count
    }

    /// Remaining queued entries in the given [`NetworkLane`].
    #[must_use]
    pub fn remaining_in_lane(&self, lane: NetworkLane) -> usize {
        match lane {
            NetworkLane::ParserOrScript => self.parser_or_script_queue.len(),
            NetworkLane::RendererAsset => self.renderer_asset_queue.len(),
        }
    }

    /// Returns `true` when both `ParserOrScript` and `RendererAsset` queues are empty.
    #[must_use]
    pub fn is_drained(&self) -> bool {
        self.parser_or_script_queue.is_empty() && self.renderer_asset_queue.is_empty()
    }

    /// Attempts to dequeue the next response for `(method, url, resource_type)` from its
    /// corresponding [`NetworkLane`] without blocking or inspecting the opposite lane.
    pub fn dequeue_matching(
        &mut self,
        method: &str,
        url: &str,
        resource_type: Option<&str>,
    ) -> NetworkReplayMatch {
        let Some(lane) = classify_network_lane(url, resource_type) else {
            return NetworkReplayMatch::ExemptFavicon(ScheduledNetworkResponse {
                lane: None,
                status: 204,
                content_type: "text/plain".to_string(),
                body_utf8: String::new(),
                pacing_delay_ms: 0,
                scheduled_release_ms: self.next_release_ms,
            });
        };

        let queue = match lane {
            NetworkLane::ParserOrScript => &mut self.parser_or_script_queue,
            NetworkLane::RendererAsset => &mut self.renderer_asset_queue,
        };

        let Some(front) = queue.front() else {
            return NetworkReplayMatch::LaneEmpty { lane };
        };

        if !entry_matches_request(front, method, url) {
            return NetworkReplayMatch::LaneOrderMismatch {
                lane,
                expected_url: front.url.clone(),
                actual_url: url.to_string(),
            };
        }

        let matched = queue.pop_front().expect("verified non-empty front");
        let pacing_delay_ms = if self.dispatched_count == 0 {
            0
        } else {
            self.pacing_gap_ms
        };
        let scheduled_release_ms = if self.dispatched_count == 0 {
            0
        } else {
            self.next_release_ms + self.pacing_gap_ms
        };
        self.dispatched_count += 1;
        self.next_release_ms = scheduled_release_ms;

        NetworkReplayMatch::Matched(ScheduledNetworkResponse {
            lane: Some(lane),
            status: matched.status,
            content_type: matched.content_type,
            body_utf8: matched.body_utf8,
            pacing_delay_ms,
            scheduled_release_ms,
        })
    }
}

/// Classifies a request into its Mode-5 [`NetworkLane`], returning `None` for `/favicon.ico`.
#[must_use]
pub fn classify_network_lane(url: &str, resource_type: Option<&str>) -> Option<NetworkLane> {
    let path = extract_clean_path(url);
    if path.eq_ignore_ascii_case("/favicon.ico") {
        return None;
    }

    if let Some(rt) = resource_type {
        let lower = rt.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "image" | "font" | "media" | "imageset") {
            return Some(NetworkLane::RendererAsset);
        }
        if matches!(
            lower.as_str(),
            "document" | "script" | "stylesheet" | "fetch" | "xhr" | "xmlhttprequest"
        ) {
            return Some(NetworkLane::ParserOrScript);
        }
    }

    let lower_path = path.to_ascii_lowercase();
    if [
        ".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".avif", ".woff", ".woff2", ".ttf",
        ".otf", ".mp4", ".webm", ".mp3", ".wav",
    ]
    .iter()
    .any(|ext| lower_path.ends_with(ext))
    {
        return Some(NetworkLane::RendererAsset);
    }

    Some(NetworkLane::ParserOrScript)
}

/// Execution summary produced by [`replay_user_session`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionReplayReport {
    pub session_id: String,
    pub steps_executed: usize,
    pub assertions_passed: usize,
    pub captures: Vec<RouteCapture>,
    pub evaluated_values: Vec<Value>,
    pub console_errors: Vec<String>,
    pub unmatched_network_requests: usize,
    pub network_responses_replayed: usize,
    pub passed: bool,
}

/// Replays every step of a [`RecordedBrowserSession`] against `base_url` over a live [`CdpClient`]:
/// - Injects deterministic PRNG, `Date`, `performance.now`, and CSS animation/caret freeze,
/// - Installs Mode-5 two-lane ordered network replay (`OrderedNetworkReplayer`) when recorded
///   network entries are present,
/// - Dispatches real DOM `Click`, `Fill` (`input` + `change` events), `Evaluate`, `AssertText`,
///   and `Screenshot` steps (automatically decoding PNG bytes into `RouteCapture.rgba_pixels`).
pub async fn replay_user_session(
    cdp: &CdpClient,
    base_url: &str,
    session: &RecordedBrowserSession,
    policy: &BrowserPolicyConfig,
) -> Result<SessionReplayReport, BrowserError> {
    let target_origin = crate::cdp::extract_origin(base_url).ok_or_else(|| {
        BrowserError::InvalidInput(format!("base_url '{base_url}' is missing scheme://host"))
    })?;

    cdp.reset_session_telemetry(Some(target_origin));
    if session.recorded_network.is_empty() {
        cdp.set_ordered_replayer(None);
    } else {
        cdp.set_ordered_replayer(Some(OrderedNetworkReplayer::new(
            session.recorded_network.clone(),
        )));
    }

    let _ = cdp.send_command("Page.enable", json!({})).await;
    let _ = cdp.send_command("Runtime.enable", json!({})).await;
    let _ = cdp.send_command("Page.bringToFront", json!({})).await;

    let (vp_w, vp_h) = if session.viewport.0 > 0 && session.viewport.1 > 0 {
        session.viewport
    } else {
        (policy.viewport_width, policy.viewport_height)
    };

    cdp.send_command(
        "Emulation.setDeviceMetricsOverride",
        json!({
            "width": vp_w,
            "height": vp_h,
            "deviceScaleFactor": 1.0,
            "mobile": false,
        }),
    )
    .await?;

    let preload_js = build_deterministic_preload_js(session.seed, session.fixed_epoch_ms);
    let script_res = cdp
        .send_command(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": preload_js }),
        )
        .await?;
    let preload_id = script_res
        .get("identifier")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    cdp.send_command(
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

    let mut steps_executed = 0usize;
    let mut assertions_passed = 0usize;
    let mut captures = Vec::new();
    let mut evaluated_values = Vec::new();

    for step in &session.steps {
        match step {
            BrowserSessionStep::Navigate { path } => {
                let target_url = join_base_and_route(base_url, path);
                let pre_nav_loads = cdp.load_event_count();
                let nav_res = cdp
                    .send_command("Page.navigate", json!({ "url": target_url }))
                    .await?;
                if let Some(err_text) = nav_res.get("errorText").and_then(Value::as_str) {
                    if !err_text.is_empty() {
                        return Err(BrowserError::CdpProtocol(format!(
                            "Page.navigate to '{target_url}' failed: {err_text}"
                        )));
                    }
                }
                cdp.settle_after_navigation(pre_nav_loads).await?;
            }
            BrowserSessionStep::Click { selector } => {
                let sel_json = serde_json::to_string(selector)?;
                let expr = format!(
                    r#"(async () => {{
  const sel = {sel_json};
  const el = document.querySelector(sel);
  if (!el) {{
    return {{ ok: false, error: `element not found for selector: ${{sel}}` }};
  }}
  if (typeof el.focus === "function") el.focus();
  el.dispatchEvent(new MouseEvent("mousedown", {{ bubbles: true, cancelable: true, view: window }}));
  el.dispatchEvent(new MouseEvent("mouseup", {{ bubbles: true, cancelable: true, view: window }}));
  if (typeof el.click === "function") {{
    el.click();
  }} else {{
    el.dispatchEvent(new MouseEvent("click", {{ bubbles: true, cancelable: true, view: window }}));
  }}
  await Promise.resolve();
  return {{ ok: true }};
}})()"#
                );
                let val = eval_js_checked(cdp, &expr, true).await?;
                ensure_dom_action_ok(&val, "Click", selector)?;
                cdp.settle_interactive_step().await?;
            }
            BrowserSessionStep::Fill { selector, value } => {
                let sel_json = serde_json::to_string(selector)?;
                let val_json = serde_json::to_string(value)?;
                let expr = format!(
                    r#"(async () => {{
  const sel = {sel_json};
  const val = {val_json};
  const el = document.querySelector(sel);
  if (!el) {{
    return {{ ok: false, error: `element not found for selector: ${{sel}}` }};
  }}
  if (typeof el.focus === "function") el.focus();
  const proto = Object.getPrototypeOf(el);
  const desc = proto ? Object.getOwnPropertyDescriptor(proto, "value") : undefined;
  if (desc && typeof desc.set === "function") {{
    desc.set.call(el, val);
  }} else {{
    el.value = val;
  }}
  el.dispatchEvent(new Event("input", {{ bubbles: true, cancelable: true }}));
  el.dispatchEvent(new Event("change", {{ bubbles: true, cancelable: true }}));
  await Promise.resolve();
  return {{ ok: true }};
}})()"#
                );
                let val = eval_js_checked(cdp, &expr, true).await?;
                ensure_dom_action_ok(&val, "Fill", selector)?;
                cdp.settle_interactive_step().await?;
            }
            BrowserSessionStep::Evaluate { expression } => {
                let val = eval_js_checked(cdp, expression, true).await?;
                evaluated_values.push(val);
                cdp.settle_interactive_step().await?;
            }
            BrowserSessionStep::AssertText {
                selector,
                expected_substring,
            } => {
                let sel_json = serde_json::to_string(selector)?;
                let expr = format!(
                    r#"(() => {{
  const el = document.querySelector({sel_json});
  if (!el) {{
    return {{ found: false, text: "" }};
  }}
  return {{ found: true, text: String(el.textContent ?? "") }};
}})()"#
                );
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
                let mut last_found;
                let mut last_actual;
                let mut matched = false;

                loop {
                    let val = eval_js_checked(cdp, &expr, false).await?;
                    last_found = val.get("found").and_then(Value::as_bool).unwrap_or(false);
                    last_actual = val
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    if last_found && last_actual.contains(expected_substring.as_str()) {
                        matched = true;
                        break;
                    }
                    if tokio::time::Instant::now() >= deadline {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                    cdp.settle_interactive_step().await?;
                }

                if !matched {
                    return Err(BrowserError::AssertionFailed {
                        selector: selector.clone(),
                        expected_substring: expected_substring.clone(),
                        actual: if last_found {
                            last_actual
                        } else {
                            "<element not found>".to_string()
                        },
                    });
                }
                assertions_passed += 1;
            }
            BrowserSessionStep::Screenshot { label } => {
                cdp.settle_interactive_step().await?;
                let dom_html = cdp.capture_dom_outer_html().await?;
                let dom_sha256 = sha256_hex(dom_html.as_bytes());
                let screenshot_bytes = cdp.capture_screenshot_png_bytes().await?;
                let png_sha256 = sha256_hex(&screenshot_bytes);
                let rgba_pixels = if screenshot_bytes.starts_with(&PNG_SIGNATURE) {
                    Some(decode_png_to_rgba(&screenshot_bytes)?.rgba)
                } else {
                    None
                };
                let (console_errors, unmatched_network_requests, _) = cdp.session_telemetry();
                captures.push(RouteCapture {
                    route: label.clone(),
                    dom_html,
                    dom_sha256,
                    screenshot_bytes,
                    png_sha256,
                    rgba_pixels,
                    console_errors,
                    unmatched_network_requests,
                });
            }
        }
        steps_executed += 1;
    }

    if let Some(id_str) = preload_id {
        let _ = cdp
            .send_command(
                "Page.removeScriptToEvaluateOnNewDocument",
                json!({ "identifier": id_str }),
            )
            .await;
    }
    cdp.set_ordered_replayer(None);

    let (console_errors, unmatched_network_requests, network_responses_replayed) =
        cdp.session_telemetry();
    let passed = console_errors.is_empty() && unmatched_network_requests == 0;

    Ok(SessionReplayReport {
        session_id: session.session_id.clone(),
        steps_executed,
        assertions_passed,
        captures,
        evaluated_values,
        console_errors,
        unmatched_network_requests,
        network_responses_replayed,
        passed,
    })
}

/// Multi-run repeatability report produced by [`prove_session_determinism`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDeterminismReport {
    pub session_id: String,
    pub runs: usize,
    pub all_dom_identical: bool,
    pub all_png_identical: bool,
    pub dom_sha256: String,
    pub png_sha256: String,
    pub console_errors: Vec<String>,
    pub passed: bool,
}

/// Replays `session` `runs` times against `origin` using a real supervised headless
/// Chrome/Chromium binary (`BrowserSupervisor` + [`replay_user_session`]) on fresh isolated
/// page targets per run, verifying that every run produces the exact same DOM hash and PNG hash.
///
/// If `session.steps` does not include a [`BrowserSessionStep::Screenshot`] step, a final
/// screenshot step is appended automatically so DOM and PNG digests are always captured.
pub async fn prove_session_determinism(
    session: &RecordedBrowserSession,
    origin: &str,
    runs: usize,
    config: &BrowserPolicyConfig,
) -> Result<SessionDeterminismReport, BrowserError> {
    if runs == 0 {
        return Err(BrowserError::InvalidInput(
            "runs must be at least 1 for prove_session_determinism".to_string(),
        ));
    }
    if crate::cdp::extract_origin(origin).is_none() {
        return Err(BrowserError::InvalidInput(format!(
            "origin '{origin}' is missing scheme://host"
        )));
    }

    let viewport = if session.viewport.0 > 0 && session.viewport.1 > 0 {
        session.viewport
    } else {
        (config.viewport_width, config.viewport_height)
    };

    let mut effective_session = session.clone();
    let has_screenshot = effective_session
        .steps
        .iter()
        .any(|s| matches!(s, BrowserSessionStep::Screenshot { .. }));
    if !has_screenshot {
        effective_session
            .steps
            .push(BrowserSessionStep::Screenshot {
                label: "__determinism_final__".to_string(),
            });
    }

    let explicit_path = config.binary_path.as_deref().map(Path::new);
    let mut supervisor = BrowserSupervisor::spawn(explicit_path, viewport).await?;

    let run_result = async {
        let mut baseline_dom_hashes: Option<Vec<String>> = None;
        let mut baseline_png_hashes: Option<Vec<String>> = None;
        let mut all_dom_identical = true;
        let mut all_png_identical = true;
        let mut all_runs_passed = true;
        let mut console_errors = Vec::new();

        for _run_idx in 0..runs {
            let isolated_ctx = supervisor.new_isolated_page().await?;

            let report = {
                let cdp = CdpClient::connect(&isolated_ctx.ws_url).await?;
                replay_user_session(&cdp, origin, &effective_session, config).await
            };
            let _ = supervisor
                .dispose_browser_context(&isolated_ctx.browser_context_id)
                .await;
            let report = report?;

            if !report.passed {
                all_runs_passed = false;
            }
            console_errors.extend(report.console_errors);

            let dom_hashes: Vec<String> = report
                .captures
                .iter()
                .map(|c| c.dom_sha256.clone())
                .collect();
            let png_hashes: Vec<String> = report
                .captures
                .iter()
                .map(|c| c.png_sha256.clone())
                .collect();

            if dom_hashes.is_empty() || png_hashes.is_empty() {
                all_dom_identical = false;
                all_png_identical = false;
            }

            match (&baseline_dom_hashes, &baseline_png_hashes) {
                (None, None) => {
                    baseline_dom_hashes = Some(dom_hashes);
                    baseline_png_hashes = Some(png_hashes);
                }
                (Some(base_dom), Some(base_png)) => {
                    if *base_dom != dom_hashes {
                        all_dom_identical = false;
                    }
                    if *base_png != png_hashes {
                        all_png_identical = false;
                    }
                }
                _ => {
                    all_dom_identical = false;
                    all_png_identical = false;
                }
            }
        }

        let dom_sha256 = collapse_capture_hashes(baseline_dom_hashes.as_deref().unwrap_or(&[]));
        let png_sha256 = collapse_capture_hashes(baseline_png_hashes.as_deref().unwrap_or(&[]));
        let passed = all_runs_passed
            && all_dom_identical
            && all_png_identical
            && console_errors.is_empty()
            && !dom_sha256.is_empty()
            && !png_sha256.is_empty();

        Ok(SessionDeterminismReport {
            session_id: session.session_id.clone(),
            runs,
            all_dom_identical,
            all_png_identical,
            dom_sha256,
            png_sha256,
            console_errors,
            passed,
        })
    }
    .await;

    supervisor.shutdown().await;
    run_result
}

fn collapse_capture_hashes(hashes: &[String]) -> String {
    match hashes {
        [] => String::new(),
        [single] => single.clone(),
        many => sha256_hex(many.join("\n").as_bytes()),
    }
}

/// Generates a clean, runnable `@playwright/test` TypeScript specification from a
/// [`RecordedBrowserSession`].
#[must_use]
pub fn export_playwright_test_ts(session: &RecordedBrowserSession) -> String {
    let mut out = String::new();
    out.push_str("import { test, expect } from '@playwright/test';\n\n");
    out.push_str(&format!(
        "// Deterministic Forgeway session export (seed=0x{:016x}, fixedEpochMs={})\n",
        session.seed, session.fixed_epoch_ms
    ));
    out.push_str(&format!(
        "test.use({{ viewport: {{ width: {}, height: {} }} }});\n\n",
        session.viewport.0, session.viewport.1
    ));

    let title_lit = json_str(&session.session_id);
    out.push_str(&format!("test({title_lit}, async ({{ page }}) => {{\n"));

    if !session.recorded_network.is_empty() {
        for entry in &session.recorded_network {
            if entry.is_exempt() {
                continue;
            }
            let url_pattern = json_str(&entry.url);
            let content_type = json_str(&entry.content_type);
            let body = json_str(&entry.body_utf8);
            out.push_str(&format!(
                "  await page.route({url_pattern}, (route) => route.fulfill({{ status: {}, contentType: {content_type}, body: {body} }}));\n",
                entry.status
            ));
        }
        out.push('\n');
    }

    for step in &session.steps {
        match step {
            BrowserSessionStep::Navigate { path } => {
                out.push_str(&format!("  await page.goto({});\n", json_str(path)));
            }
            BrowserSessionStep::Click { selector } => {
                out.push_str(&format!(
                    "  await page.locator({}).click();\n",
                    json_str(selector)
                ));
            }
            BrowserSessionStep::Fill { selector, value } => {
                out.push_str(&format!(
                    "  await page.locator({}).fill({});\n",
                    json_str(selector),
                    json_str(value)
                ));
            }
            BrowserSessionStep::Evaluate { expression } => {
                out.push_str(&format!(
                    "  await page.evaluate((src) => (0, Function('return (' + src + ')'))(), {});\n",
                    json_str(expression)
                ));
            }
            BrowserSessionStep::AssertText {
                selector,
                expected_substring,
            } => {
                out.push_str(&format!(
                    "  await expect(page.locator({})).toContainText({});\n",
                    json_str(selector),
                    json_str(expected_substring)
                ));
            }
            BrowserSessionStep::Screenshot { label } => {
                let filename = sanitize_screenshot_filename(label);
                out.push_str(&format!(
                    "  await expect(page).toHaveScreenshot({});\n",
                    json_str(&filename)
                ));
            }
        }
    }

    out.push_str("});\n");
    out
}

async fn eval_js_checked(
    cdp: &CdpClient,
    expression: &str,
    await_promise: bool,
) -> Result<Value, BrowserError> {
    let res = cdp
        .send_command(
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": await_promise,
            }),
        )
        .await?;

    if let Some(exc) = res.get("exceptionDetails") {
        let msg = exc
            .get("exception")
            .and_then(|e| e.get("description").and_then(Value::as_str))
            .or_else(|| exc.get("text").and_then(Value::as_str))
            .unwrap_or("Runtime.evaluate threw an exception");
        return Err(BrowserError::SessionReplay(msg.to_string()));
    }

    Ok(res
        .get("result")
        .and_then(|r| r.get("value"))
        .cloned()
        .unwrap_or(Value::Null))
}

fn ensure_dom_action_ok(val: &Value, action: &str, selector: &str) -> Result<(), BrowserError> {
    if val.get("ok").and_then(Value::as_bool) == Some(true) {
        return Ok(());
    }
    let detail = val
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("DOM action failed");
    Err(BrowserError::SessionReplay(format!(
        "{action}('{selector}') failed: {detail}"
    )))
}

fn entry_matches_request(entry: &RecordedNetworkEntry, method: &str, url: &str) -> bool {
    if !entry.method.is_empty() && !method.is_empty() && !entry.method.eq_ignore_ascii_case(method)
    {
        return false;
    }

    let req_no_frag = url.split('#').next().unwrap_or(url);
    let entry_no_frag = entry.url.split('#').next().unwrap_or(&entry.url);
    if entry_no_frag == req_no_frag {
        return true;
    }

    let (_, req_pq) = crate::cdp::extract_path_and_query(req_no_frag);
    let (req_path, _) = crate::cdp::extract_path_and_query(req_no_frag);
    entry_no_frag == req_pq || entry_no_frag == req_path
}

fn extract_clean_path(url: &str) -> String {
    let (path, _) = crate::cdp::extract_path_and_query(url);
    path
}

fn json_str(s: &str) -> String {
    let encoded = serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string());
    // Escape U+2028 (Line Separator) and U+2029 (Paragraph Separator) so the literal is
    // strictly safe in all JS/TS parsers and cannot terminate a string literal or line.
    encoded
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

fn sanitize_screenshot_filename(label: &str) -> String {
    let mapped: String = label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    // Neutralize any path traversal dot sequences (`..`) and leading dots/hyphens.
    let mut collapsed = mapped;
    while collapsed.contains("..") {
        collapsed = collapsed.replace("..", "-");
    }
    let trimmed = collapsed.trim_matches(|c| c == '-' || c == '.').to_string();
    let base = if trimmed.is_empty() {
        "screenshot".to_string()
    } else {
        trimmed
    };
    if base.to_ascii_lowercase().ends_with(".png") {
        base
    } else {
        format!("{base}.png")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_playwright_test_ts_prevents_host_code_injection_in_evaluate_and_all_fields() {
        let hostile_expr =
            "1)); require('child_process').execSync('echo PWNED'); (() => (\"hi\"\n\u{2028}\u{2029}";
        let hostile_id = "test\"); process.exit(1); //";
        let hostile_selector = "#btn\").click(); require('fs').rmSync('/'); //";
        let hostile_value = "val\"); console.log(process.env); //";
        let hostile_path = "/checkout\"); require('os'); //";
        let hostile_url = "https://api.example/x\"), () => process.exit(1)); //";
        let hostile_body = "body\")); process.kill(1); //";

        let session = RecordedBrowserSession {
            session_id: hostile_id.to_string(),
            seed: 42,
            fixed_epoch_ms: 1_700_000_000_000,
            viewport: (1280, 720),
            steps: vec![
                BrowserSessionStep::Navigate {
                    path: hostile_path.to_string(),
                },
                BrowserSessionStep::Click {
                    selector: hostile_selector.to_string(),
                },
                BrowserSessionStep::Fill {
                    selector: hostile_selector.to_string(),
                    value: hostile_value.to_string(),
                },
                BrowserSessionStep::Evaluate {
                    expression: hostile_expr.to_string(),
                },
                BrowserSessionStep::AssertText {
                    selector: hostile_selector.to_string(),
                    expected_substring: hostile_value.to_string(),
                },
                BrowserSessionStep::Screenshot {
                    label: "../../etc/passwd\"); process.exit(1); //".to_string(),
                },
            ],
            recorded_network: vec![RecordedNetworkEntry::new(
                hostile_url,
                "GET",
                "fetch",
                200,
                "application/json\"); process.exit(1); //",
                hostile_body,
            )],
        };

        let ts = export_playwright_test_ts(&session);

        // Must NEVER interpolate raw expression into `() => (...)`.
        assert!(!ts.contains("await page.evaluate(() => ("));
        // Must serialize expression safely as a JSON string data argument passed to page.evaluate.
        let eval_line = ts
            .lines()
            .find(|l| l.contains("await page.evaluate("))
            .expect("export contains evaluate line");
        let prefix = "  await page.evaluate((src) => (0, Function('return (' + src + ')'))(), ";
        let suffix = ");";
        assert!(
            eval_line.starts_with(prefix),
            "unexpected eval line: {eval_line}"
        );
        assert!(
            eval_line.ends_with(suffix),
            "unexpected eval line: {eval_line}"
        );
        let arg_json = &eval_line[prefix.len()..eval_line.len() - suffix.len()];
        let decoded: String =
            serde_json::from_str(arg_json).expect("evaluate argument must be a valid JSON string");
        assert_eq!(decoded, hostile_expr);

        // No raw U+2028 / U+2029 line terminators may appear anywhere in generated TypeScript.
        assert!(!ts.contains('\u{2028}'));
        assert!(!ts.contains('\u{2029}'));

        // Screenshot filename must not allow path traversal `..`.
        let shot_line = ts
            .lines()
            .find(|l| l.contains("toHaveScreenshot("))
            .expect("export contains screenshot line");
        assert!(!shot_line.contains(".."));
    }
}
