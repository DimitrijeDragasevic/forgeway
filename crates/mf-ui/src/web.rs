//! Air-gapped single-binary Web Console and installable PWA (`makefast ui`).

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_protocol::{DashboardSnapshot, ProtocolError};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};

use crate::error::UiError;

/// Thread-safe callback supplying live [`DashboardSnapshot`] state to the Web Console and TUI.
pub type SnapshotProvider = Arc<dyn Fn() -> Result<DashboardSnapshot, ProtocolError> + Send + Sync>;

/// Strict Content-Security-Policy header enforced on the air-gapped Web Console.
pub const CONTENT_SECURITY_POLICY: &str =
    "default-src 'self'; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline'";

/// Self-contained SVG application icon served at `/icon.svg` for browser tabs and PWA installation.
pub const ICON_SVG: &str = r##"<svg viewBox="0 0 64 64" width="64" height="64" role="img" aria-label="Makefast">
  <rect x="4" y="4" width="56" height="56" rx="14" fill="#0b1220" stroke="#38bdf8" stroke-width="3"/>
  <path d="M16 44V20h7l9 13 9-13h7v24h-7V31l-9 12-9-12v13z" fill="#f8fafc"/>
  <circle cx="49" cy="15" r="4" fill="#22c55e"/>
</svg>
"##;

/// Self-contained Web App Manifest served at `/manifest.webmanifest`.
pub const MANIFEST_JSON: &str = r##"{
  "name": "Makefast Fleet & Proof Console",
  "short_name": "Makefast",
  "description": "Air-gapped CoW system fork, deterministic replay, PR proof gate, and signed DSSE audit console.",
  "start_url": "/",
  "scope": "/",
  "display": "standalone",
  "background_color": "#0b1220",
  "theme_color": "#0b1220",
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

/// Self-contained offline-capable Service Worker served at `/sw.js`.
pub const SERVICE_WORKER_JS: &str = r##"'use strict';

const CACHE_NAME = 'makefast-ui-v1';
const SHELL_ASSETS = ['/', '/manifest.webmanifest', '/icon.svg'];

self.addEventListener('install', (event) => {
  event.waitUntil(
    caches.open(CACHE_NAME).then((cache) => cache.addAll(SHELL_ASSETS))
  );
  self.skipWaiting();
});

self.addEventListener('activate', (event) => {
  event.waitUntil(
    caches.keys().then((keys) =>
      Promise.all(
        keys
          .filter((key) => key !== CACHE_NAME)
          .map((key) => caches.delete(key))
      )
    )
  );
  self.clients.claim();
});

