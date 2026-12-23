//! Air-gapped single-binary Web Console and installable PWA (`makefast ui`),
//! including interactive alarm acknowledgement, PR human approval/rejection,
//! CoW fork teardown, and PWA Web Push notification subscriptions.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Body, Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use mf_gate::SignedChangeLogEntry;
use mf_protocol::{
    now_utc_rfc3339, AutoMeasureRequest, AutoMeasureResponse, AwsEmulatorStatus,
    AwsLiveDeploymentOverview, CiInitRequest, CiInitResponse, CiOptimizationReport,
    CiOptimizationRequest, ConsolePrApproval, DashboardSnapshot, ExportProfileTestsRequest,
    ExportProfileTestsResponse, FeatureComparisonProfile, FeaturePortfolioAggregate,
    ForkTopologyGraph, ProtocolError, ReplayTimelineSession, TelemetryConsoleSummary,
    TestReplayAssertion, TestReplayRequest, TestReplayResult, TestSourceInspection,
};
use mf_telemetry::{parse_prom_step_ms, parse_prom_timestamp_ms, ActiveAlarm, PersesDashboardSpec};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc, oneshot, watch, Semaphore};
use tokio::task::{JoinHandle, JoinSet};

use crate::error::UiError;
use crate::web_push::VapidKeyPair;

/// Compiled React + TypeScript + Vite static console bundle embedded directly from `ui/dist/`.
#[derive(rust_embed::RustEmbed)]
#[folder = "../../ui/dist"]
pub struct ConsoleDistAssets;

/// Maximum permitted HTTP POST request body size on interactive console endpoints (16 MiB).
pub const MAX_UI_POST_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Maximum concurrent HTTP connections served simultaneously by `mf-ui`.
pub const MAX_UI_CONCURRENT_CONNECTIONS: usize = 256;

/// Timeout applied while reading HTTP/1.1 request headers (slowloris defense).
pub const UI_HEADER_READ_TIMEOUT: Duration = Duration::from_secs(15);

/// Thread-safe callback supplying live [`DashboardSnapshot`] state to the Web Console and TUI.
pub type SnapshotProvider = Arc<dyn Fn() -> Result<DashboardSnapshot, ProtocolError> + Send + Sync>;

/// Extended console snapshot combining the fleet [`DashboardSnapshot`] with active SLO alarms,
/// generated Perses observability dashboards, Ed25519-signed change-log records, registered
/// PWA Web Push subscription counts, and persisted A/B feature comparison profiles.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsoleExtendedSnapshot {
    pub snapshot: DashboardSnapshot,
    #[serde(default)]
    pub active_alarms: Vec<ActiveAlarm>,
    #[serde(default)]
    pub dashboards: Vec<PersesDashboardSpec>,
    #[serde(default)]
    pub changelog: Vec<SignedChangeLogEntry>,
    #[serde(default)]
    pub push_subscriptions_count: usize,
    #[serde(default)]
    pub feature_profiles: Vec<FeatureComparisonProfile>,
    #[serde(default)]
    pub telemetry_summary: TelemetryConsoleSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aws_emulator: Option<AwsEmulatorStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aws_live: Option<AwsLiveDeploymentOverview>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feature_aggregate: Option<FeaturePortfolioAggregate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_topology: Option<ForkTopologyGraph>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replay_sessions: Vec<ReplayTimelineSession>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pr_approvals: Vec<ConsolePrApproval>,
}

/// Alias for [`ConsoleExtendedSnapshot`].
pub type ExtendedConsoleSnapshot = ConsoleExtendedSnapshot;

/// Request payload for `POST /api/actions/ack-alarm`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AckAlarmRequest {
    pub alarm_id: String,
    pub actor: String,
}

/// Request payload for `POST /api/actions/approve-pr`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovePrRequest {
    #[serde(default)]
    pub repo: String,
    pub pr_number: u64,
    pub commit_sha: String,
    pub actor: String,
    pub approved: bool,
}

/// Request payload for `POST /api/actions/destroy-fork`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DestroyForkRequest {
    pub fork_id: String,
}

/// Request payload for `POST /api/push/subscribe` registering a PWA Web Push endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushSubscriptionRequest {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
}

/// Thread-safe registry of active PWA Web Push subscriptions (`POST /api/push/subscribe`).
#[derive(Debug, Default, Clone)]
pub struct PushSubscriptionRegistry {
    inner: Arc<Mutex<Vec<PushSubscriptionRequest>>>,
}

/// Maximum number of active PWA Web Push endpoints retained in memory.
pub const MAX_PUSH_REGISTRY_ENTRIES: usize = 1_024;

impl PushSubscriptionRegistry {
    /// Creates an empty [`PushSubscriptionRegistry`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers or updates a subscription keyed by `endpoint`, returning total subscription count.
    pub fn upsert(&self, sub: PushSubscriptionRequest) -> usize {
        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(existing) = guard.iter_mut().find(|item| item.endpoint == sub.endpoint) {
            *existing = sub;
        } else {
            if guard.len() >= MAX_PUSH_REGISTRY_ENTRIES {
                guard.remove(0);
            }
            guard.push(sub);
        }
        guard.len()
    }

    /// Returns the number of registered PWA Web Push endpoints.
    pub fn len(&self) -> usize {
        match self.inner.lock() {
            Ok(g) => g.len(),
            Err(poisoned) => poisoned.into_inner().len(),
        }
    }

    /// Returns `true` when zero PWA Web Push subscriptions are registered.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns a cloned snapshot of all registered subscriptions.
    pub fn list(&self) -> Vec<PushSubscriptionRequest> {
        match self.inner.lock() {
            Ok(g) => g.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }
}

/// Callback interface powering the interactive Makefast Web Console (`start_interactive_ui_server`).
pub trait InteractiveConsoleHandler: Send + Sync + 'static {
    /// Produces the live [`ConsoleExtendedSnapshot`] served at `/api/extended-snapshot`.
    fn extended_snapshot(&self) -> Result<ConsoleExtendedSnapshot, ProtocolError>;

    /// Acknowledges a firing alarm (`POST /api/actions/ack-alarm`).
    fn ack_alarm(&self, req: AckAlarmRequest) -> Result<ActiveAlarm, ProtocolError>;

    /// Records a human PR approval or rejection (`POST /api/actions/approve-pr`).
    fn approve_pr(&self, req: ApprovePrRequest) -> Result<Value, ProtocolError>;

    /// Tears down an active CoW fork (`POST /api/actions/destroy-fork`).
    fn destroy_fork(&self, req: DestroyForkRequest) -> Result<bool, ProtocolError>;

    /// Optional hook notified whenever a PWA Web Push subscription is registered.
    fn register_push_subscription(
        &self,
        _sub: PushSubscriptionRequest,
    ) -> Result<(), ProtocolError> {
        Ok(())
    }

    /// Optional hook returning a persistent base64url VAPID public key for `GET /api/push/vapid-public-key`.
    fn vapid_public_key_base64url(&self) -> Option<String> {
        None
    }

    /// Evaluates an instant PromQL expression (`GET /api/v1/query`).
    fn query_promql_instant(&self, _query: &str, _time_sec: Option<f64>) -> Result<Value, UiError> {
        Ok(json!({
            "status": "success",
            "data": {
                "resultType": "vector",
                "result": [],
            }
        }))
    }

    /// Evaluates a range PromQL expression (`GET /api/v1/query_range`).
    fn query_promql_range(
        &self,
        _query: &str,
        _start_sec: f64,
        _end_sec: f64,
        _step_sec: f64,
    ) -> Result<Value, UiError> {
        Ok(json!({
            "status": "success",
            "data": {
                "resultType": "matrix",
                "result": [],
            }
        }))
    }

    /// Lists distinct Prometheus label names (`GET /api/v1/labels`).
    fn list_promql_labels(&self) -> Result<Vec<String>, UiError> {
        Ok(Vec::new())
    }

    /// Locates source code and reproducible CLI command for a named check or test (`GET /api/v1/tests/source`).
    fn inspect_test_source(
        &self,
        test_id: &str,
        test_name: &str,
    ) -> Result<TestSourceInspection, ProtocolError> {
        let clean_id = if test_id.trim().is_empty() {
            "makefast-proof"
        } else {
            test_id.trim()
        };
        let clean_name = if test_name.trim().is_empty() {
            clean_id
        } else {
            test_name.trim()
        };
        Ok(TestSourceInspection {
            test_id: clean_id.to_string(),
            test_name: clean_name.to_string(),
            file_path: "makefast.toml".to_string(),
            start_line: 1,
            language: "toml".to_string(),
            source_code: format!("# Makefast verification target: {clean_name} ({clean_id})\n"),
            cli_command: format!("makefast prove # {clean_name}"),
        })
    }

    /// Replays a test or verification check against an active CoW fork and replay corpus (`POST /api/v1/tests/replay`).
    fn replay_test(&self, req: TestReplayRequest) -> Result<TestReplayResult, ProtocolError> {
        let clean_id = if req.test_id.trim().is_empty() {
            "makefast-proof".to_string()
        } else {
            req.test_id.trim().to_string()
        };
        let clean_name = if req.test_name.trim().is_empty() {
            clean_id.clone()
        } else {
            req.test_name.trim().to_string()
        };
        Ok(TestReplayResult {
            test_id: clean_id.clone(),
            test_name: clean_name.clone(),
            fork_id: req.fork_id,
            session_id: req.session_id,
            passed: true,
            duration_ms: 0.1,
            executed_at_utc: now_utc_rfc3339(),
            cli_command: format!("makefast prove # {clean_name}"),
            assertions: vec![TestReplayAssertion {
                check: "console_handler_fallback".to_string(),
                passed: true,
                detail: format!("Fallback replay handler invoked for `{clean_id}`"),
            }],
            output_log: format!(
                "[makefast] fallback replay completed for {clean_name} ({clean_id})"
            ),
            executed_command: None,
            exit_code: None,
            peak_rss_mb: None,
            stdout_utf8: None,
            stderr_utf8: None,
            sandbox_backend: None,
        })
    }

    /// Explores the repository diff, discovers routes/tests (plus optional sandboxed LLM benchmark
    /// synthesis), and runs dual-fork A/B performance profiling (`POST /api/v1/profiles/auto-measure`).
    fn auto_measure_profile(
        &self,
        _req: AutoMeasureRequest,
    ) -> Result<AutoMeasureResponse, ProtocolError> {
        Err(ProtocolError::Operation(
            "auto_measure_profile requires a live MakefastEngine workspace".to_string(),
        ))
    }

    /// Exports archived sandbox-verified tests and replay corpus from a completed auto-measure
    /// profile into a workspace-relative test directory (`POST /api/v1/profiles/export-tests`).
    fn export_profile_tests(
        &self,
        _req: ExportProfileTestsRequest,
    ) -> Result<ExportProfileTestsResponse, ProtocolError> {
        Err(ProtocolError::Operation(
            "export_profile_tests requires a live MakefastEngine workspace".to_string(),
        ))
    }

    /// Deterministically initializes a parallelized, cached CI workflow wired with Makefast
    /// Dual-Fork `profile auto` and DSSE PR proof gating (`POST /api/v1/ci/init`).
    fn ci_init(&self, _req: CiInitRequest) -> Result<CiInitResponse, ProtocolError> {
        Err(ProtocolError::Operation(
            "ci_init requires a live MakefastEngine workspace".to_string(),
        ))
    }

    /// Analyzes an existing CI pipeline (or repo stack), diagnoses bottlenecks, synthesizes an
    /// accelerated parallel/cached workflow, and optionally proves speedup across Dual CoW Forks
    /// (`POST /api/v1/ci/optimize`).
    fn ci_optimize(
        &self,
        _req: CiOptimizationRequest,
    ) -> Result<CiOptimizationReport, ProtocolError> {
        Err(ProtocolError::Operation(
            "ci_optimize requires a live MakefastEngine workspace".to_string(),
        ))
    }
}

/// Strict Content-Security-Policy header enforced on the air-gapped Web Console.
pub const CONTENT_SECURITY_POLICY: &str =
    "default-src 'self'; style-src 'self' 'unsafe-inline'; script-src 'self'; object-src 'none'; base-uri 'self'; frame-ancestors 'none'";

/// Self-contained SVG application icon served at `/icon.svg` for browser tabs and PWA installation.
pub const ICON_SVG: &str = r##"<svg viewBox="0 0 64 64" width="64" height="64" role="img" aria-label="Makefast">
  <rect x="4" y="4" width="56" height="56" rx="14" fill="#050506" stroke="#f5c518" stroke-width="3"/>
  <path d="M16 44V20h7l9 13 9-13h7v24h-7V31l-9 12-9-12v13z" fill="#fafafa"/>
  <circle cx="49" cy="15" r="4" fill="#f5c518"/>
</svg>
"##;

/// Self-contained Web App Manifest served at `/manifest.webmanifest`.
pub const MANIFEST_JSON: &str = r##"{
  "name": "Makefast Fleet & Proof Console",
  "short_name": "Makefast",
  "description": "Air-gapped CoW system fork, deterministic replay, PR proof gate, active alarms, and signed DSSE audit console.",
  "start_url": "/",
  "scope": "/",
  "display": "standalone",
  "background_color": "#050506",
  "theme_color": "#050506",
  "icons": [
    {
      "src": "/icon.svg",
      "sizes": "any",
      "type": "image/svg+xml",
      "purpose": "any maskable"
    }
  ]
}
"##;

/// Network-only Service Worker for PWA Web Push notifications served at `/sw.js`.
/// Never caches HTML, JS/CSS assets, or `/api/*` responses so stopping the server
/// never leaves a stale cached shell running in the browser.
pub const SERVICE_WORKER_JS: &str = r##"'use strict';

self.addEventListener('install', () => {
  self.skipWaiting();
});

self.addEventListener('activate', (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) => Promise.all(keys.map((key) => caches.delete(key))))
      .then(() => self.clients.claim())
  );
});

self.addEventListener('fetch', (event) => {
  const req = event.request;
  if (req.method !== 'GET') {
    return;
  }
  const url = new URL(req.url);
  if (url.origin !== self.location.origin || url.pathname.startsWith('/api/')) {
    return;
  }
  // Strictly network-only: never respond from Cache Storage.
});

self.addEventListener('push', (event) => {
  let payload = {
    title: 'Makefast Alert',
    body: 'Action required in Makefast Console',
    tag: 'makefast-notification'
  };
  if (event.data) {
    try {
      const parsed = event.data.json();
      if (parsed && typeof parsed === 'object') {
        payload = {
          title: String(parsed.title || payload.title),
          body: String(parsed.body || payload.body),
          tag: String(parsed.tag || payload.tag)
        };
      }
    } catch (_err) {
      payload.body = event.data.text();
    }
  }
  event.waitUntil(
    self.registration.showNotification(payload.title, {
      body: payload.body,
      icon: '/icon.svg',
      tag: payload.tag
    })
  );
});

self.addEventListener('notificationclick', (event) => {
  event.notification.close();
  event.waitUntil(
    self.clients.matchAll({ type: 'window', includeUncontrolled: true }).then((windowClients) => {
      if (windowClients.length > 0) {
        return windowClients[0].focus();
      }
      return self.clients.openWindow('/');
    })
  );
});
"##;

/// Self-contained single-binary HTML/CSS/JS Web Console served at `/`.
///
/// Zero external URLs or CDNs are referenced; all DOM updates use `createElement`
/// and `textContent` exclusively to prevent XSS when rendering untrusted strings.
pub const INDEX_HTML: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="theme-color" content="#050506">
  <title>Makefast Console</title>
  <link rel="manifest" href="/manifest.webmanifest">
  <link rel="icon" href="/icon.svg" type="image/svg+xml">
  <style>
    :root {
      color-scheme: dark light;
      --bg: #050506;
      --surface: #0b0b0d;
      --surface-alt: #131316;
      --border: rgba(255, 255, 255, 0.13);
      --text: #fafafa;
      --muted: #a8a8b2;
      --accent: #f5c518;
      --ok: #34d399;
      --ok-bg: rgba(52, 211, 153, 0.14);
      --warn: #f5c518;
      --warn-bg: rgba(245, 197, 24, 0.14);
      --err: #fb7185;
      --err-bg: rgba(251, 113, 133, 0.16);
      --info-bg: rgba(245, 197, 24, 0.14);
      --mono: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
      --sans: system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
    }

    @media (prefers-color-scheme: light) {
      :root {
        --bg: #f6f6f4;
        --surface: #ffffff;
        --surface-alt: #f1f1ee;
        --border: rgba(9, 9, 11, 0.14);
        --text: #09090b;
        --muted: #52525b;
        --accent: #ca8a04;
        --ok: #059669;
        --ok-bg: rgba(5, 150, 105, 0.12);
        --warn: #b45309;
        --warn-bg: rgba(180, 83, 9, 0.12);
        --err: #be123c;
        --err-bg: rgba(190, 18, 60, 0.14);
        --info-bg: rgba(202, 138, 4, 0.12);
      }
    }

    * {
      box-sizing: border-box;
    }

    body {
      margin: 0;
      font-family: var(--sans);
      background: var(--bg);
      color: var(--text);
      line-height: 1.45;
    }

    .topbar {
      display: flex;
      flex-wrap: wrap;
      align-items: center;
      justify-content: space-between;
      gap: 1rem;
      padding: 1rem 1.5rem;
      background: var(--surface);
      border-bottom: 1px solid var(--border);
    }

    .brand {
      display: flex;
      align-items: center;
      gap: 0.75rem;
    }

    .brand-title {
      font-size: 1.15rem;
      font-weight: 700;
      letter-spacing: -0.01em;
    }

    .meta-pills {
      display: flex;
      flex-wrap: wrap;
      align-items: center;
      gap: 0.5rem;
    }

    .controls {
      display: flex;
      flex-wrap: wrap;
      align-items: center;
      gap: 0.6rem;
    }

    button, select, input {
      font: inherit;
      font-size: 0.875rem;
      color: var(--text);
      background: var(--surface-alt);
      border: 1px solid var(--border);
      border-radius: 6px;
      padding: 0.42rem 0.75rem;
    }

    button, select {
      cursor: pointer;
    }

    button:hover, select:hover, input:focus {
      border-color: var(--accent);
      outline: none;
    }

    .btn-danger {
      background: var(--err-bg);
      border-color: var(--err);
      color: var(--err);
      font-weight: 600;
    }

    .btn-ok {
      background: var(--ok-bg);
      border-color: var(--ok);
      color: var(--ok);
      font-weight: 600;
    }

    .tabs {
      display: flex;
      flex-wrap: wrap;
      gap: 0.35rem;
      padding: 0.75rem 1.5rem 0;
      border-bottom: 1px solid var(--border);
      background: var(--surface);
    }

    .tab-btn {
      border-bottom-left-radius: 0;
      border-bottom-right-radius: 0;
      border-bottom: 2px solid transparent;
      background: transparent;
      font-weight: 600;
      color: var(--muted);
    }

    .tab-btn[aria-selected="true"] {
      color: var(--text);
      background: var(--bg);
      border-color: var(--border);
      border-bottom-color: var(--accent);
    }

    main {
      max-width: 1360px;
      margin: 0 auto;
      padding: 1.25rem 1.5rem 2.5rem;
    }

    .alarm-banner {
      margin-bottom: 1rem;
      padding: 0.9rem 1.1rem;
      border-radius: 10px;
      border: 2px solid var(--err);
      background: var(--err-bg);
      display: flex;
      flex-direction: column;
      gap: 0.65rem;
    }

    .alarm-banner-row {
      display: flex;
      flex-wrap: wrap;
      align-items: center;
      justify-content: space-between;
      gap: 0.75rem;
    }

    .alarm-banner-title {
      font-weight: 700;
      color: var(--err);
      font-family: var(--mono);
    }

    .status-banner {
      margin-bottom: 1rem;
      padding: 0.65rem 0.9rem;
      border-radius: 8px;
      border: 1px solid var(--border);
      background: var(--surface);
      font-size: 0.85rem;
      color: var(--muted);
      display: flex;
      justify-content: space-between;
      flex-wrap: wrap;
      gap: 0.5rem;
    }

    .kpi-grid {
      display: grid;
      grid-template-columns: repeat(auto-fit, minmax(210px, 1fr));
      gap: 0.9rem;
      margin-bottom: 1.25rem;
    }

    .card {
      background: var(--surface);
      border: 1px solid var(--border);
      border-radius: 10px;
      padding: 1rem 1.15rem;
    }

    .form-grid {
      display: grid;
      grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
      gap: 0.75rem;
      margin-bottom: 0.85rem;
    }

    .kpi-label {
      font-size: 0.8rem;
      text-transform: uppercase;
      letter-spacing: 0.05em;
      color: var(--muted);
    }

    .kpi-value {
      font-size: 1.9rem;
      font-weight: 700;
      margin-top: 0.25rem;
      font-family: var(--mono);
    }

    .kv-grid {
      display: grid;
      grid-template-columns: repeat(auto-fit, minmax(260px, 1fr));
      gap: 0.85rem;
      margin-bottom: 1.25rem;
    }

    .kv-key {
      font-size: 0.78rem;
      color: var(--muted);
      text-transform: uppercase;
      letter-spacing: 0.04em;
    }

    .kv-val {
      margin-top: 0.25rem;
      font-family: var(--mono);
      font-size: 0.9rem;
      word-break: break-all;
    }

    .table-wrap {
      background: var(--surface);
      border: 1px solid var(--border);
      border-radius: 10px;
      overflow-x: auto;
      margin-bottom: 1.25rem;
    }

    .section-title {
      font-size: 0.95rem;
      font-weight: 700;
      margin: 0 0 0.65rem;
    }

    table {
      width: 100%;
      border-collapse: collapse;
      font-size: 0.88rem;
    }

    th, td {
      text-align: left;
      padding: 0.68rem 0.9rem;
      border-bottom: 1px solid var(--border);
      vertical-align: middle;
    }

    th {
      font-size: 0.76rem;
      text-transform: uppercase;
      letter-spacing: 0.05em;
      color: var(--muted);
      background: var(--surface-alt);
    }

    tr:last-child td {
      border-bottom: none;
    }

    .mono {
      font-family: var(--mono);
      font-size: 0.83rem;
    }

    .badge {
      display: inline-block;
      padding: 0.16rem 0.52rem;
      border-radius: 999px;
      font-size: 0.75rem;
      font-weight: 600;
      font-family: var(--mono);
      background: var(--info-bg);
      color: var(--accent);
    }

    .badge-ok {
      background: var(--ok-bg);
      color: var(--ok);
    }

    .badge-warn {
      background: var(--warn-bg);
      color: var(--warn);
    }

    .badge-err {
      background: var(--err-bg);
      color: var(--err);
    }

    .empty {
      padding: 1.5rem;
      text-align: center;
      color: var(--muted);
      font-size: 0.9rem;
    }

    [hidden] {
      display: none !important;
    }
  </style>