self.addEventListener('fetch', (event) => {
  const req = event.request;
  if (req.method !== 'GET') {
    return;
  }
  const url = new URL(req.url);
  if (url.pathname === '/api/snapshot') {
    event.respondWith(
      fetch(req)
        .then((res) => {
          const clone = res.clone();
          caches.open(CACHE_NAME).then((cache) => cache.put(req, clone));
          return res;
        })
        .catch(() => caches.match(req))
    );
    return;
  }
  event.respondWith(
    caches.match(req).then((cached) => cached || fetch(req))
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
  <meta name="theme-color" content="#0b1220">
  <title>Makefast Console</title>
  <link rel="manifest" href="/manifest.webmanifest">
  <link rel="icon" href="/icon.svg" type="image/svg+xml">
  <style>
    :root {
      color-scheme: dark light;
      --bg: #0b1220;
      --surface: #111a2e;
      --surface-alt: #17233d;
      --border: #283858;
      --text: #f1f5f9;
      --muted: #94a3b8;
      --accent: #38bdf8;
      --ok: #22c55e;
      --ok-bg: rgba(34, 197, 94, 0.16);
      --warn: #f59e0b;
      --warn-bg: rgba(245, 158, 11, 0.16);
      --err: #ef4444;
      --err-bg: rgba(239, 68, 68, 0.16);
      --info-bg: rgba(56, 189, 248, 0.16);
      --mono: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
      --sans: system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
    }

    @media (prefers-color-scheme: light) {
      :root {
        --bg: #f8fafc;
        --surface: #ffffff;
        --surface-alt: #f1f5f9;
        --border: #cbd5e1;
        --text: #0f172a;
        --muted: #475569;
        --accent: #0284c7;
        --ok: #15803d;
        --ok-bg: rgba(21, 128, 61, 0.12);
        --warn: #b45309;
        --warn-bg: rgba(180, 83, 9, 0.12);
        --err: #b91c1c;
        --err-bg: rgba(185, 28, 28, 0.12);
        --info-bg: rgba(2, 132, 199, 0.12);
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
      align-items: center;
      gap: 0.6rem;
    }

    button, select {
      font: inherit;
      font-size: 0.875rem;
      color: var(--text);
      background: var(--surface-alt);
      border: 1px solid var(--border);
      border-radius: 6px;
      padding: 0.42rem 0.75rem;
      cursor: pointer;
    }

    button:hover, select:hover {
      border-color: var(--accent);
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
        <rect x="2" y="2" width="28" height="28" rx="7" fill="#0b1220" stroke="#38bdf8" stroke-width="2"/>
        <path d="M8 22V10h3.5l4.5 6.5L20.5 10H24v12h-3.5v-6.5L16 21.5l-4.5-6V22z" fill="#f8fafc"/>
      </svg>
      <div>
        <div class="brand-title" id="hdr-project">Makefast Console</div>
      </div>
      <div class="meta-pills" id="hdr-badges"></div>
    </div>
    <div class="controls">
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
    <button type="button" class="tab-btn" role="tab" data-tab="receipts" aria-selected="false">Signed Audit Log</button>
  </nav>

  <main>
    <div class="status-banner">
      <span id="conn-status">Connecting to local Makefast snapshot API...</span>
      <span class="mono" id="pubkey-short"></span>
    </div>

    <section id="view-overview" role="tabpanel"></section>
    <section id="view-forks" role="tabpanel" hidden></section>
    <section id="view-runs" role="tabpanel" hidden></section>
    <section id="view-incidents" role="tabpanel" hidden></section>
    <section id="view-receipts" role="tabpanel" hidden></section>
  </main>

  <script>
    (function () {
      'use strict';

      let activeTab = 'overview';
      let pollTimer = null;
      let latestSnapshot = null;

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

      function renderHeader(snap) {
        document.getElementById('hdr-project').textContent = snap.project_name || 'Makefast Console';
        const badgesNode = document.getElementById('hdr-badges');
        const mode = String(snap.approval_mode || 'ask').toUpperCase();
        const cloud = snap.cloud ? String(snap.cloud).toUpperCase() : 'LOCAL';
        badgesNode.replaceChildren(
          badge('MODE: ' + mode, mode === 'AUTO' ? 'ok' : 'warn'),
          badge('CLOUD: ' + cloud, null)
        );
        const pk = String(snap.public_key_hex || '');
        document.getElementById('pubkey-short').textContent =
          pk ? 'Ed25519 Key: ' + pk.slice(0, 16) + '...' : '';
      }

      function renderOverview(snap) {
        const container = document.getElementById('view-overview');
        const forks = snap.active_forks || [];
        const runs = snap.recent_runs || [];
        const incidents = snap.recent_incidents || [];
        const jobs = snap.queued_jobs || [];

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

      function renderForks(snap) {
        const container = document.getElementById('view-forks');
        const rows = (snap.active_forks || []).map(function (f) {
          const sealed = Boolean(f.network_sealed);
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
            el('td', { className: 'mono', text: f.db_port ? String(f.db_port) : '-' })
          ]);
        });
        container.replaceChildren(
          buildTable(
            ['Fork ID', 'CoW Backend', 'Duration', 'Physical Delta vs Logical', 'Isolation', 'DB Port'],
            rows,
            'No active CoW forks.'
          )
        );
      }

      function renderRuns(snap) {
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

      function renderIncidents(snap) {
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

      function renderReceipts(snap) {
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

      function renderAll(snap) {
        renderHeader(snap);
        renderOverview(snap);
        renderForks(snap);
        renderRuns(snap);
        renderIncidents(snap);
        renderReceipts(snap);
      }

      function switchTab(tabName) {
        activeTab = tabName;
        const buttons = document.querySelectorAll('.tab-btn');
        buttons.forEach(function (btn) {
          const isMatch = btn.getAttribute('data-tab') === tabName;
          btn.setAttribute('aria-selected', isMatch ? 'true' : 'false');
        });
        ['overview', 'forks', 'runs', 'incidents', 'receipts'].forEach(function (name) {
          const panel = document.getElementById('view-' + name);
          if (panel) {
            panel.hidden = name !== tabName;
          }
        });
      }

      async function refreshSnapshot() {
        const statusEl = document.getElementById('conn-status');
        try {
          const res = await fetch('/api/snapshot', { cache: 'no-store' });
          if (!res.ok) {
            throw new Error('HTTP ' + res.status);
          }
          const data = await res.json();
          latestSnapshot = data;
          renderAll(data);
          statusEl.textContent = 'Live snapshot synced at ' + new Date().toISOString();
        } catch (err) {
          statusEl.textContent = 'Offline / snapshot refresh error: ' + String(err.message || err);
          if (latestSnapshot) {
            renderAll(latestSnapshot);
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

      document.getElementById('poll-select').addEventListener('change', function () {
        configurePolling();
      });

      if ('serviceWorker' in navigator) {
        navigator.serviceWorker.register('/sw.js').catch(function () {});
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

        loop {
            tokio::select! {
                _ = &mut shutdown_rx => {
                    let _ = conn_shutdown_tx.send(true);
                    break;
                }
                accept_res = listener.accept() => {
                    let Ok((stream, _peer)) = accept_res else {
                        continue;
                    };
                    let _ = stream.set_nodelay(true);
                    let io = TokioIo::new(stream);
                    let provider = Arc::clone(&provider);
                    let mut watch_rx = conn_shutdown_rx.clone();

                    conn_tasks.spawn(async move {
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let provider = Arc::clone(&provider);
                            async move {
                                Ok::<_, Infallible>(handle_ui_request(provider, req).await)
                            }
                        });

                        let conn = http1::Builder::new().serve_connection(io, svc);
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
        return match path.as_str() {
            "/"
            | "/index.html"
            | "/manifest.webmanifest"
            | "/sw.js"
            | "/icon.svg"
            | "/healthz"
            | "/api/snapshot" => Response::builder()
                .status(StatusCode::METHOD_NOT_ALLOWED)
                .header(header::ALLOW, "GET")
                .header(header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY)
                .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                .body(Full::new(Bytes::new()))
                .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()))),
            _ => build_response(
                StatusCode::NOT_FOUND,
                "application/json",
                "no-store",
                Bytes::from_static(br#"{"error":"not found"}"#),
            ),
        };
    }

    match path.as_str() {
        "/" | "/index.html" => build_response(
            StatusCode::OK,
            "text/html; charset=utf-8",
            "no-cache",
            Bytes::from_static(INDEX_HTML.as_bytes()),
        ),
        "/manifest.webmanifest" => build_response(
            StatusCode::OK,
            "application/manifest+json; charset=utf-8",
            "no-cache",
            Bytes::from_static(MANIFEST_JSON.as_bytes()),
        ),
        "/sw.js" => build_response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            "no-cache",
            Bytes::from_static(SERVICE_WORKER_JS.as_bytes()),
        ),
        "/icon.svg" => build_response(
            StatusCode::OK,
            "image/svg+xml; charset=utf-8",
            "public, max-age=3600",
            Bytes::from_static(ICON_SVG.as_bytes()),
        ),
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
                Ok(Ok(snapshot)) => match serde_json::to_vec(&snapshot) {
                    Ok(bytes) => build_response(
                        StatusCode::OK,
                        "application/json",
                        "no-store",
                        Bytes::from(bytes),
                    ),
                    Err(err) => build_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "application/json",
                        "no-store",
                        Bytes::from(
                            json!({
                                "error": format!("snapshot serialization error: {err}")
                            })
                            .to_string(),
                        ),
                    ),
                },
                Ok(Err(err)) => build_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "application/json",
                    "no-store",
                    Bytes::from(
                        json!({
                            "error": err.to_string()
                        })
                        .to_string(),
                    ),
                ),
                Err(join_err) => build_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "application/json",
                    "no-store",
                    Bytes::from(
                        json!({
                            "error": format!("snapshot task panicked: {join_err}")
                        })
                        .to_string(),
                    ),
                ),
            }
        }
        _ => build_response(
            StatusCode::NOT_FOUND,
            "application/json",
            "no-store",
            Bytes::from_static(br#"{"error":"not found"}"#),
        ),
    }
}

fn build_response(
    status: StatusCode,
    content_type: &'static str,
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