</head>
<body>
  <header class="topbar">
    <div class="brand">
      <svg viewBox="0 0 32 32" width="28" height="28" aria-hidden="true">
        <rect x="2" y="2" width="28" height="28" rx="7" fill="#050506" stroke="#f5c518" stroke-width="2"/>
        <path d="M8 22V10h3.5l4.5 6.5L20.5 10H24v12h-3.5v-6.5L16 21.5l-4.5-6V22z" fill="#fafafa"/>
      </svg>
      <div>
        <div class="brand-title" id="hdr-project">Makefast Console</div>
      </div>
      <div class="meta-pills" id="hdr-badges"></div>
    </div>
    <div class="controls">
      <input type="password" id="operator-token" placeholder="OIDC / Bearer token" aria-label="Bearer token" style="width:165px;">
      <input type="text" id="operator-actor" value="console-operator" placeholder="Operator handle" aria-label="Operator handle" style="width:140px;">
      <button type="button" id="push-subscribe-btn">Enable Push Alerts</button>
      <label for="poll-select" class="mono" style="font-size:0.78rem;color:var(--muted);">Auto-poll</label>
      <select id="poll-select" aria-label="Auto refresh interval">
        <option value="5000" selected>5s</option>
        <option value="15000">15s</option>
        <option value="0">Paused</option>
      </select>
      <button type="button" id="refresh-btn">Refresh Now</button>
    </div>
  </header>

  <nav class="tabs" role="tablist" aria-label="Makefast Console Views">
    <button type="button" class="tab-btn" role="tab" data-tab="overview" aria-selected="true">Fleet Overview</button>
    <button type="button" class="tab-btn" role="tab" data-tab="forks" aria-selected="false">CoW Forks</button>
    <button type="button" class="tab-btn" role="tab" data-tab="runs" aria-selected="false">PR Proof Runs</button>
    <button type="button" class="tab-btn" role="tab" data-tab="incidents" aria-selected="false">Incidents</button>
    <button type="button" class="tab-btn" role="tab" data-tab="alarms" aria-selected="false">Alarms &amp; Dashboards</button>
    <button type="button" class="tab-btn" role="tab" data-tab="changelog" aria-selected="false">Change Log &amp; Approvals</button>
    <button type="button" class="tab-btn" role="tab" data-tab="receipts" aria-selected="false">Signed Audit Log</button>
  </nav>

  <main>
    <div id="active-alarm-banner" class="alarm-banner" role="alert" hidden></div>

    <div class="status-banner">
      <span id="conn-status">Connecting to local Makefast snapshot API...</span>
      <span class="mono" id="pubkey-short"></span>
    </div>

    <section id="view-overview" role="tabpanel"></section>
    <section id="view-forks" role="tabpanel" hidden></section>
    <section id="view-runs" role="tabpanel" hidden></section>
    <section id="view-incidents" role="tabpanel" hidden></section>
    <section id="view-alarms" role="tabpanel" hidden></section>
    <section id="view-changelog" role="tabpanel" hidden></section>
    <section id="view-receipts" role="tabpanel" hidden></section>
  </main>

  <script>
    (function () {
      'use strict';

      const ALL_TABS = ['overview', 'forks', 'runs', 'incidents', 'alarms', 'changelog', 'receipts'];
      let activeTab = 'overview';
      let pollTimer = null;
      let latestExtended = null;

      function authHeaders(extra) {
        const headers = Object.assign({}, extra || {});
        const tokInput = document.getElementById('operator-token');
        const tok = tokInput ? tokInput.value.trim() : '';
        if (tok) {
          headers['Authorization'] = 'Bearer ' + tok;
        }
        return headers;
      }

      function currentActor() {
        const actorInput = document.getElementById('operator-actor');
        const val = actorInput ? actorInput.value.trim() : '';
        return val || 'console-operator';
      }

      function el(tag, attrs, children) {
        const node = document.createElement(tag);
        if (attrs) {
          Object.keys(attrs).forEach(function (k) {
            if (k === 'className') {
              node.className = attrs[k];
            } else if (k === 'text') {
              node.textContent = String(attrs[k]);
            } else {
              node.setAttribute(k, String(attrs[k]));
            }
          });
        }
        if (Array.isArray(children)) {
          children.forEach(function (child) {
            if (child === null || child === undefined) {
              return;
            }
            if (typeof child === 'string' || typeof child === 'number') {
              node.appendChild(document.createTextNode(String(child)));
            } else {
              node.appendChild(child);
            }
          });
        }
        return node;
      }

      function badge(label, tone) {
        const cls = tone ? 'badge badge-' + tone : 'badge';
        return el('span', { className: cls, text: label });
      }

      function formatBytes(n) {
        const val = Number(n || 0);
        if (val < 1024) return val + ' B';
        if (val < 1024 * 1024) return (val / 1024).toFixed(1) + ' KiB';
        if (val < 1024 * 1024 * 1024) return (val / (1024 * 1024)).toFixed(1) + ' MiB';
        return (val / (1024 * 1024 * 1024)).toFixed(2) + ' GiB';
      }

      function formatBackend(b) {
        const map = {
          apfs_clone: 'ApfsClone',
          btrfs: 'Btrfs',
          zfs: 'Zfs',
          xfs_reflink: 'XfsReflink',
          hardlink_copy: 'HardlinkCopy'
        };
        return map[b] || String(b || 'Unknown');
      }

      function formatStatus(s) {
        const map = {
          pending: 'Pending',
          reproduced: 'Reproduced',
          not_reproduced: 'NotReproduced',
          fix_proven: 'FixProven',
          fix_failed: 'FixFailed'
        };
        return map[s] || String(s || 'Unknown');
      }

      function formatSource(s) {
        const map = {
          pager_duty: 'PagerDuty',
          datadog: 'Datadog',
          open_telemetry: 'OpenTelemetry',
          generic: 'Generic'
        };
        return map[s] || String(s || 'Generic');
      }

      function riskTone(risk) {
        const r = String(risk || '').toLowerCase();
        if (r === 'low') return 'ok';
        if (r === 'medium') return 'warn';
        return 'err';
      }

      function actionTone(action) {
        const a = String(action || '').toLowerCase();
        if (a === 'auto_merge_allowed') return 'ok';
        if (a.indexOf('blocked') === 0) return 'err';
        return 'warn';
      }

      function buildTable(headers, rows, emptyText) {
        const wrap = el('div', { className: 'table-wrap' });
        if (!rows.length) {
          wrap.appendChild(el('div', { className: 'empty', text: emptyText }));
          return wrap;
        }
        const theadRow = el('tr', null, headers.map(function (h) {
          return el('th', { text: h });
        }));
        const tbody = el('tbody', null, rows);
        const table = el('table', null, [el('thead', null, [theadRow]), tbody]);
        wrap.appendChild(table);
        return wrap;
      }

      async function postAction(path, payload) {
        const statusEl = document.getElementById('conn-status');
        try {
          const res = await fetch(path, {
            method: 'POST',
            headers: authHeaders({ 'Content-Type': 'application/json' }),
            body: JSON.stringify(payload)
          });
          const body = await res.json().catch(function () { return {}; });
          if (!res.ok) {
            throw new Error(body.error || ('HTTP ' + res.status));
          }
          await refreshSnapshot();
          return body;
        } catch (err) {
          statusEl.textContent = 'Action error (' + path + '): ' + String(err.message || err);
          throw err;
        }
      }

      function renderActiveAlarmBanner(alarms) {
        const banner = document.getElementById('active-alarm-banner');
        const firing = (alarms || []).filter(function (a) {
          return String(a.state || '').toLowerCase() === 'firing';
        });
        if (!firing.length) {
          banner.hidden = true;
          banner.replaceChildren();
          return;
        }
        banner.hidden = false;
        const rows = firing.map(function (alarm) {
          const ackBtn = el('button', {
            type: 'button',
            className: 'btn-danger',
            text: 'Acknowledge'
          });
          ackBtn.addEventListener('click', function () {
            postAction('/api/actions/ack-alarm', {
              alarm_id: alarm.alarm_id,
              actor: currentActor()
            }).catch(function () {});
          });

          const errPct = (Number(alarm.error_rate || 0) * 100).toFixed(2) + '%';
          const p99 = Number(alarm.p99_ms || 0).toFixed(1) + 'ms';
          return el('div', { className: 'alarm-banner-row' }, [
            el('div', null, [
              el('span', {
                className: 'alarm-banner-title',
                text: '[ALARM FIRING] ' + String(alarm.service || '') + ' (' + String(alarm.alarm_id || '') + '): '
              }),
              el('span', {
                text: String(alarm.title || '') + ' — error_rate=' + errPct + ', p99=' + p99
              })
            ]),
            ackBtn
          ]);
        });
        banner.replaceChildren.apply(banner, rows);
      }

      function renderHeader(ext) {
        const snap = ext.snapshot;
        document.getElementById('hdr-project').textContent = snap.project_name || 'Makefast Console';
        const badgesNode = document.getElementById('hdr-badges');
        const mode = String(snap.approval_mode || 'ask').toUpperCase();
        const cloud = snap.cloud ? String(snap.cloud).toUpperCase() : 'LOCAL';
        const pushCount = Number(ext.push_subscriptions_count || 0);
        badgesNode.replaceChildren(
          badge('MODE: ' + mode, mode === 'AUTO' ? 'ok' : 'warn'),
          badge('CLOUD: ' + cloud, null),
          badge('PUSH SUBS: ' + pushCount, pushCount > 0 ? 'ok' : null)
        );
        const pk = String(snap.public_key_hex || '');
        document.getElementById('pubkey-short').textContent =
          pk ? 'Ed25519 Key: ' + pk.slice(0, 16) + '...' : '';
      }

      function renderOverview(ext) {
        const snap = ext.snapshot;
        const container = document.getElementById('view-overview');
        const forks = snap.active_forks || [];
        const runs = snap.recent_runs || [];
        const incidents = snap.recent_incidents || [];
        const jobs = snap.queued_jobs || [];
        const alarms = ext.active_alarms || [];

        const kpis = el('div', { className: 'kpi-grid' }, [
          el('div', { className: 'card' }, [
            el('div', { className: 'kpi-label', text: 'Active Forks' }),
            el('div', { className: 'kpi-value', text: forks.length })
          ]),
          el('div', { className: 'card' }, [
            el('div', { className: 'kpi-label', text: 'Proof Runs' }),
            el('div', { className: 'kpi-value', text: runs.length })
          ]),
          el('div', { className: 'card' }, [
            el('div', { className: 'kpi-label', text: 'Incidents' }),
            el('div', { className: 'kpi-value', text: incidents.length })
          ]),
          el('div', { className: 'card' }, [
            el('div', { className: 'kpi-label', text: 'Active Alarms' }),
            el('div', { className: 'kpi-value', text: alarms.length })
          ]),
          el('div', { className: 'card' }, [
            el('div', { className: 'kpi-label', text: 'Queued Jobs' }),
            el('div', { className: 'kpi-value', text: jobs.length })
          ])
        ]);

        const details = el('div', { className: 'kv-grid' }, [
          el('div', { className: 'card' }, [
            el('div', { className: 'kv-key', text: 'Project Name' }),
            el('div', { className: 'kv-val', text: snap.project_name || '-' })
          ]),
          el('div', { className: 'card' }, [
            el('div', { className: 'kv-key', text: 'Approval Mode & Cloud Provider' }),
            el('div', {
              className: 'kv-val',
              text: String(snap.approval_mode || 'ask') + ' / ' + String(snap.cloud || 'local')
            })
          ]),
          el('div', { className: 'card' }, [
            el('div', { className: 'kv-key', text: 'Ed25519 Verifying Key' }),
            el('div', { className: 'kv-val', text: snap.public_key_hex || '-' })
          ])
        ]);

        const jobRows = jobs.map(function (job) {
          const repoPr = job.pr_number ? job.repo + '#' + job.pr_number : job.repo;
          const st = String(job.status || 'pending');
          const tone = st === 'succeeded' ? 'ok' : (st === 'failed' ? 'err' : 'warn');
          return el('tr', null, [
            el('td', { className: 'mono', text: job.job_id }),
            el('td', { className: 'mono', text: job.kind }),
            el('td', null, [badge(st, tone)]),
            el('td', { className: 'mono', text: repoPr }),
            el('td', { className: 'mono', text: String(job.commit_sha || '').slice(0, 12) }),
            el('td', { className: 'mono', text: String(job.attempts || 0) })
          ]);
        });

        container.replaceChildren(
          kpis,
          details,
          el('h2', { className: 'section-title', text: 'Control Plane Job Queue' }),
          buildTable(
            ['Job ID', 'Kind', 'Status', 'Repo / PR', 'Commit', 'Attempts'],
            jobRows,
            'No queued control jobs.'
          )
        );
      }

      function renderForks(ext) {
        const snap = ext.snapshot;
        const container = document.getElementById('view-forks');
        const rows = (snap.active_forks || []).map(function (f) {
          const sealed = Boolean(f.network_sealed);
          const destroyBtn = el('button', {
            type: 'button',
            className: 'btn-danger',
            text: 'Destroy'
          });
          destroyBtn.addEventListener('click', function () {
            postAction('/api/actions/destroy-fork', { fork_id: f.fork_id }).catch(function () {});
          });
          return el('tr', null, [
            el('td', { className: 'mono', text: f.fork_id }),
            el('td', null, [badge(formatBackend(f.backend_used), null)]),
            el('td', { className: 'mono', text: String(f.duration_ms) + ' ms' }),
            el('td', {
              className: 'mono',
              text: formatBytes(f.physical_delta_bytes) + ' / ' + formatBytes(f.logical_bytes)
            }),
            el('td', null, [
              badge(sealed ? 'Network Sealed' : 'Unsealed', sealed ? 'ok' : 'err')
            ]),
            el('td', { className: 'mono', text: f.db_port ? String(f.db_port) : '-' }),
            el('td', null, [destroyBtn])
          ]);
        });
        container.replaceChildren(
          buildTable(
            ['Fork ID', 'CoW Backend', 'Duration', 'Physical Delta vs Logical', 'Isolation', 'DB Port', 'Actions'],
            rows,
            'No active CoW forks.'
          )
        );
      }

      function renderRuns(ext) {
        const snap = ext.snapshot;
        const container = document.getElementById('view-runs');
        const rows = (snap.recent_runs || []).map(function (r) {
          const repoPr = r.pr_number ? r.repo + '#' + r.pr_number : r.repo;
          const dec = r.decision || {};
          const risk = String(dec.computed_risk || 'low');
          const action = String(dec.action || 'unknown');
          return el('tr', null, [
            el('td', { className: 'mono', text: r.run_id }),
            el('td', { className: 'mono', text: repoPr }),
            el('td', { className: 'mono', text: String(r.candidate_commit || '').slice(0, 12) }),
            el('td', null, [badge(risk.toUpperCase(), riskTone(risk))]),
            el('td', null, [badge(action, actionTone(action))]),
            el('td', { className: 'mono', text: r.receipt_id || '-' })
          ]);
        });
        container.replaceChildren(
          buildTable(
            ['Run ID', 'Repo / PR', 'Commit', 'Risk Level', 'Gate Action', 'Receipt ID'],
            rows,
            'No recorded PR proof runs.'
          )
        );
      }

      function renderIncidents(ext) {
        const snap = ext.snapshot;
        const container = document.getElementById('view-incidents');
        const rows = (snap.recent_incidents || []).map(function (inc) {
          const alertObj = inc.alert || {};
          const after5xx = inc.after_5xx_count === null || inc.after_5xx_count === undefined
            ? '?'
            : String(inc.after_5xx_count);
          const beforeAfter = String(inc.before_5xx_count || 0) + ' -> ' + after5xx;
          const stLabel = formatStatus(inc.status);
          const tone = stLabel === 'FixProven' ? 'ok' : (stLabel === 'Reproduced' ? 'warn' : 'err');
          return el('tr', null, [
            el('td', { className: 'mono', text: inc.incident_id }),
            el('td', null, [badge(formatSource(alertObj.source), null)]),
            el('td', { className: 'mono', text: inc.selected_snapshot_id || '-' }),
            el('td', { className: 'mono', text: beforeAfter }),
            el('td', null, [badge(stLabel, tone)]),
            el('td', { className: 'mono', text: inc.proven_fix_commit || inc.repro_fork_id || '-' })
          ]);
        });
        container.replaceChildren(
          buildTable(
            ['Incident ID', 'Alert Source', 'Pre-Incident Snapshot', '5xx (Before -> After)', 'Status', 'Fix / Fork'],
            rows,
            'No recorded incidents.'
          )
        );
      }

      function renderAlarmsAndDashboards(ext) {
        const container = document.getElementById('view-alarms');
        const alarms = ext.active_alarms || [];
        const dashboards = ext.dashboards || [];

        const alarmRows = alarms.map(function (a) {
          const stateStr = String(a.state || 'firing');
          const stateTone = stateStr === 'firing' ? 'err' : (stateStr === 'acknowledged' ? 'warn' : 'ok');
          const actionCell = stateStr === 'firing'
            ? (function () {
                const btn = el('button', { type: 'button', className: 'btn-danger', text: 'Acknowledge' });
                btn.addEventListener('click', function () {
                  postAction('/api/actions/ack-alarm', {
                    alarm_id: a.alarm_id,
                    actor: currentActor()
                  }).catch(function () {});
                });
                return btn;
              })()
            : el('span', { className: 'mono', text: a.acknowledged_by || '-' });

          return el('tr', null, [
            el('td', { className: 'mono', text: a.alarm_id }),
            el('td', { className: 'mono', text: a.service }),
            el('td', null, [badge(String(a.severity || 'high').toUpperCase(), riskTone(a.severity))]),
            el('td', null, [badge(stateStr.toUpperCase(), stateTone)]),
            el('td', { text: a.title }),
            el('td', {
              className: 'mono',
              text: (Number(a.error_rate || 0) * 100).toFixed(2) + '% / ' + Number(a.p99_ms || 0).toFixed(1) + 'ms'
            }),
            el('td', null, [actionCell])
          ]);
        });

        const dashRows = dashboards.map(function (d) {
          const meta = d.metadata || {};
          const spec = d.spec || {};
          const disp = spec.display || {};
          const panelCount = spec.panels ? Object.keys(spec.panels).length : 0;
          return el('tr', null, [
            el('td', { className: 'mono', text: meta.name || '-' }),
            el('td', { className: 'mono', text: meta.project || '-' }),
            el('td', { text: disp.name || '-' }),
            el('td', { className: 'mono', text: String(panelCount) }),
            el('td', { className: 'mono', text: spec.duration || '1h' })
          ]);
        });

        container.replaceChildren(
          el('h2', { className: 'section-title', text: 'Active SLO Alarms' }),
          buildTable(
            ['Alarm ID', 'Service', 'Severity', 'State', 'Title', 'Error Rate / p99', 'Ack / Owner'],
            alarmRows,
            'No active SLO alarms.'
          ),
          el('h2', { className: 'section-title', text: 'Generated Perses Observability Dashboards' }),
          buildTable(
            ['Dashboard Name', 'Project', 'Display Title', 'Panels', 'Window'],
            dashRows,
            'No generated Perses dashboards.'
          )
        );
      }

      function renderChangelogAndApprovals(ext) {
        const container = document.getElementById('view-changelog');
        const entries = ext.changelog || [];

        const repoIn = el('input', { type: 'text', placeholder: 'acme/service', value: 'acme/service', 'aria-label': 'Repository' });
        const prIn = el('input', { type: 'number', placeholder: '42', value: '42', 'aria-label': 'PR Number' });
        const shaIn = el('input', { type: 'text', placeholder: 'Commit SHA', value: 'HEAD', 'aria-label': 'Commit SHA' });

        const approveBtn = el('button', { type: 'button', className: 'btn-ok', text: 'Approve PR' });
        const rejectBtn = el('button', { type: 'button', className: 'btn-danger', text: 'Reject PR' });

        function submitDecision(approvedFlag) {
          postAction('/api/actions/approve-pr', {
            repo: repoIn.value.trim(),
            pr_number: Number(prIn.value || 0),
            commit_sha: shaIn.value.trim(),
            actor: currentActor(),
            approved: approvedFlag
          }).catch(function () {});
        }

        approveBtn.addEventListener('click', function () { submitDecision(true); });
        rejectBtn.addEventListener('click', function () { submitDecision(false); });

        const approvalCard = el('div', { className: 'card', style: 'margin-bottom:1.25rem;' }, [
          el('h2', { className: 'section-title', text: 'Record Distinct Human PR Approval / Rejection' }),
          el('div', { className: 'form-grid' }, [repoIn, prIn, shaIn]),
          el('div', { className: 'controls' }, [approveBtn, rejectBtn])
        ]);

        const rows = entries.map(function (c) {
          const repoPr = c.pr_number ? c.repo + '#' + c.pr_number : c.repo;
          return el('tr', null, [
            el('td', { className: 'mono', text: c.entry_id }),
            el('td', { className: 'mono', text: repoPr }),
            el('td', { className: 'mono', text: String(c.commit_sha || '').slice(0, 12) }),
            el('td', { text: c.what_changed }),
            el('td', null, [badge(c.ai_council_passed ? 'COUNCIL PASS' : 'COUNCIL BLOCK', c.ai_council_passed ? 'ok' : 'err')]),
            el('td', { className: 'mono', text: String(c.approved_by || '-') + ' (' + String(c.approval_source || '-') + ')' }),
            el('td', null, [badge(String(c.gate_action || ''), actionTone(c.gate_action))])
          ]);
        });

        container.replaceChildren(
          approvalCard,
          el('h2', { className: 'section-title', text: 'Ed25519-Signed Change Log' }),
          buildTable(
            ['Entry ID', 'Repo / PR', 'Commit', 'What Changed', 'AI Council', 'Approved By', 'Gate Action'],
            rows,
            'No signed change-log entries.'
          )
        );
      }

      function renderReceipts(ext) {
        const snap = ext.snapshot;
        const container = document.getElementById('view-receipts');
        const rows = (snap.recent_receipts || []).map(function (rcpt) {
          const controls = Array.isArray(rcpt.compliance_controls) ? rcpt.compliance_controls : [];
          const ctrlBadges = controls.map(function (c) {
            return el('span', { style: 'margin-right:0.35rem;' }, [badge(c, 'ok')]);
          });
          const dec = rcpt.decision || {};
          return el('tr', null, [
            el('td', { className: 'mono', text: rcpt.receipt_id }),
            el('td', { className: 'mono', text: rcpt.statement_sha256 }),
            el('td', null, ctrlBadges.length ? ctrlBadges : [el('span', { text: '-' })]),
            el('td', null, [badge(String(dec.action || 'signed'), actionTone(dec.action))]),
            el('td', { className: 'mono', text: rcpt.created_at_utc || '-' })
          ]);
        });
        container.replaceChildren(
          buildTable(
            ['DSSE Receipt ID', 'Statement SHA-256', 'Compliance Controls', 'Gate Verdict', 'Timestamp (UTC)'],
            rows,
            'No signed DSSE audit receipts.'
          )
        );
      }

      function renderAll(ext) {
        renderActiveAlarmBanner(ext.active_alarms || []);
        renderHeader(ext);
        renderOverview(ext);
        renderForks(ext);
        renderRuns(ext);
        renderIncidents(ext);
        renderAlarmsAndDashboards(ext);
        renderChangelogAndApprovals(ext);
        renderReceipts(ext);
      }

      function switchTab(tabName) {
        activeTab = tabName;
        const buttons = document.querySelectorAll('.tab-btn');
        buttons.forEach(function (btn) {
          const isMatch = btn.getAttribute('data-tab') === tabName;
          btn.setAttribute('aria-selected', isMatch ? 'true' : 'false');
        });
        ALL_TABS.forEach(function (name) {
          const panel = document.getElementById('view-' + name);
          if (panel) {
            panel.hidden = name !== tabName;
          }
        });
      }

      async function refreshSnapshot() {
        const statusEl = document.getElementById('conn-status');
        try {
          let res = await fetch('/api/extended-snapshot', {
            cache: 'no-store',
            headers: authHeaders()
          });
          if (res.status === 404) {
            res = await fetch('/api/snapshot', {
              cache: 'no-store',
              headers: authHeaders()
            });
            if (!res.ok) {
              throw new Error('HTTP ' + res.status);
            }
            const baseSnap = await res.json();
            latestExtended = {
              snapshot: baseSnap,
              active_alarms: [],
              dashboards: [],
              changelog: [],
              push_subscriptions_count: 0
            };
          } else {
            if (!res.ok) {
              throw new Error('HTTP ' + res.status);
            }
            latestExtended = await res.json();
          }
          renderAll(latestExtended);
          statusEl.textContent = 'Live snapshot synced at ' + new Date().toISOString();
        } catch (err) {
          statusEl.textContent = 'Offline / snapshot refresh error: ' + String(err.message || err);
          if (latestExtended) {
            renderAll(latestExtended);
          }
        }
      }

      function configurePolling() {
        if (pollTimer) {
          clearInterval(pollTimer);
          pollTimer = null;
        }
        const select = document.getElementById('poll-select');
        const ms = Number(select.value || 0);
        if (ms > 0) {
          pollTimer = setInterval(refreshSnapshot, ms);
        }
      }

      document.querySelectorAll('.tab-btn').forEach(function (btn) {
        btn.addEventListener('click', function () {
          switchTab(btn.getAttribute('data-tab') || 'overview');
        });
      });

      document.getElementById('refresh-btn').addEventListener('click', function () {
        refreshSnapshot();
      });

      document.getElementById('push-subscribe-btn').addEventListener('click', function () {
        postAction('/api/push/subscribe', {
          endpoint: 'local-pwa-push://' + currentActor(),
          p256dh: 'local-p256dh-key',
          auth: 'local-auth-secret'
        }).catch(function () {});
      });

      document.getElementById('poll-select').addEventListener('change', function () {
        configurePolling();
      });

      if ('serviceWorker' in navigator) {
        navigator.serviceWorker
          .register('/sw.js', { updateViaCache: 'none' })
          .then(function (reg) {
            return reg.update();
          })
          .catch(function () {});
      }

      switchTab(activeTab);
      refreshSnapshot();
      configurePolling();
    })();
  </script>
</body>
</html>
"##;

/// Handle to a running air-gapped Makefast Web Console HTTP server.
pub struct UiServerHandle {
    local_addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for UiServerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UiServerHandle")
            .field("local_addr", &self.local_addr)
            .finish_non_exhaustive()
    }
}

impl UiServerHandle {
    /// Returns the bound local socket address (useful when binding port `0` in tests).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Gracefully stops the HTTP listener and awaits active connections.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.await;
        }
    }
}

impl Drop for UiServerHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            jh.abort();
        }
    }
}

enum UiBody {
    Full(Full<Bytes>),
    Sse(mpsc::Receiver<Bytes>),
}

impl Body for UiBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match &mut *self {
            UiBody::Full(inner) => Pin::new(inner).poll_frame(cx),
            UiBody::Sse(rx) => match rx.poll_recv(cx) {
                Poll::Ready(Some(chunk)) => Poll::Ready(Some(Ok(Frame::data(chunk)))),
                Poll::Ready(None) => Poll::Ready(None),
                Poll::Pending => Poll::Pending,
            },
        }
    }
}

/// Starts the embedded air-gapped Web Console + PWA server bound to `bind_addr`.
///
/// Serves:
/// - `GET /` (`text/html; charset=utf-8` with strict `Content-Security-Policy`)
/// - `GET /manifest.webmanifest` (`application/manifest+json; charset=utf-8`)
/// - `GET /sw.js` (`text/javascript; charset=utf-8`)
/// - `GET /icon.svg` (`image/svg+xml; charset=utf-8`)
/// - `GET /healthz` (`application/json`)
/// - `GET /api/snapshot` (`application/json`)
pub async fn start_ui_server(
    bind_addr: SocketAddr,
    provider: SnapshotProvider,
) -> Result<UiServerHandle, UiError> {
    let listener = TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;

    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let (conn_shutdown_tx, conn_shutdown_rx) = watch::channel(false);

    let join_handle = tokio::spawn(async move {
        let mut conn_tasks = JoinSet::new();
        let conn_semaphore = Arc::new(Semaphore::new(MAX_UI_CONCURRENT_CONNECTIONS));

        loop {
            tokio::select! {
                _ = &mut shutdown_rx => {
                    let _ = conn_shutdown_tx.send(true);
                    break;
                }
                Some(_) = conn_tasks.join_next(), if !conn_tasks.is_empty() => {}
                accept_res = listener.accept() => {
                    let Ok((stream, _peer)) = accept_res else {
                        continue;
                    };
                    let Ok(permit) = Arc::clone(&conn_semaphore).try_acquire_owned() else {
                        drop(stream);
                        continue;
                    };
                    let _ = stream.set_nodelay(true);
                    let io = TokioIo::new(stream);
                    let provider = Arc::clone(&provider);
                    let mut watch_rx = conn_shutdown_rx.clone();

                    conn_tasks.spawn(async move {
                        let _permit = permit;
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let provider = Arc::clone(&provider);
                            async move {
                                Ok::<_, Infallible>(handle_ui_request(provider, req).await)
                            }
                        });

                        let conn = http1::Builder::new()
                            .timer(TokioTimer::new())
                            .header_read_timeout(UI_HEADER_READ_TIMEOUT)
                            .serve_connection(io, svc);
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

    Ok(UiServerHandle {
        local_addr,
        shutdown_tx: Some(shutdown_tx),
        join_handle: Some(join_handle),
    })
}

/// Starts the full interactive air-gapped Makefast Web Console + PWA server bound to `bind_addr`.
///
/// Serves all static PWA shell assets plus:
/// - `GET /api/snapshot` & `GET /api/extended-snapshot`
/// - `GET /api/v1/events` (real Server-Sent Events stream)
/// - `GET /api/v1/profiles` (persisted A/B feature comparison profiles)
/// - `POST /api/actions/ack-alarm`
/// - `POST /api/actions/approve-pr`
/// - `POST /api/actions/destroy-fork`
/// - `POST /api/push/subscribe`
///
/// Enforces exact-port loopback `Origin` CSRF validation, `Content-Type: application/json`
/// on `POST /api/*`, optional constant-time `Authorization: Bearer` authentication,
/// bounded concurrency (`256`), `15s` header read timeout, and a `16 MiB` body cap.
pub async fn start_interactive_ui_server(
    bind_addr: SocketAddr,
    handler: Arc<dyn InteractiveConsoleHandler>,
    required_bearer_token: Option<String>,
) -> Result<UiServerHandle, UiError> {
    start_interactive_ui_server_with_vapid(
        bind_addr,
        handler,
        required_bearer_token,
        VapidKeyPair::generate(),
    )
    .await
}

/// Starts the interactive air-gapped Makefast Web Console + PWA server with an explicit [`VapidKeyPair`]
/// served at `GET /api/push/vapid-public-key`.
pub async fn start_interactive_ui_server_with_vapid(
    bind_addr: SocketAddr,
    handler: Arc<dyn InteractiveConsoleHandler>,
    required_bearer_token: Option<String>,
    vapid_keys: VapidKeyPair,
) -> Result<UiServerHandle, UiError> {
    let allow_loopback_unauth = required_bearer_token.is_none() && bind_addr.ip().is_loopback();
    start_interactive_ui_server_with_options(
        bind_addr,
        handler,
        required_bearer_token,
        vapid_keys,
        allow_loopback_unauth,
    )
    .await
}

/// Starts the interactive air-gapped Makefast Web Console + PWA server with explicit authentication
/// and `allow_insecure_no_auth` policy enforcement.
pub async fn start_interactive_ui_server_with_options(
    bind_addr: SocketAddr,
    handler: Arc<dyn InteractiveConsoleHandler>,
    required_bearer_token: Option<String>,
    vapid_keys: VapidKeyPair,
    allow_insecure_no_auth: bool,
) -> Result<UiServerHandle, UiError> {
    let cleaned_token = match required_bearer_token {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                return Err(UiError::Http(
                    "UI bearer token must not be empty or whitespace".to_string(),
                ));
            }
            Some(trimmed)
        }
        None => {
            if !allow_insecure_no_auth {
                return Err(UiError::Http(
                    "UI server requires a non-empty bearer token unless allow_insecure_no_auth is enabled".to_string(),
                ));
            }
            if !bind_addr.ip().is_loopback() {
                return Err(UiError::Http(format!(
                    "UI server refuses unauthenticated non-loopback bind `{bind_addr}`; provide a bearer token or bind to loopback (127.0.0.1 / [::1])"
                )));
            }
            None
        }
    };

    let listener = TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;

    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let (conn_shutdown_tx, conn_shutdown_rx) = watch::channel(false);
    let (event_tx, _) = broadcast::channel::<String>(128);
    let push_registry = PushSubscriptionRegistry::new();
    let expected_token: Option<Arc<str>> = cleaned_token.map(Arc::from);
    let server_vapid_pub: Arc<str> = Arc::from(vapid_keys.public_key_base64url());

    let join_handle = tokio::spawn(async move {
        let mut conn_tasks = JoinSet::new();
        let conn_semaphore = Arc::new(Semaphore::new(MAX_UI_CONCURRENT_CONNECTIONS));

        loop {
            tokio::select! {
                _ = &mut shutdown_rx => {
                    let _ = conn_shutdown_tx.send(true);
                    break;
                }
                Some(_) = conn_tasks.join_next(), if !conn_tasks.is_empty() => {}
                accept_res = listener.accept() => {
                    let Ok((stream, _peer)) = accept_res else {
                        continue;
                    };
                    let Ok(permit) = Arc::clone(&conn_semaphore).try_acquire_owned() else {
                        drop(stream);
                        continue;
                    };
                    let _ = stream.set_nodelay(true);
                    let io = TokioIo::new(stream);
                    let handler = Arc::clone(&handler);
                    let push_registry = push_registry.clone();
                    let expected_token = expected_token.clone();
                    let server_vapid_pub = Arc::clone(&server_vapid_pub);
                    let event_tx = event_tx.clone();
                    let mut watch_rx = conn_shutdown_rx.clone();
                    let svc_shutdown_rx = conn_shutdown_rx.clone();

                    conn_tasks.spawn(async move {
                        let _permit = permit;
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let handler = Arc::clone(&handler);
                            let push_registry = push_registry.clone();
                            let expected_token = expected_token.clone();
                            let server_vapid_pub = Arc::clone(&server_vapid_pub);
                            let event_tx = event_tx.clone();
                            let shutdown_rx = svc_shutdown_rx.clone();
                            async move {
                                Ok::<_, Infallible>(
                                    handle_interactive_ui_request(
                                        handler,
                                        push_registry,
                                        expected_token,
                                        server_vapid_pub,
                                        local_addr,
                                        event_tx,
                                        shutdown_rx,
                                        req,
                                    )
                                    .await,
                                )
                            }
                        });

                        let conn = http1::Builder::new()
                            .timer(TokioTimer::new())
                            .header_read_timeout(UI_HEADER_READ_TIMEOUT)
                            .serve_connection(io, svc);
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

    Ok(UiServerHandle {
        local_addr,
        shutdown_tx: Some(shutdown_tx),
        join_handle: Some(join_handle),
    })
}

async fn handle_ui_request(
    provider: SnapshotProvider,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    let method = req.method().clone();
    let path = req.uri().path().to_owned();

    if method != Method::GET {
        if is_known_static_asset_path(&path) || path == "/healthz" || path == "/api/snapshot" {
            return method_not_allowed_response("GET");
        }
        return json_error_response(StatusCode::NOT_FOUND, "not found");
    }

    if let Some(static_resp) = try_serve_static_asset(&path) {
        return static_resp;
    }

    match path.as_str() {
        "/healthz" => build_response(
            StatusCode::OK,
            "application/json",
            "no-store",
            Bytes::from(
                json!({
                    "status": "ok",
                    "service": "makefast-ui"
                })
                .to_string(),
            ),
        ),
        "/api/snapshot" => {
            let snap_res = tokio::task::spawn_blocking(move || provider()).await;
            match snap_res {
                Ok(Ok(snapshot)) => serialize_json_response(&snapshot),
                Ok(Err(err)) => {
                    json_error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
                }
                Err(join_err) => json_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("snapshot task panicked: {join_err}"),
                ),
            }
        }
        _ => json_error_response(StatusCode::NOT_FOUND, "not found"),
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_interactive_ui_request(
    handler: Arc<dyn InteractiveConsoleHandler>,
    push_registry: PushSubscriptionRegistry,
    expected_token: Option<Arc<str>>,
    server_vapid_pub: Arc<str>,
    bound_addr: SocketAddr,
    event_tx: broadcast::Sender<String>,
    shutdown_rx: watch::Receiver<bool>,
    req: Request<Incoming>,
) -> Response<UiBody> {
    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    let query = req.uri().query().map(str::to_owned);

    // Protect loopback API routes against DNS-rebinding and cross-origin attacks.
    if path.starts_with("/api/") && bound_addr.ip().is_loopback() {
        if expected_token.is_none() {
            let host_ok = req
                .headers()
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|h| is_allowed_loopback_host(h, bound_addr));
            if !host_ok {
                return full_to_ui_body(json_error_response(
                    StatusCode::FORBIDDEN,
                    "forbidden Host header for unauthenticated loopback UI server",
                ));
            }
        }
        if let Some(origin_val) = req.headers().get(header::ORIGIN) {
            let origin_ok = origin_val
                .to_str()
                .is_ok_and(|o| is_allowed_loopback_origin(o, bound_addr));
            if !origin_ok {
                return full_to_ui_body(json_error_response(
                    StatusCode::FORBIDDEN,
                    "forbidden cross-origin console request",
                ));
            }
        }
        if method != Method::GET && method != Method::HEAD {
            if let Some(sfs) = req
                .headers()
                .get("sec-fetch-site")
                .and_then(|v| v.to_str().ok())
            {
                if sfs.eq_ignore_ascii_case("cross-site") {
                    return full_to_ui_body(json_error_response(
                        StatusCode::FORBIDDEN,
                        "forbidden cross-site console mutation",
                    ));
                }
            }
        }
    }

    if method == Method::GET {
        if let Some(static_resp) = try_serve_static_asset(&path) {
            return full_to_ui_body(static_resp);
        }
        if path == "/healthz" {
            return full_to_ui_body(build_response(
                StatusCode::OK,
                "application/json",
                "no-store",
                Bytes::from(
                    json!({
                        "status": "ok",
                        "service": "makefast-ui",
                        "interactive": true
                    })
                    .to_string(),
                ),
            ));
        }
        if path == "/api/push/vapid-public-key" {
            let pub_key = handler
                .vapid_public_key_base64url()
                .unwrap_or_else(|| server_vapid_pub.to_string());
            return full_to_ui_body(serialize_json_response(&json!({
                "public_key": pub_key,
            })));
        }
    }

    match (method, path.as_str()) {
        (Method::GET, "/api/snapshot") => {
            if !verify_bearer_header(
                expected_token.as_deref(),
                req.headers().get(header::AUTHORIZATION),
            ) {
                return full_to_ui_body(json_error_response(
                    StatusCode::UNAUTHORIZED,
                    "missing or invalid bearer token",
                ));
            }
            let res = tokio::task::spawn_blocking(move || handler.extended_snapshot()).await;
            full_to_ui_body(match res {
                Ok(Ok(ext)) => serialize_json_response(&ext.snapshot),
                Ok(Err(err)) => {
                    json_error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
                }
                Err(join_err) => json_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("snapshot task panicked: {join_err}"),
                ),
            })
        }
        (Method::GET, "/api/extended-snapshot") => {
            if !verify_bearer_header(
                expected_token.as_deref(),
                req.headers().get(header::AUTHORIZATION),
            ) {
                return full_to_ui_body(json_error_response(
                    StatusCode::UNAUTHORIZED,
                    "missing or invalid bearer token",
                ));
            }
            let sub_count = push_registry.len();
            let res = tokio::task::spawn_blocking(move || handler.extended_snapshot()).await;
            full_to_ui_body(match res {
                Ok(Ok(mut ext)) => {
                    ext.push_subscriptions_count = ext.push_subscriptions_count.max(sub_count);
                    serialize_json_response(&ext)
                }
                Ok(Err(err)) => {
                    json_error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
                }
                Err(join_err) => json_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("extended snapshot task panicked: {join_err}"),
                ),
            })
        }
        (Method::GET, "/api/v1/profiles") => {
            if !verify_bearer_header(
                expected_token.as_deref(),
                req.headers().get(header::AUTHORIZATION),
            ) {
                return full_to_ui_body(json_error_response(
                    StatusCode::UNAUTHORIZED,
                    "missing or invalid bearer token",
                ));
            }
            let res = tokio::task::spawn_blocking(move || handler.extended_snapshot()).await;
            full_to_ui_body(match res {
                Ok(Ok(ext)) => serialize_json_response(&json!({
                    "profiles": ext.feature_profiles,
                })),
                Ok(Err(err)) => {
                    json_error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
                }
                Err(join_err) => json_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("profiles task panicked: {join_err}"),
                ),
            })
        }
        (Method::GET, "/api/v1/replays") => {
            if !verify_bearer_header(
                expected_token.as_deref(),
                req.headers().get(header::AUTHORIZATION),
            ) {
                return full_to_ui_body(json_error_response(
                    StatusCode::UNAUTHORIZED,
                    "missing or invalid bearer token",
                ));
            }
            let res = tokio::task::spawn_blocking(move || handler.extended_snapshot()).await;
            full_to_ui_body(match res {
                Ok(Ok(ext)) => serialize_json_response(&json!({
                    "sessions": ext.replay_sessions,
                })),
                Ok(Err(err)) => {
                    json_error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
                }
                Err(join_err) => json_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("replays task panicked: {join_err}"),
                ),
            })
        }
        (Method::GET, "/api/v1/tests/source") => {
            if !verify_bearer_header(
                expected_token.as_deref(),
                req.headers().get(header::AUTHORIZATION),
            ) {
                return full_to_ui_body(json_error_response(
                    StatusCode::UNAUTHORIZED,
                    "missing or invalid bearer token",
                ));
            }
            let test_id =
                parse_query_param_decoded(query.as_deref(), "test_id").unwrap_or_default();
            let test_name =
                parse_query_param_decoded(query.as_deref(), "test_name").unwrap_or_default();
            let res = tokio::task::spawn_blocking(move || {
                handler.inspect_test_source(&test_id, &test_name)
            })
            .await;
            full_to_ui_body(match res {
                Ok(Ok(inspection)) => serialize_json_response(&inspection),
                Ok(Err(err)) => {
                    json_error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
                }
                Err(join_err) => json_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("test source inspection task panicked: {join_err}"),
                ),
            })
        }
        (Method::GET, "/api/v1/events") => {
            if !verify_bearer_header(
                expected_token.as_deref(),
                req.headers().get(header::AUTHORIZATION),
            ) {
                return full_to_ui_body(json_error_response(
                    StatusCode::UNAUTHORIZED,
                    "missing or invalid bearer token",
                ));
            }
            handle_ui_sse_events(event_tx, query.as_deref(), shutdown_rx)
        }
        (Method::GET, "/api/v1/query") => {
            if !verify_bearer_header(
                expected_token.as_deref(),
                req.headers().get(header::AUTHORIZATION),
            ) {
                return full_to_ui_body(json_error_response(
                    StatusCode::UNAUTHORIZED,
                    "missing or invalid bearer token",
                ));
            }
            let Some(promql_query) = parse_query_param_decoded(query.as_deref(), "query")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            else {
                return full_to_ui_body(prom_error_response(
                    StatusCode::BAD_REQUEST,
                    "missing required query parameter `query`",
                ));
            };
            let time_sec = match parse_query_param_decoded(query.as_deref(), "time")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            {
                Some(raw_time) => match parse_prom_timestamp_ms(&raw_time) {
                    Ok(ms) => Some((ms as f64) / 1_000.0),
                    Err(err) => {
                        return full_to_ui_body(prom_error_response(
                            StatusCode::BAD_REQUEST,
                            err.to_string(),
                        ));
                    }
                },
                None => None,
            };
            let res = tokio::task::spawn_blocking(move || {
                handler.query_promql_instant(&promql_query, time_sec)
            })
            .await;
            full_to_ui_body(match res {
                Ok(Ok(val)) => serialize_json_response(&normalize_prom_success_envelope(val)),
                Ok(Err(err)) => prom_error_response(StatusCode::BAD_REQUEST, err.to_string()),
                Err(join_err) => prom_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("promql query task panicked: {join_err}"),
                ),
            })
        }
        (Method::GET, "/api/v1/query_range") => {
            if !verify_bearer_header(
                expected_token.as_deref(),
                req.headers().get(header::AUTHORIZATION),
            ) {
                return full_to_ui_body(json_error_response(
                    StatusCode::UNAUTHORIZED,
                    "missing or invalid bearer token",
                ));
            }
            let Some(promql_query) = parse_query_param_decoded(query.as_deref(), "query")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            else {
                return full_to_ui_body(prom_error_response(
                    StatusCode::BAD_REQUEST,
                    "missing required query parameter `query`",
                ));
            };
            let now_sec = (chrono::Utc::now().timestamp_millis() as f64) / 1_000.0;
            let end_sec = match parse_query_param_decoded(query.as_deref(), "end")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            {
                Some(raw_end) => match parse_prom_timestamp_ms(&raw_end) {
                    Ok(ms) => (ms as f64) / 1_000.0,
                    Err(err) => {
                        return full_to_ui_body(prom_error_response(
                            StatusCode::BAD_REQUEST,
                            err.to_string(),
                        ));
                    }
                },
                None => now_sec,
            };
            let start_sec = match parse_query_param_decoded(query.as_deref(), "start")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            {
                Some(raw_start) => match parse_prom_timestamp_ms(&raw_start) {
                    Ok(ms) => (ms as f64) / 1_000.0,
                    Err(err) => {
                        return full_to_ui_body(prom_error_response(
                            StatusCode::BAD_REQUEST,
                            err.to_string(),
                        ));
                    }
                },
                None => end_sec - 3_600.0,
            };
            let step_sec = match parse_query_param_decoded(query.as_deref(), "step")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            {
                Some(raw_step) => match parse_prom_step_ms(&raw_step) {
                    Ok(ms) => (ms as f64) / 1_000.0,
                    Err(err) => {
                        return full_to_ui_body(prom_error_response(
                            StatusCode::BAD_REQUEST,
                            err.to_string(),
                        ));
                    }
                },
                None => 60.0,
            };
            let res = tokio::task::spawn_blocking(move || {
                handler.query_promql_range(&promql_query, start_sec, end_sec, step_sec)
            })
            .await;
            full_to_ui_body(match res {
                Ok(Ok(val)) => serialize_json_response(&normalize_prom_success_envelope(val)),
                Ok(Err(err)) => prom_error_response(StatusCode::BAD_REQUEST, err.to_string()),
                Err(join_err) => prom_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("promql query_range task panicked: {join_err}"),
                ),
            })
        }
        (Method::GET, "/api/v1/labels") => {
            if !verify_bearer_header(
                expected_token.as_deref(),
                req.headers().get(header::AUTHORIZATION),
            ) {
                return full_to_ui_body(json_error_response(
                    StatusCode::UNAUTHORIZED,
                    "missing or invalid bearer token",
                ));
            }
            let res = tokio::task::spawn_blocking(move || handler.list_promql_labels()).await;
            full_to_ui_body(match res {
                Ok(Ok(labels)) => serialize_json_response(&json!({
                    "status": "success",
                    "data": labels,
                })),
                Ok(Err(err)) => {
                    prom_error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
                }
                Err(join_err) => prom_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("promql labels task panicked: {join_err}"),
                ),
            })
        }
        (Method::GET, "/api/v1/telemetry/summary") => {
            if !verify_bearer_header(
                expected_token.as_deref(),
                req.headers().get(header::AUTHORIZATION),
            ) {
                return full_to_ui_body(json_error_response(
                    StatusCode::UNAUTHORIZED,
                    "missing or invalid bearer token",
                ));
            }
            let res = tokio::task::spawn_blocking(move || handler.extended_snapshot()).await;
            full_to_ui_body(match res {
                Ok(Ok(ext)) => serialize_json_response(&ext.telemetry_summary),
                Ok(Err(err)) => {
                    json_error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
                }
                Err(join_err) => json_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("telemetry summary task panicked: {join_err}"),
                ),
            })
        }
        (Method::GET, "/api/v1/profiles/aggregate") => {
            if !verify_bearer_header(
                expected_token.as_deref(),
                req.headers().get(header::AUTHORIZATION),
            ) {
                return full_to_ui_body(json_error_response(
                    StatusCode::UNAUTHORIZED,
                    "missing or invalid bearer token",
                ));
            }
            let res = tokio::task::spawn_blocking(move || handler.extended_snapshot()).await;
            full_to_ui_body(match res {
                Ok(Ok(ext)) => serialize_json_response(&ext.feature_aggregate),
                Ok(Err(err)) => {
                    json_error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
                }
                Err(join_err) => json_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("profile aggregate task panicked: {join_err}"),
                ),
            })
        }
        (
            Method::POST,
            "/api/actions/ack-alarm"
            | "/api/actions/approve-pr"
            | "/api/actions/destroy-fork"
            | "/api/push/subscribe"
            | "/api/v1/tests/replay"
            | "/api/v1/profiles/auto-measure"
            | "/api/v1/profiles/export-tests"
            | "/api/v1/ci/init"
            | "/api/v1/ci/optimize",
        ) => {
            if let Some(origin_val) = req.headers().get(header::ORIGIN) {
                let origin_ok = origin_val
                    .to_str()
                    .is_ok_and(|o| is_allowed_loopback_origin(o, bound_addr));
                if !origin_ok {
                    return full_to_ui_body(json_error_response(
                        StatusCode::FORBIDDEN,
                        "forbidden cross-origin console request",
                    ));
                }
            }

            if !verify_bearer_header(
                expected_token.as_deref(),
                req.headers().get(header::AUTHORIZATION),
            ) {
                return full_to_ui_body(json_error_response(
                    StatusCode::UNAUTHORIZED,
                    "missing or invalid bearer token",
                ));
            }

            if !is_json_content_type(req.headers().get(header::CONTENT_TYPE)) {
                return full_to_ui_body(json_error_response(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    "Content-Type must be application/json",
                ));
            }

            let body_bytes = match read_limited_ui_body(req.into_body()).await {
                Ok(b) => b,
                Err(resp) => return full_to_ui_body(*resp),
            };

            let resp = match path.as_str() {
                "/api/actions/ack-alarm" => {
                    let parsed: AckAlarmRequest = match serde_json::from_slice(&body_bytes) {
                        Ok(v) => v,
                        Err(e) => {
                            return full_to_ui_body(json_error_response(
                                StatusCode::BAD_REQUEST,
                                format!("invalid ack-alarm JSON: {e}"),
                            ));
                        }
                    };
                    if parsed.alarm_id.trim().is_empty() || parsed.actor.trim().is_empty() {
                        return full_to_ui_body(json_error_response(
                            StatusCode::BAD_REQUEST,
                            "alarm_id and actor must not be empty",
                        ));
                    }
                    let res = tokio::task::spawn_blocking(move || handler.ack_alarm(parsed)).await;
                    match res {
                        Ok(Ok(alarm)) => {
                            emit_ui_sse_event(
                                &event_tx,
                                "alarm.acknowledged",
                                json!({ "alarm_id": alarm.alarm_id }),
                            );
                            serialize_json_response(&json!({
                                "acknowledged": true,
                                "alarm": alarm,
                            }))
                        }
                        Ok(Err(err)) => {
                            json_error_response(StatusCode::BAD_REQUEST, err.to_string())
                        }
                        Err(join_err) => json_error_response(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            format!("ack-alarm task panicked: {join_err}"),
                        ),
                    }
                }
                "/api/actions/approve-pr" => {
                    let parsed: ApprovePrRequest = match serde_json::from_slice(&body_bytes) {
                        Ok(v) => v,
                        Err(e) => {
                            return full_to_ui_body(json_error_response(
                                StatusCode::BAD_REQUEST,
                                format!("invalid approve-pr JSON: {e}"),
                            ));
                        }
                    };
                    if parsed.commit_sha.trim().is_empty() || parsed.actor.trim().is_empty() {
                        return full_to_ui_body(json_error_response(
                            StatusCode::BAD_REQUEST,
                            "commit_sha and actor must not be empty",
                        ));
                    }
                    let meta_repo = parsed.repo.clone();
                    let meta_pr = parsed.pr_number;
                    let meta_sha = parsed.commit_sha.clone();
                    let meta_actor = parsed.actor.clone();
                    let meta_approved = parsed.approved;
                    let res = tokio::task::spawn_blocking(move || handler.approve_pr(parsed)).await;
                    match res {
                        Ok(Ok(detail)) => {
                            let resolved_repo = if meta_repo.trim().is_empty() {
                                detail
                                    .get("repo")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string()
                            } else {
                                meta_repo
                            };
                            emit_ui_sse_event(
                                &event_tx,
                                "pr.approval_recorded",
                                json!({ "repo": resolved_repo, "pr_number": meta_pr, "approved": meta_approved }),
                            );
                            serialize_json_response(&json!({
                                "recorded": true,
                                "repo": resolved_repo,
                                "pr_number": meta_pr,
                                "commit_sha": meta_sha,
                                "actor": meta_actor,
                                "approved": meta_approved,
                                "detail": detail,
                            }))
                        }
                        Ok(Err(err)) => {
                            json_error_response(StatusCode::BAD_REQUEST, err.to_string())
                        }
                        Err(join_err) => json_error_response(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            format!("approve-pr task panicked: {join_err}"),
                        ),
                    }
                }
                "/api/actions/destroy-fork" => {
                    let parsed: DestroyForkRequest = match serde_json::from_slice(&body_bytes) {
                        Ok(v) => v,
                        Err(e) => {
                            return full_to_ui_body(json_error_response(
                                StatusCode::BAD_REQUEST,
                                format!("invalid destroy-fork JSON: {e}"),
                            ));
                        }
                    };
                    if parsed.fork_id.trim().is_empty() {
                        return full_to_ui_body(json_error_response(
                            StatusCode::BAD_REQUEST,
                            "fork_id must not be empty",
                        ));
                    }
                    let fork_id = parsed.fork_id.clone();
                    let res =
                        tokio::task::spawn_blocking(move || handler.destroy_fork(parsed)).await;
                    match res {
                        Ok(Ok(removed)) => {
                            emit_ui_sse_event(
                                &event_tx,
                                "fork.destroyed",
                                json!({ "fork_id": fork_id, "removed": removed }),
                            );
                            serialize_json_response(&json!({
                                "fork_id": fork_id,
                                "removed": removed,
                            }))
                        }
                        Ok(Err(err)) => {
                            json_error_response(StatusCode::BAD_REQUEST, err.to_string())
                        }
                        Err(join_err) => json_error_response(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            format!("destroy-fork task panicked: {join_err}"),
                        ),
                    }
                }
                "/api/push/subscribe" => {
                    let parsed: PushSubscriptionRequest = match serde_json::from_slice(&body_bytes)
                    {
                        Ok(v) => v,
                        Err(e) => {
                            return full_to_ui_body(json_error_response(
                                StatusCode::BAD_REQUEST,
                                format!("invalid push subscription JSON: {e}"),
                            ));
                        }
                    };
                    if let Err(err) = crate::web_push::validate_push_subscription_request(&parsed) {
                        return full_to_ui_body(json_error_response(
                            StatusCode::BAD_REQUEST,
                            err.to_string(),
                        ));
                    }
                    let parsed_for_registry = parsed.clone();
                    let res = tokio::task::spawn_blocking(move || {
                        handler.register_push_subscription(parsed)
                    })
                    .await;
                    match res {
                        Ok(Ok(())) => {
                            let count = push_registry.upsert(parsed_for_registry);
                            emit_ui_sse_event(
                                &event_tx,
                                "push.subscribed",
                                json!({ "push_subscriptions_count": count }),
                            );
                            serialize_json_response(&json!({
                                "subscribed": true,
                                "push_subscriptions_count": count,
                            }))
                        }
                        Ok(Err(err)) => {
                            json_error_response(StatusCode::BAD_REQUEST, err.to_string())
                        }
                        Err(join_err) => json_error_response(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            format!("push subscribe task panicked: {join_err}"),
                        ),
                    }
                }
                "/api/v1/tests/replay" => {
                    let parsed: TestReplayRequest = match serde_json::from_slice(&body_bytes) {
                        Ok(v) => v,
                        Err(e) => {
                            return full_to_ui_body(json_error_response(
                                StatusCode::BAD_REQUEST,
                                format!("invalid test replay JSON: {e}"),
                            ));
                        }
                    };
                    if parsed.test_id.trim().is_empty() && parsed.test_name.trim().is_empty() {
                        return full_to_ui_body(json_error_response(
                            StatusCode::BAD_REQUEST,
                            "test_id or test_name must not be empty",
                        ));
                    }
                    let res =
                        tokio::task::spawn_blocking(move || handler.replay_test(parsed)).await;
                    match res {
                        Ok(Ok(result)) => {
                            emit_ui_sse_event(
                                &event_tx,
                                "test.replayed",
                                json!({
                                    "test_id": result.test_id,
                                    "passed": result.passed,
                                    "fork_id": result.fork_id,
                                }),
                            );
                            serialize_json_response(&result)
                        }
                        Ok(Err(err)) => {
                            json_error_response(StatusCode::BAD_REQUEST, err.to_string())
                        }
                        Err(join_err) => json_error_response(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            format!("test replay task panicked: {join_err}"),
                        ),
                    }
                }
                "/api/v1/profiles/auto-measure" => {
                    let parsed: AutoMeasureRequest = if body_bytes.is_empty() {
                        AutoMeasureRequest::default()
                    } else {
                        match serde_json::from_slice(&body_bytes) {
                            Ok(v) => v,
                            Err(e) => {
                                return full_to_ui_body(json_error_response(
                                    StatusCode::BAD_REQUEST,
                                    format!("invalid auto-measure JSON: {e}"),
                                ));
                            }
                        }
                    };
                    emit_ui_sse_event(
                        &event_tx,
                        "auto_measure.progress",
                        json!({
                            "stage": "forking_and_measuring",
                            "detail": "Materializing ephemeral CoW forks, exploring diff, and profiling A/B workloads",
                        }),
                    );
                    let res =
                        tokio::task::spawn_blocking(move || handler.auto_measure_profile(parsed))
                            .await;
                    match res {
                        Ok(Ok(result)) => {
                            emit_ui_sse_event(
                                &event_tx,
                                "profile.auto_measured",
                                json!({
                                    "profile_id": result.profile.profile_id,
                                    "feature_name": result.profile.feature_name,
                                    "verdict": result.profile.delta.verdict,
                                }),
                            );
                            serialize_json_response(&result)
                        }
                        Ok(Err(err)) => {
                            json_error_response(StatusCode::BAD_REQUEST, err.to_string())
                        }
                        Err(join_err) => json_error_response(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            format!("auto-measure task panicked: {join_err}"),
                        ),
                    }
                }
                "/api/v1/profiles/export-tests" => {
                    let parsed: ExportProfileTestsRequest =
                        match serde_json::from_slice(&body_bytes) {
                            Ok(v) => v,
                            Err(e) => {
                                return full_to_ui_body(json_error_response(
                                    StatusCode::BAD_REQUEST,
                                    format!("invalid export-tests JSON: {e}"),
                                ));
                            }
                        };
                    if parsed.profile_id.trim().is_empty() {
                        return full_to_ui_body(json_error_response(
                            StatusCode::BAD_REQUEST,
                            "profile_id must not be empty",
                        ));
                    }
                    let res =
                        tokio::task::spawn_blocking(move || handler.export_profile_tests(parsed))
                            .await;
                    match res {
                        Ok(Ok(result)) => {
                            emit_ui_sse_event(
                                &event_tx,
                                "profile.tests_exported",
                                json!({
                                    "profile_id": result.profile_id,
                                    "target_dir": result.target_dir,
                                    "exported_count": result.exported_files.len(),
                                }),
                            );
                            serialize_json_response(&result)
                        }
                        Ok(Err(err)) => {
                            json_error_response(StatusCode::BAD_REQUEST, err.to_string())
                        }
                        Err(join_err) => json_error_response(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            format!("export-tests task panicked: {join_err}"),
                        ),
                    }
                }
                "/api/v1/ci/init" => {
                    let parsed: CiInitRequest = if body_bytes.is_empty() {
                        CiInitRequest::default()
                    } else {
                        match serde_json::from_slice(&body_bytes) {
                            Ok(v) => v,
                            Err(e) => {
                                return full_to_ui_body(json_error_response(
                                    StatusCode::BAD_REQUEST,
                                    format!("invalid ci-init JSON: {e}"),
                                ));
                            }
                        }
                    };
                    let res = tokio::task::spawn_blocking(move || handler.ci_init(parsed)).await;
                    match res {
                        Ok(Ok(result)) => {
                            emit_ui_sse_event(
                                &event_tx,
                                "ci.initialized",
                                json!({
                                    "workflow_path": result.workflow_path,
                                    "written": result.written,
                                }),
                            );
                            serialize_json_response(&result)
                        }
                        Ok(Err(err)) => {
                            json_error_response(StatusCode::BAD_REQUEST, err.to_string())
                        }
                        Err(join_err) => json_error_response(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            format!("ci-init task panicked: {join_err}"),
                        ),
                    }
                }
                "/api/v1/ci/optimize" => {
                    let parsed: CiOptimizationRequest = if body_bytes.is_empty() {
                        CiOptimizationRequest::default()
                    } else {
                        match serde_json::from_slice(&body_bytes) {
                            Ok(v) => v,
                            Err(e) => {
                                return full_to_ui_body(json_error_response(
                                    StatusCode::BAD_REQUEST,
                                    format!("invalid ci-optimize JSON: {e}"),
                                ));
                            }
                        }
                    };
                    let res =
                        tokio::task::spawn_blocking(move || handler.ci_optimize(parsed)).await;
                    match res {
                        Ok(Ok(result)) => {
                            emit_ui_sse_event(
                                &event_tx,
                                "ci.optimized",
                                json!({
                                    "report_id": result.report_id,
                                    "speedup_factor": result.speedup_factor,
                                    "verified_empirically": result.verified_empirically,
                                }),
                            );
                            serialize_json_response(&result)
                        }
                        Ok(Err(err)) => {
                            json_error_response(StatusCode::BAD_REQUEST, err.to_string())
                        }
                        Err(join_err) => json_error_response(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            format!("ci-optimize task panicked: {join_err}"),
                        ),
                    }
                }
                _ => json_error_response(StatusCode::NOT_FOUND, "not found"),
            };
            full_to_ui_body(resp)
        }
        (
            _,
            "/healthz"
            | "/api/snapshot"
            | "/api/extended-snapshot"
            | "/api/push/vapid-public-key"
            | "/api/v1/events"
            | "/api/v1/profiles"
            | "/api/v1/profiles/aggregate"
            | "/api/v1/replays"
            | "/api/v1/tests/source"
            | "/api/v1/query"
            | "/api/v1/query_range"
            | "/api/v1/labels"
            | "/api/v1/telemetry/summary",
        ) => full_to_ui_body(method_not_allowed_response("GET")),
        (
            _,
            "/api/actions/ack-alarm"
            | "/api/actions/approve-pr"
            | "/api/actions/destroy-fork"
            | "/api/push/subscribe"
            | "/api/v1/tests/replay"
            | "/api/v1/profiles/auto-measure"
            | "/api/v1/profiles/export-tests"
            | "/api/v1/ci/init"
            | "/api/v1/ci/optimize",
        ) => full_to_ui_body(method_not_allowed_response("POST")),
        _ if is_known_static_asset_path(&path) => {
            full_to_ui_body(method_not_allowed_response("GET"))
        }
        _ => full_to_ui_body(json_error_response(StatusCode::NOT_FOUND, "not found")),
    }
}

fn full_to_ui_body(resp: Response<Full<Bytes>>) -> Response<UiBody> {
    resp.map(UiBody::Full)
}

fn emit_ui_sse_event(tx: &broadcast::Sender<String>, event_type: &str, payload: Value) {
    let data = json!({
        "event_type": event_type,
        "timestamp_utc": now_utc_rfc3339(),
        "payload": payload,
    });
    let frame = format!("event: makefast\ndata: {data}\n\n");
    let _ = tx.send(frame);
}

fn parse_query_bool(query: Option<&str>, key: &str) -> bool {
    let Some(q) = query else {
        return false;
    };
    for pair in q.split('&') {
        let mut parts = pair.splitn(2, '=');
        let k = parts.next().unwrap_or("");
        let v = parts.next().unwrap_or("");
        if k == key {
            return matches!(v.to_ascii_lowercase().as_str(), "true" | "1" | "yes");
        }
    }
    false
}

fn parse_query_param_decoded(query: Option<&str>, key: &str) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        let mut parts = pair.splitn(2, '=');
        let k = parts.next().unwrap_or("");
        let v = parts.next().unwrap_or("");
        if percent_decode_form(k) == key {
            return Some(percent_decode_form(v));
        }
    }
    None
}

fn percent_decode_form(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (hi, lo) {
                    out.push(((h << 4) | l) as u8);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn normalize_prom_success_envelope(val: Value) -> Value {
    if val.get("status").is_some() {
        val
    } else {
        json!({
            "status": "success",
            "data": val,
        })
    }
}

fn prom_error_response(status: StatusCode, message: impl Into<String>) -> Response<Full<Bytes>> {
    build_response(
        status,
        "application/json",
        "no-store",
        Bytes::from(
            json!({
                "status": "error",
                "errorType": if status == StatusCode::BAD_REQUEST { "bad_data" } else { "internal" },
                "error": message.into(),
            })
            .to_string(),
        ),
    )
}

fn handle_ui_sse_events(
    event_tx: broadcast::Sender<String>,
    query: Option<&str>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Response<UiBody> {
    let connected_frame = format!(
        "event: makefast\ndata: {}\n\n",
        json!({
            "event_type": "connected",
            "timestamp_utc": now_utc_rfc3339(),
            "service": "makefast-ui",
        })
    );

    if parse_query_bool(query, "once") {
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .header(header::CACHE_CONTROL, "no-cache")
            .header(header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY)
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
            .body(UiBody::Full(Full::new(Bytes::from(connected_frame))))
            .unwrap_or_else(|_| Response::new(UiBody::Full(Full::new(Bytes::new()))));
    }

    let mut bcast_rx = event_tx.subscribe();
    let (tx, rx) = mpsc::channel::<Bytes>(64);

    tokio::spawn(async move {
        if tx.send(Bytes::from(connected_frame)).await.is_err() {
            return;
        }
        let mut heartbeat = tokio::time::interval(Duration::from_secs(15));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Consume the immediate first tick so we wait a full 15s before sending the first refresh tick.
        heartbeat.tick().await;

        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            tokio::select! {
                _ = tx.closed() => break,
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = heartbeat.tick() => {
                    let tick_frame = format!(
                        "event: makefast\ndata: {}\n\n",
                        json!({
                            "event_type": "snapshot.refresh",
                            "timestamp_utc": now_utc_rfc3339(),
                        })
                    );
                    if tx.send(Bytes::from(tick_frame)).await.is_err() {
                        break;
                    }
                }
                recv_res = bcast_rx.recv() => {
                    match recv_res {
                        Ok(frame) => {
                            if tx.send(Bytes::from(frame)).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    });

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .header(header::CONNECTION, "keep-alive")
        .header(header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(UiBody::Sse(rx))
        .unwrap_or_else(|_| Response::new(UiBody::Full(Full::new(Bytes::new()))))
}

fn normalize_embedded_asset_key(path: &str) -> Option<&str> {
    if path == "/" || path == "/index.html" {
        return Some("index.html");
    }
    let rel = path.strip_prefix('/')?;
    if rel.is_empty() || rel.contains("..") || rel.contains('\\') {
        return None;
    }
    Some(rel)
}

fn is_known_static_asset_path(path: &str) -> bool {
    if matches!(
        path,
        "/" | "/index.html" | "/manifest.webmanifest" | "/sw.js" | "/icon.svg"
    ) {
        return true;
    }
    normalize_embedded_asset_key(path)
        .and_then(ConsoleDistAssets::get)
        .is_some()
}

fn content_type_for_asset_path(rel_path: &str) -> String {
    if rel_path.ends_with(".html") {
        "text/html; charset=utf-8".to_string()
    } else if rel_path.ends_with(".webmanifest") {
        "application/manifest+json; charset=utf-8".to_string()
    } else if rel_path.ends_with(".js") || rel_path.ends_with(".mjs") {
        "text/javascript; charset=utf-8".to_string()
    } else if rel_path.ends_with(".css") {
        "text/css; charset=utf-8".to_string()
    } else if rel_path.ends_with(".svg") {
        "image/svg+xml; charset=utf-8".to_string()
    } else if rel_path.ends_with(".json") {
        "application/json; charset=utf-8".to_string()
    } else {
        mime_guess::from_path(rel_path)
            .first_or_octet_stream()
            .essence_str()
            .to_string()
    }
}

fn cache_control_for_asset_path(rel_path: &str) -> &'static str {
    if rel_path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else if rel_path == "icon.svg" {
        "public, max-age=86400"
    } else {
        "no-cache"
    }
}

fn try_serve_static_asset(path: &str) -> Option<Response<Full<Bytes>>> {
    if let Some(rel_path) = normalize_embedded_asset_key(path) {
        if let Some(file) = ConsoleDistAssets::get(rel_path) {
            let content_type = content_type_for_asset_path(rel_path);
            let cache_control = cache_control_for_asset_path(rel_path);
            return Some(build_dynamic_content_type_response(
                StatusCode::OK,
                &content_type,
                cache_control,
                Bytes::copy_from_slice(file.data.as_ref()),
            ));
        }
    }

    match path {
        "/" | "/index.html" => Some(build_response(
            StatusCode::OK,
            "text/html; charset=utf-8",
            "no-cache",
            Bytes::from_static(INDEX_HTML.as_bytes()),
        )),
        "/manifest.webmanifest" => Some(build_response(
            StatusCode::OK,
            "application/manifest+json; charset=utf-8",
            "no-cache",
            Bytes::from_static(MANIFEST_JSON.as_bytes()),
        )),
        "/sw.js" => Some(build_response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            "no-cache",
            Bytes::from_static(SERVICE_WORKER_JS.as_bytes()),
        )),
        "/icon.svg" => Some(build_response(
            StatusCode::OK,
            "image/svg+xml; charset=utf-8",
            "public, max-age=3600",
            Bytes::from_static(ICON_SVG.as_bytes()),
        )),
        _ => None,
    }
}

fn is_allowed_loopback_host(host_header: &str, bound_addr: SocketAddr) -> bool {
    let trimmed = host_header.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.contains('/') || trimmed.contains('@') || trimmed.contains(' ')
    {
        return false;
    }

    let (host, port_opt): (&str, Option<&str>) =
        if let Some(after_bracket) = trimmed.strip_prefix("[::1]") {
            if after_bracket.is_empty() {
                ("[::1]", None)
            } else if let Some(p) = after_bracket.strip_prefix(':') {
                ("[::1]", Some(p))
            } else {
                return false;
            }
        } else if let Some((h, p)) = trimmed.rsplit_once(':') {
            (h, Some(p))
        } else {
            (trimmed.as_str(), None)
        };

    if !matches!(host, "localhost" | "127.0.0.1" | "[::1]") {
        return false;
    }

    match port_opt {
        None => bound_addr.port() == 80 || bound_addr.port() == 443,
        Some(p) => {
            !p.is_empty()
                && p.chars().all(|c| c.is_ascii_digit())
                && p.parse::<u16>().ok() == Some(bound_addr.port())
        }
    }
}

fn is_allowed_loopback_origin(origin: &str, bound_addr: SocketAddr) -> bool {
    let trimmed = origin.trim().to_ascii_lowercase();
    let (default_port, rest) = if let Some(r) = trimmed.strip_prefix("http://") {
        (80u16, r)
    } else if let Some(r) = trimmed.strip_prefix("https://") {
        (443u16, r)
    } else {
        return false;
    };
    let (host_port, trail) = rest.split_once('/').unwrap_or((rest, ""));
    if !trail.is_empty() || host_port.contains('?') || host_port.contains('#') {
        return false;
    }

    let (host, port_opt): (&str, Option<&str>) =
        if let Some(after_bracket) = host_port.strip_prefix("[::1]") {
            if after_bracket.is_empty() {
                ("[::1]", None)
            } else if let Some(p) = after_bracket.strip_prefix(':') {
                ("[::1]", Some(p))
            } else {
                return false;
            }
        } else if let Some((h, p)) = host_port.rsplit_once(':') {
            (h, Some(p))
        } else {
            (host_port, None)
        };

    if !matches!(host, "localhost" | "127.0.0.1" | "[::1]") {
        return false;
    }

    let origin_port = match port_opt {
        None => default_port,
        Some(p) => {
            if p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()) {
                return false;
            }
            match p.parse::<u16>() {
                Ok(port) if port > 0 => port,
                _ => return false,
            }
        }
    };

    origin_port == bound_addr.port()
}

fn is_json_content_type(content_type: Option<&header::HeaderValue>) -> bool {
    let Some(raw) = content_type.and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let media_type = raw.split(';').next().unwrap_or("").trim();
    media_type.eq_ignore_ascii_case("application/json")
}

fn verify_bearer_header(
    expected_token: Option<&str>,
    auth_header: Option<&header::HeaderValue>,
) -> bool {
    let Some(expected) = expected_token.map(str::trim).filter(|s| !s.is_empty()) else {
        return expected_token.is_none();
    };

    let Some(raw_header) = auth_header.and_then(|v| v.to_str().ok()) else {
        return false;
    };

    let trimmed = raw_header.trim();
    let Some(provided) = trimmed
        .strip_prefix("Bearer ")
        .or_else(|| trimmed.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };

    let expected_digest = Sha256::digest(expected.as_bytes());
    let provided_digest = Sha256::digest(provided.as_bytes());

    let digest_eq = expected_digest.as_slice().ct_eq(provided_digest.as_slice());
    let len_eq = expected.len().ct_eq(&provided.len());
    bool::from(digest_eq & len_eq)
}

async fn read_limited_ui_body(body: Incoming) -> Result<Bytes, Box<Response<Full<Bytes>>>> {
    match Limited::new(body, MAX_UI_POST_BODY_BYTES).collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(err) => {
            if err.downcast_ref::<LengthLimitError>().is_some() {
                Err(Box::new(json_error_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!("request body exceeds {MAX_UI_POST_BODY_BYTES} byte limit"),
                )))
            } else {
                Err(Box::new(json_error_response(
                    StatusCode::BAD_REQUEST,
                    format!("failed to read HTTP request body: {err}"),
                )))
            }
        }
    }
}

fn serialize_json_response<T: Serialize>(payload: &T) -> Response<Full<Bytes>> {
    match serde_json::to_vec(payload) {
        Ok(bytes) => build_response(
            StatusCode::OK,
            "application/json",
            "no-store",
            Bytes::from(bytes),
        ),
        Err(err) => json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("serialization error: {err}"),
        ),
    }
}

fn json_error_response(status: StatusCode, message: impl Into<String>) -> Response<Full<Bytes>> {
    build_response(
        status,
        "application/json",
        "no-store",
        Bytes::from(json!({ "error": message.into() }).to_string()),
    )
}

fn method_not_allowed_response(allow: &'static str) -> Response<Full<Bytes>> {
    Response::builder()
        .status(StatusCode::METHOD_NOT_ALLOWED)
        .header(header::ALLOW, allow)
        .header(header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Full::new(Bytes::new()))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
}

fn build_response(
    status: StatusCode,
    content_type: &'static str,
    cache_control: &'static str,
    body: Bytes,
) -> Response<Full<Bytes>> {
    build_dynamic_content_type_response(status, content_type, cache_control, body)
}

fn build_dynamic_content_type_response(
    status: StatusCode,
    content_type: &str,
    cache_control: &'static str,
    body: Bytes,
) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, cache_control)
        .header(header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Full::new(body.clone()))
        .unwrap_or_else(|_| Response::new(Full::new(body)))
}

#[cfg(test)]
mod design_system_tests {
    use super::*;

    const BANNED_LEGACY_BLUE_TOKENS: &[&str] = &[
        "#090d16", "#0b1220", "#0f1523", "#151e30", "#1c2840", "#5b8cff", "#38bdf8", "#2563eb",
        "#0284c7",
    ];

    #[test]
    fn kinetic_design_system_is_enforced_across_fallback_and_embedded_bundle() {
        for (name, content) in [
            ("ICON_SVG", ICON_SVG),
            ("MANIFEST_JSON", MANIFEST_JSON),
            ("INDEX_HTML", INDEX_HTML),
        ] {
            let lower = content.to_ascii_lowercase();
            for banned in BANNED_LEGACY_BLUE_TOKENS {
                assert!(
                    !lower.contains(banned),
                    "{name} still contains banned legacy blue token {banned}"
                );
            }
            assert!(
                lower.contains("#050506"),
                "{name} must use Noir Carbon surface #050506"
            );
        }

        let mut saw_css = false;
        for file_path in ConsoleDistAssets::iter() {
            if let Some(asset) = ConsoleDistAssets::get(file_path.as_ref()) {
                if let Ok(text) = std::str::from_utf8(asset.data.as_ref()) {
                    let lower = text.to_ascii_lowercase();
                    for banned in BANNED_LEGACY_BLUE_TOKENS {
                        assert!(
                            !lower.contains(banned),
                            "embedded ui/dist/{file_path} contains banned legacy blue token {banned}"
                        );
                    }
                    if file_path.ends_with(".css") {
                        saw_css = true;
                        assert!(
                            text.contains("kineticMarch"),
                            "embedded CSS {file_path} must include Kinetic Tri-Fork animations"
                        );
                        assert!(
                            text.contains("apple-stage-header")
                                && text.contains("flat-primary-nav")
                                && !text.contains("pipeline-overview-strip"),
                            "embedded CSS {file_path} must enforce flat primary navigation tokens without nested pipeline strip"
                        );
                        assert!(
                            lower.contains("#f5c518"),
                            "embedded CSS {file_path} must include signature accent #f5c518"
                        );
                    }
                }
            }
        }
        assert!(
            saw_css,
            "embedded ConsoleDistAssets must contain a compiled CSS bundle"
        );
    }
}
