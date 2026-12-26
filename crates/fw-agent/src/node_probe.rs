//! Zero-dependency Node.js runtime preload probe (`--require .forgeway-probe.cjs`).
//!
//! When Forgeway boots a Node.js / Next.js service inside an ephemeral fork, this module
//! injects a lightweight CommonJS preload hook using only Node.js built-ins (`http`,
//! `https`, `async_hooks`, `inspector`, `fs`, `crypto`, `module`):
//!
//! 1. Propagates W3C `traceparent` across async boundaries via `AsyncLocalStorage`.
//! 2. Emits real inbound `SERVER` HTTP spans and outbound `CLIENT` HTTP/`fetch` spans
//!    (automatically injecting `traceparent` downstream for service-to-service tracing
//!    and tagging external hosts as `EGRESS`).
//! 3. Hooks `pg` (`Client.prototype.query` / `Pool.prototype.query`) when loaded to
//!    capture real `db.system = "postgresql"` SQL query spans zero-config.
//! 4. Exposes `globalThis.__forgewaySpan(name, fn)` for optional feature-stage spans.
//! 5. Runs V8 `inspector` CPU sampling (`1000µs` interval, `~1%` overhead) and flushes
//!    `<FORGEWAY_CPUPROF_DIR>/node-<pid>.cpuprofile` + pending OTLP/JSON spans cleanly on
//!    `SIGTERM`/`SIGINT`/`beforeExit`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::AgentError;

pub const NODE_PROBE_FILENAME: &str = ".forgeway-probe.cjs";
pub const NODE_CPUPROF_DIRNAME: &str = ".forgeway-cpuprof";

/// Self-contained zero-dependency CommonJS preload script injected via `NODE_OPTIONS`.
pub const FORGEWAY_NODE_PROBE_CJS: &str = r#"'use strict';
if (globalThis.__FORGEWAY_PROBE_INSTALLED__) return;
globalThis.__FORGEWAY_PROBE_INSTALLED__ = true;

const http = require('node:http');
const https = require('node:https');
const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const Module = require('node:module');
const { AsyncLocalStorage } = require('node:async_hooks');

const OTLP_ENDPOINT = (process.env.OTEL_EXPORTER_OTLP_ENDPOINT || '').replace(/\/+$/, '');
const SERVICE_NAME = (process.env.OTEL_SERVICE_NAME || 'node-service').trim() || 'node-service';
const WORKLOAD_LABEL = (process.env.FORGEWAY_WORKLOAD_LABEL || '').trim();
const CPUPROF_DIR = (process.env.FORGEWAY_CPUPROF_DIR || '').trim();

const als = new AsyncLocalStorage();
const pendingSpans = [];
const origHttpRequest = http.request.bind(http);
const origHttpsRequest = https.request.bind(https);
const origHttpGet = http.get.bind(http);
const origHttpsGet = https.get.bind(https);

function randHex(bytes) {
  return crypto.randomBytes(bytes).toString('hex');
}

function nowNanosStr() {
  return (BigInt(Date.now()) * 1000000n).toString();
}

function hrNanos(startHr, startEpochMs) {
  const diffNs = process.hrtime.bigint() - startHr;
  return (BigInt(startEpochMs) * 1000000n + diffNs).toString();
}

function parseTraceparent(headerVal) {
  if (!headerVal) return null;
  const raw = Array.isArray(headerVal) ? headerVal[0] : String(headerVal);
  const parts = raw.trim().split('-');
  if (parts.length < 4) return null;
  const traceId = parts[1].toLowerCase();
  const parentSpanId = parts[2].toLowerCase();
  if (!/^[0-9a-f]{32}$/.test(traceId) || /^0+$/.test(traceId)) return null;
  if (!/^[0-9a-f]{16}$/.test(parentSpanId) || /^0+$/.test(parentSpanId)) return null;
  return { traceId, parentSpanId };
}

function toOtlpAttrs(map) {
  const out = [];
  for (const [key, val] of Object.entries(map)) {
    if (val === undefined || val === null) continue;
    const str = String(val);
    if (str.length === 0) continue;
    out.push({ key, value: { stringValue: str } });
  }
  return out;
}

function enqueueSpan(span) {
  if (!OTLP_ENDPOINT) return;
  pendingSpans.push(span);
  if (pendingSpans.length >= 24) {
    flushSpansAsync();
  }
}

function buildOtlpPayload(spans) {
  const resAttrs = { 'service.name': SERVICE_NAME };
  if (WORKLOAD_LABEL) resAttrs['workload.label'] = WORKLOAD_LABEL;
  return JSON.stringify({
    resourceSpans: [
      {
        resource: { attributes: toOtlpAttrs(resAttrs) },
        scopeSpans: [
          {
            scope: { name: 'forgeway.node.probe', version: '1.0.0' },
            spans,
          },
        ],
      },
    ],
  });
}

let inFlightFlushes = 0;
const flushWaiters = [];

function notifyFlushWaitersIfDrained() {
  if (inFlightFlushes === 0 && pendingSpans.length === 0 && flushWaiters.length > 0) {
    const waiters = flushWaiters.splice(0, flushWaiters.length);
    for (const fn of waiters) {
      try {
        fn();
      } catch {
        // ignore waiter callback errors during shutdown
      }
    }
  }
}

function flushSpansAsync(onDone) {
  if (typeof onDone === 'function') {
    flushWaiters.push(onDone);
  }
  if (!OTLP_ENDPOINT) {
    pendingSpans.length = 0;
    notifyFlushWaitersIfDrained();
    return;
  }
  if (pendingSpans.length === 0) {
    notifyFlushWaitersIfDrained();
    return;
  }
  const batch = pendingSpans.splice(0, pendingSpans.length);
  const body = Buffer.from(buildOtlpPayload(batch), 'utf8');
  let parsed;
  try {
    parsed = new URL(OTLP_ENDPOINT + '/v1/traces');
  } catch {
    notifyFlushWaitersIfDrained();
    return;
  }
  inFlightFlushes += 1;
  let settled = false;
  let gotResponse = false;
  const settle = () => {
    if (settled) return;
    settled = true;
    inFlightFlushes = Math.max(0, inFlightFlushes - 1);
    if (pendingSpans.length > 0) {
      flushSpansAsync();
    } else {
      notifyFlushWaitersIfDrained();
    }
  };
  const req = origHttpRequest(
    {
      protocol: parsed.protocol,
      hostname: parsed.hostname,
      port: parsed.port || 80,
      path: parsed.pathname,
      method: 'POST',
      headers: {
        'content-type': 'application/json',
        'content-length': body.length,
        connection: 'close',
      },
      timeout: 1500,
    },
    (res) => {
      gotResponse = true;
      res.resume();
      res.once('end', settle);
      res.once('close', settle);
    }
  );
  req.once('error', settle);
  req.once('close', () => {
    if (!gotResponse) settle();
  });
  req.once('timeout', () => {
    req.destroy(new Error('otlp flush timeout'));
  });
  req.end(body);
}

const flushTimer = setInterval(() => {
  flushSpansAsync();
}, 100);
if (typeof flushTimer.unref === 'function') flushTimer.unref();

// 1. Patch inbound http.Server.prototype.emit to create SERVER spans + AsyncLocalStorage context.
const origServerEmit = http.Server.prototype.emit;
http.Server.prototype.emit = function forgewayServerEmit(event, req, res, ...rest) {
  if (event !== 'request' || !req || !res) {
    return origServerEmit.call(this, event, req, res, ...rest);
  }
  const incoming = parseTraceparent(req.headers && req.headers.traceparent);
  const traceId = incoming ? incoming.traceId : randHex(16);
  const parentSpanId = incoming ? incoming.parentSpanId : '';
  const spanId = randHex(8);
  const startEpochMs = Date.now();
  const startHr = process.hrtime.bigint();
  const method = String(req.method || 'GET').toUpperCase();
  const rawUrl = String(req.url || '/');
  const routePath = rawUrl.split('?')[0] || '/';
  let finished = false;

  const finishSpan = () => {
    if (finished) return;
    finished = true;
    const status = Number(res.statusCode || 200);
    const attrs = {
      'http.request.method': method,
      'http.route': rawUrl,
      'url.path': routePath,
      'http.response.status_code': String(status),
    };
    if (WORKLOAD_LABEL) attrs['workload.label'] = WORKLOAD_LABEL;
    enqueueSpan({
      traceId,
      spanId,
      parentSpanId,
      name: `${method} ${rawUrl}`,
      kind: 2, // SPAN_KIND_SERVER
      startTimeUnixNano: (BigInt(startEpochMs) * 1000000n).toString(),
      endTimeUnixNano: hrNanos(startHr, startEpochMs),
      attributes: toOtlpAttrs(attrs),
      status: status >= 500 ? { code: 2, message: `HTTP ${status}` } : { code: 1 },
    });
  };
  res.once('finish', finishSpan);
  res.once('close', finishSpan);

  return als.run({ traceId, spanId }, () =>
    origServerEmit.call(this, event, req, res, ...rest)
  );
};

// 2. Patch outbound http.request / https.request to propagate traceparent & emit CLIENT spans.
function isOtlpSelfCall(hostname, port) {
  if (!OTLP_ENDPOINT) return false;
  try {
    const u = new URL(OTLP_ENDPOINT);
    const h = String(hostname || '').toLowerCase();
    const p = String(port || '');
    return (h === u.hostname || h === '127.0.0.1' || h === 'localhost') && p === String(u.port);
  } catch {
    return false;
  }
}

function wrapClientRequest(origFn, defaultProto) {
  return function forgewayClientRequest(...args) {
    const ctx = als.getStore();
    let urlObj = null;
    let optsIdx = 0;
    if (typeof args[0] === 'string' || args[0] instanceof URL) {
      try {
        urlObj = new URL(String(args[0]));
      } catch {
        urlObj = null;
      }
      optsIdx = typeof args[1] === 'object' && args[1] !== null && typeof args[1] !== 'function' ? 1 : -1;
    }
    const opts = optsIdx >= 0 ? Object.assign({}, args[optsIdx]) : {};
    const hostname = opts.hostname || opts.host || (urlObj && urlObj.hostname) || 'localhost';
    const port = opts.port || (urlObj && urlObj.port) || (defaultProto === 'https:' ? '443' : '80');

    if (isOtlpSelfCall(hostname, port)) {
      return origFn(...args);
    }

    const traceId = ctx ? ctx.traceId : randHex(16);
    const parentSpanId = ctx ? ctx.spanId : '';
    const spanId = randHex(8);
    const method = String(opts.method || 'GET').toUpperCase();
    const reqPath = opts.path || (urlObj ? `${urlObj.pathname}${urlObj.search}` : '/');

    // Inject W3C traceparent into outbound headers so downstream services join this trace.
    opts.headers = Object.assign({}, opts.headers || {});
    const hasTp = Object.keys(opts.headers).some((k) => k.toLowerCase() === 'traceparent');
    if (!hasTp) {
      opts.headers.traceparent = `00-${traceId}-${spanId}-01`;
    }

    const patchedArgs = args.slice();
    if (optsIdx >= 0) {
      patchedArgs[optsIdx] = opts;
    } else if (urlObj) {
      patchedArgs.splice(1, 0, opts);
    }

    const startEpochMs = Date.now();
    const startHr = process.hrtime.bigint();
    const clientReq = origFn(...patchedArgs);
    let recorded = false;
    const record = (statusCode, errMsg) => {
      if (recorded) return;
      recorded = true;
      const attrs = {
        'http.request.method': method,
        'http.route': reqPath,
        'url.path': String(reqPath).split('?')[0] || '/',
        'server.address': String(hostname),
        'server.port': String(port),
      };
      if (statusCode) attrs['http.response.status_code'] = String(statusCode);
      if (errMsg) attrs['error.message'] = String(errMsg);
      if (WORKLOAD_LABEL) attrs['workload.label'] = WORKLOAD_LABEL;
      enqueueSpan({
        traceId,
        spanId,
        parentSpanId,
        name: `${method} ${hostname}:${port}${reqPath}`,
        kind: 3, // SPAN_KIND_CLIENT
        startTimeUnixNano: (BigInt(startEpochMs) * 1000000n).toString(),
        endTimeUnixNano: hrNanos(startHr, startEpochMs),
        attributes: toOtlpAttrs(attrs),
        status: errMsg || statusCode >= 500 ? { code: 2, message: errMsg || `HTTP ${statusCode}` } : { code: 1 },
      });
    };

    clientReq.once('response', (res) => {
      res.once('end', () => record(res.statusCode || 200, null));
      res.once('close', () => record(res.statusCode || 200, null));
    });
    clientReq.once('error', (err) => {
      record(500, err && err.message ? err.message : 'request error');
    });
    return clientReq;
  };
}

http.request = wrapClientRequest(origHttpRequest, 'http:');
https.request = wrapClientRequest(origHttpsRequest, 'https:');
http.get = function forgewayHttpGet(...args) {
  const req = http.request(...args);
  req.end();
  return req;
};
https.get = function forgewayHttpsGet(...args) {
  const req = https.request(...args);
  req.end();
  return req;
};

// 3. Patch globalThis.fetch (Node 18+ undici) for outbound service-to-service & external egress spans.
if (typeof globalThis.fetch === 'function') {
  const origFetch = globalThis.fetch.bind(globalThis);
  globalThis.fetch = async function forgewayFetch(input, init) {
    let urlStr = '';
    if (typeof input === 'string') urlStr = input;
    else if (input instanceof URL) urlStr = input.toString();
    else if (input && typeof input.url === 'string') urlStr = input.url;

    let parsed = null;
    try {
      parsed = new URL(urlStr);
    } catch {
      parsed = null;
    }
    if (parsed && isOtlpSelfCall(parsed.hostname, parsed.port)) {
      return origFetch(input, init);
    }

    const ctx = als.getStore();
    const traceId = ctx ? ctx.traceId : randHex(16);
    const parentSpanId = ctx ? ctx.spanId : '';
    const spanId = randHex(8);
    const method = String((init && init.method) || (input && input.method) || 'GET').toUpperCase();
    const reqPath = parsed ? `${parsed.pathname}${parsed.search}` : urlStr || '/';
    const hostname = parsed ? parsed.hostname : 'unknown';
    const port = parsed ? (parsed.port || (parsed.protocol === 'https:' ? '443' : '80')) : '';

    const nextInit = Object.assign({}, init || {});
    const headers = new Headers((init && init.headers) || (input && input.headers) || undefined);
    if (!headers.has('traceparent')) {
      headers.set('traceparent', `00-${traceId}-${spanId}-01`);
    }
    nextInit.headers = headers;

    const startEpochMs = Date.now();
    const startHr = process.hrtime.bigint();
    try {
      const resp = await origFetch(input, nextInit);
      const attrs = {
        'http.request.method': method,
        'http.route': reqPath,
        'url.path': parsed ? parsed.pathname : reqPath,
        'server.address': hostname,
        'server.port': String(port),
        'http.response.status_code': String(resp.status),
      };
      if (WORKLOAD_LABEL) attrs['workload.label'] = WORKLOAD_LABEL;
      enqueueSpan({
        traceId,
        spanId,
        parentSpanId,
        name: `${method} ${hostname}${reqPath}`,
        kind: 3, // SPAN_KIND_CLIENT
        startTimeUnixNano: (BigInt(startEpochMs) * 1000000n).toString(),
        endTimeUnixNano: hrNanos(startHr, startEpochMs),
        attributes: toOtlpAttrs(attrs),
        status: resp.status >= 500 ? { code: 2, message: `HTTP ${resp.status}` } : { code: 1 },
      });
      return resp;
    } catch (err) {
      const msg = err && err.message ? err.message : String(err);
      const attrs = {
        'http.request.method': method,
        'http.route': reqPath,
        'server.address': hostname,
        'error.message': msg,
      };
      if (WORKLOAD_LABEL) attrs['workload.label'] = WORKLOAD_LABEL;
      enqueueSpan({
        traceId,
        spanId,
        parentSpanId,
        name: `${method} ${hostname}${reqPath}`,
        kind: 3,
        startTimeUnixNano: (BigInt(startEpochMs) * 1000000n).toString(),
        endTimeUnixNano: hrNanos(startHr, startEpochMs),
        attributes: toOtlpAttrs(attrs),
        status: { code: 2, message: msg },
      });
      throw err;
    }
  };
}

// 4. Zero-config `pg` SQL query span hook via Module._load.
function extractSqlOp(sql) {
  const s = String(sql || '').trim().replace(/^\/\*[\s\S]*?\*\//, '').trim();
  const words = s.split(/\s+/);
  const verb = (words[0] || 'SQL').toUpperCase();
  for (let i = 1; i < words.length - 1; i++) {
    const w = words[i].toUpperCase();
    if (w === 'FROM' || w === 'INTO' || w === 'UPDATE' || w === 'JOIN') {
      const tbl = words[i + 1].replace(/[^a-zA-Z0-9_.]/g, '');
      if (tbl) return `${verb} ${tbl}`;
    }
  }
  return verb;
}

const origLoad = Module._load;
Module._load = function forgewayModuleLoad(request, parent, isMain) {
  const exported = origLoad.call(this, request, parent, isMain);
  if (request === 'pg' && exported && exported.Client && exported.Client.prototype && !exported.Client.prototype.__mfPatched) {
    exported.Client.prototype.__mfPatched = true;
    const origQuery = exported.Client.prototype.query;
    exported.Client.prototype.query = function forgewayPgQuery(...qArgs) {
      const first = qArgs[0];
      const sqlText =
        typeof first === 'string'
          ? first
          : first && typeof first.text === 'string'
            ? first.text
            : '';
      const ctx = als.getStore();
      const traceId = ctx ? ctx.traceId : randHex(16);
      const parentSpanId = ctx ? ctx.spanId : '';
      const spanId = randHex(8);
      const startEpochMs = Date.now();
      const startHr = process.hrtime.bigint();
      let done = false;
      const emitSql = (res, err) => {
        if (done || !sqlText) return;
        done = true;
        const attrs = {
          'db.system': 'postgresql',
          'db.statement': sqlText.slice(0, 2048),
        };
        if (res && typeof res.rowCount === 'number') attrs['db.rows'] = String(res.rowCount);
        if (err && err.message) attrs['error.message'] = String(err.message);
        if (WORKLOAD_LABEL) attrs['workload.label'] = WORKLOAD_LABEL;
        enqueueSpan({
          traceId,
          spanId,
          parentSpanId,
          name: extractSqlOp(sqlText),
          kind: 3, // SPAN_KIND_CLIENT
          startTimeUnixNano: (BigInt(startEpochMs) * 1000000n).toString(),
          endTimeUnixNano: hrNanos(startHr, startEpochMs),
          attributes: toOtlpAttrs(attrs),
          status: err ? { code: 2, message: String(err.message || err) } : { code: 1 },
        });
      };

      const last = qArgs[qArgs.length - 1];
      if (typeof last === 'function') {
        qArgs[qArgs.length - 1] = function wrappedCb(err, res) {
          emitSql(res, err);
          return last.call(this, err, res);
        };
        return origQuery.apply(this, qArgs);
      }
      const ret = origQuery.apply(this, qArgs);
      if (ret && typeof ret.then === 'function') {
        ret.then(
          (res) => emitSql(res, null),
          (err) => emitSql(null, err)
        );
      }
      return ret;
    };
  }
  return exported;
};

// 5. Optional lightweight feature-stage helper for internal feature spans.
globalThis.__forgewaySpan = async function forgewayStageSpan(stageName, fn, extraAttrs) {
  const ctx = als.getStore();
  const traceId = ctx ? ctx.traceId : randHex(16);
  const parentSpanId = ctx ? ctx.spanId : '';
  const spanId = randHex(8);
  const startEpochMs = Date.now();
  const startHr = process.hrtime.bigint();
  try {
    const result = await als.run({ traceId, spanId }, () => fn());
    const attrs = Object.assign({ 'feature.stage': String(stageName) }, extraAttrs || {});
    if (WORKLOAD_LABEL) attrs['workload.label'] = WORKLOAD_LABEL;
    enqueueSpan({
      traceId,
      spanId,
      parentSpanId,
      name: String(stageName),
      kind: 1, // SPAN_KIND_INTERNAL
      startTimeUnixNano: (BigInt(startEpochMs) * 1000000n).toString(),
      endTimeUnixNano: hrNanos(startHr, startEpochMs),
      attributes: toOtlpAttrs(attrs),
      status: { code: 1 },
    });
    return result;
  } catch (err) {
    const attrs = Object.assign(
      { 'feature.stage': String(stageName), 'error.message': String(err && err.message ? err.message : err) },
      extraAttrs || {}
    );
    if (WORKLOAD_LABEL) attrs['workload.label'] = WORKLOAD_LABEL;
    enqueueSpan({
      traceId,
      spanId,
      parentSpanId,
      name: String(stageName),
      kind: 1,
      startTimeUnixNano: (BigInt(startEpochMs) * 1000000n).toString(),
      endTimeUnixNano: hrNanos(startHr, startEpochMs),
      attributes: toOtlpAttrs(attrs),
      status: { code: 2, message: String(err && err.message ? err.message : err) },
    });
    throw err;
  }
};

// 6. Low-overhead V8 Inspector CPU Sampling Profiler (1000us interval).
let inspectorSession = null;
let profilerRunning = false;
if (CPUPROF_DIR) {
  try {
    const inspector = require('node:inspector');
    inspectorSession = new inspector.Session();
    inspectorSession.connect();
    inspectorSession.post('Profiler.enable', () => {
      inspectorSession.post('Profiler.setSamplingInterval', { interval: 1000 }, () => {
        inspectorSession.post('Profiler.start', (err) => {
          if (!err) profilerRunning = true;
        });
      });
    });
  } catch {
    inspectorSession = null;
  }
}

let shuttingDown = false;
function flushAndExit(exitCode) {
  if (shuttingDown) return;
  shuttingDown = true;
  clearInterval(flushTimer);

  const finish = () => {
    let exited = false;
    const doExit = () => {
      if (exited) return;
      exited = true;
      if (typeof exitCode === 'number') {
        process.exit(exitCode);
      }
    };
    const safetyTimer =
      typeof exitCode === 'number' ? setTimeout(doExit, 2000) : null;
    if (safetyTimer && typeof safetyTimer.unref === 'function') {
      safetyTimer.unref();
    }
    setImmediate(() => {
      flushSpansAsync(() => {
        if (safetyTimer) clearTimeout(safetyTimer);
        doExit();
      });
    });
  };

  if (inspectorSession && profilerRunning && CPUPROF_DIR) {
    profilerRunning = false;
    try {
      inspectorSession.post('Profiler.stop', (err, params) => {
        if (!err && params && params.profile) {
          try {
            fs.mkdirSync(CPUPROF_DIR, { recursive: true });
            const outPath = path.join(CPUPROF_DIR, `node-${process.pid}.cpuprofile`);
            fs.writeFileSync(outPath, JSON.stringify(params.profile));
          } catch {
            // ignore profile write errors during shutdown
          }
        }
        try {
          inspectorSession.disconnect();
        } catch {
          // ignore
        }
        finish();
      });
      return;
    } catch {
      // fall through
    }
  }
  finish();
}

process.on('SIGTERM', () => flushAndExit(0));
process.on('SIGINT', () => flushAndExit(0));
process.on('beforeExit', () => flushAndExit(null));
"#;

/// Returns `true` when the spawned command targets a Node.js runtime (`node`, `npm`, `pnpm`, `yarn`, `tsx`, `npx`)
/// or the worktree contains a `package.json`.
pub fn is_node_runtime_command(argv: &[String], fork_dir: &Path) -> bool {
    if let Some(first) = argv.first() {
        let base = Path::new(first)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(first)
            .to_ascii_lowercase();
        if matches!(
            base.as_str(),
            "node" | "npm" | "npx" | "pnpm" | "yarn" | "tsx" | "next"
        ) {
            return true;
        }
    }
    fork_dir.join("package.json").is_file()
}

/// Writes `.forgeway-probe.cjs` and creates `.forgeway-cpuprof/` inside `fork_dir`,
/// populating `NODE_OPTIONS`, `FORGEWAY_CPUPROF_DIR`, `FORGEWAY_WORKLOAD_LABEL`, and
/// `OTEL_*` environment variables for zero-config distributed tracing and V8 CPU sampling.
///
/// Returns the host path to the `.forgeway-cpuprof/` output directory so the caller can
/// parse `.cpuprofile` files after stopping the server.
pub fn prepare_node_probe_for_fork(
    fork_dir: &Path,
    otlp_endpoint: &str,
    service_name: &str,
    workload_label: &str,
    env: &mut BTreeMap<String, String>,
) -> Result<PathBuf, AgentError> {
    prepare_node_probe_inner(
        fork_dir,
        otlp_endpoint,
        service_name,
        workload_label,
        true,
        env,
    )
}

/// Same as [`prepare_node_probe_for_fork`], but uses host filesystem paths directly (for
/// non-sandboxed host Node.js processes outside Linux bubblewrap `/workspace`).
pub fn prepare_node_probe_for_host(
    fork_dir: &Path,
    otlp_endpoint: &str,
    service_name: &str,
    workload_label: &str,
    env: &mut BTreeMap<String, String>,
) -> Result<PathBuf, AgentError> {
    prepare_node_probe_inner(
        fork_dir,
        otlp_endpoint,
        service_name,
        workload_label,
        false,
        env,
    )
}

fn prepare_node_probe_inner(
    fork_dir: &Path,
    otlp_endpoint: &str,
    service_name: &str,
    workload_label: &str,
    sandboxed: bool,
    env: &mut BTreeMap<String, String>,
) -> Result<PathBuf, AgentError> {
    let canonical_fork = fs::canonicalize(fork_dir).unwrap_or_else(|_| fork_dir.to_path_buf());
    let probe_path = canonical_fork.join(NODE_PROBE_FILENAME);
    let cpuprof_dir = canonical_fork.join(NODE_CPUPROF_DIRNAME);
    fs::create_dir_all(&cpuprof_dir)?;
    fs::write(&probe_path, FORGEWAY_NODE_PROBE_CJS)?;

    // In Linux bubblewrap sandboxes, the worktree is mounted at `/workspace`.
    let (runtime_probe_path, runtime_cpuprof_dir) = if sandboxed && cfg!(target_os = "linux") {
        (
            format!("/workspace/{NODE_PROBE_FILENAME}"),
            format!("/workspace/{NODE_CPUPROF_DIRNAME}"),
        )
    } else {
        (
            probe_path.to_string_lossy().into_owned(),
            cpuprof_dir.to_string_lossy().into_owned(),
        )
    };

    let require_flag = format!("--require {runtime_probe_path}");
    let next_node_opts = match env.get("NODE_OPTIONS").map(|s| s.trim()) {
        Some(existing) if !existing.is_empty() => format!("{existing} {require_flag}"),
        _ => require_flag,
    };
    env.insert("NODE_OPTIONS".to_string(), next_node_opts);
    env.insert("FORGEWAY_CPUPROF_DIR".to_string(), runtime_cpuprof_dir);
    env.insert(
        "FORGEWAY_WORKLOAD_LABEL".to_string(),
        workload_label.to_string(),
    );
    env.insert(
        "OTEL_EXPORTER_OTLP_ENDPOINT".to_string(),
        otlp_endpoint.to_string(),
    );
    env.insert(
        "OTEL_EXPORTER_OTLP_PROTOCOL".to_string(),
        "http/json".to_string(),
    );
    env.insert("OTEL_SERVICE_NAME".to_string(), service_name.to_string());
    env.insert(
        "OTEL_RESOURCE_ATTRIBUTES".to_string(),
        format!("workload.label={workload_label}"),
    );
    env.insert("OTEL_BSP_SCHEDULE_DELAY".to_string(), "100".to_string());

    Ok(cpuprof_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::time::Duration;

    use fw_telemetry::{
        build_otel_replay_sessions, parse_latest_v8_cpuprofile_in_dir, TelemetryGatewayServer,
        TelemetryStore,
    };

    #[tokio::test]
    async fn real_multi_service_node_probe_captures_service_to_service_trace_and_v8_cpuprofile() {
        // Verify node binary exists on host before running real multi-service Node.js test.
        if Command::new("node").arg("--version").output().is_err() {
            return;
        }

        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let store = Arc::new(TelemetryStore::open_in_memory().expect("open store"));
        let gateway = Arc::new(TelemetryGatewayServer::new(Arc::clone(&store)))
            .start_http_server(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("start OTLP gateway");
        let otlp_url = gateway.base_url();

        // Allocate two loopback ports for Service B (pricing-backend) and Service A (web-frontend).
        let port_b = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let port_a = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };

        // Write two real Node.js services (zero external deps, zero OTel code!).
        let backend_js = root.join("pricing_backend.js");
        fs::write(
            &backend_js,
            format!(
                r#"const http = require('node:http');
function computeListingScore(n) {{
  let acc = 0;
  for (let i = 0; i < n; i++) acc += Math.sqrt(i * 1.13 + 7);
  return Math.round(acc);
}}
const srv = http.createServer((req, res) => {{
  const score = computeListingScore(120000);
  res.writeHead(200, {{ 'content-type': 'application/json' }});
  res.end(JSON.stringify({{ score }}));
}});
srv.listen({port_b}, '127.0.0.1');
"#
            ),
        )
        .unwrap();

        let frontend_js = root.join("web_frontend.js");
        fs::write(
            &frontend_js,
            format!(
                r#"const http = require('node:http');
function renderDemoCards(score) {{
  let sum = score;
  for (let i = 0; i < 80000; i++) sum += (i % 7);
  return sum;
}}
const srv = http.createServer(async (req, res) => {{
  const payload = await globalThis.__forgewaySpan('loadDemoPricing', async () => {{
    const r = await fetch('http://127.0.0.1:{port_b}/internal/score');
    return await r.json();
  }});
  const rendered = renderDemoCards(payload.score);
  res.writeHead(200, {{ 'content-type': 'application/json' }});
  res.end(JSON.stringify({{ rendered, score: payload.score }}));
}});
srv.listen({port_a}, '127.0.0.1');
"#
            ),
        )
        .unwrap();

        let dir_b = root.join("svc-b");
        let dir_a = root.join("svc-a");
        fs::create_dir_all(&dir_b).unwrap();
        fs::create_dir_all(&dir_a).unwrap();

        let mut env_b = BTreeMap::new();
        let prof_dir_b = prepare_node_probe_for_host(
            &dir_b,
            &otlp_url,
            "pricing-backend",
            "candidate",
            &mut env_b,
        )
        .unwrap();
        let mut env_a = BTreeMap::new();
        let _prof_dir_a =
            prepare_node_probe_for_host(&dir_a, &otlp_url, "web-frontend", "candidate", &mut env_a)
                .unwrap();

        let mut child_b = Command::new("node")
            .arg(&backend_js)
            .envs(&env_b)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn backend");
        let mut child_a = Command::new("node")
            .arg(&frontend_js)
            .envs(&env_a)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn frontend");

        // Wait for both servers to accept connections.
        for port in [port_b, port_a] {
            let mut ready = false;
            for _ in 0..40 {
                if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                    ready = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert!(ready, "node server on port {port} did not become ready");
        }

        // Send a real HTTP request with W3C traceparent to Service A -> triggers internal stage -> Service B!
        let trace_id = "11223344556677889900aabbccddeeff";
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for _ in 0..5 {
            let resp = client
                .get(format!("http://127.0.0.1:{port_a}/demo"))
                .header("traceparent", format!("00-{trace_id}-aabbccdd11223344-01"))
                .send()
                .await
                .expect("call web-frontend");
            assert_eq!(resp.status(), 200);
        }

        // Gracefully SIGTERM both Node services so they flush OTLP batches + V8 .cpuprofile.
        #[cfg(unix)]
        unsafe {
            libc::kill(child_a.id() as i32, libc::SIGTERM);
            libc::kill(child_b.id() as i32, libc::SIGTERM);
        }
        for child in [&mut child_a, &mut child_b] {
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            while std::time::Instant::now() < deadline {
                if let Ok(Some(_)) = child.try_wait() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
        gateway.shutdown().await;

        // 1. Verify full nested multi-service distributed trace in TelemetryStore!
        let sessions = build_otel_replay_sessions(&store, 10).expect("build sessions");
        let dist = sessions
            .iter()
            .find(|s| s.session_id.contains(trace_id))
            .expect("distributed multi-service trace session captured");

        let services: Vec<&str> = dist
            .hops
            .iter()
            .filter_map(|h| h.service_name.as_deref())
            .collect();
        assert!(
            services.contains(&"web-frontend") && services.contains(&"pricing-backend"),
            "expected both web-frontend and pricing-backend spans in trace, got {services:?}"
        );
        assert!(
            dist.hops
                .iter()
                .any(|h| h.protocol == "INTERNAL" && h.route == "loadDemoPricing"),
            "expected INTERNAL feature stage span `loadDemoPricing`"
        );
        assert!(
            dist.hops.iter().any(|h| h.depth >= 2),
            "expected nested depth >= 2 (frontend -> stage -> client/backend), got depths {:?}",
            dist.hops.iter().map(|h| h.depth).collect::<Vec<_>>()
        );

        // 2. Verify real V8 CPU profile was captured & parsed with actual JS function names!
        let cpu = parse_latest_v8_cpuprofile_in_dir(&prof_dir_b, Some(root))
            .expect("parse cpuprof dir")
            .expect("v8 cpuprofile generated on SIGTERM");
        assert!(cpu.total_samples > 0, "expected real V8 CPU samples");
        assert!(
            cpu.hot_functions
                .iter()
                .any(|f| f.symbol.contains("computeListingScore")),
            "expected hot function `computeListingScore`, got {:?}",
            cpu.hot_functions
                .iter()
                .map(|f| (&f.symbol, f.self_ms))
                .collect::<Vec<_>>()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn node_probe_drains_in_flight_periodic_flush_before_sigterm_exit() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        if Command::new("node").arg("--version").output().is_err() {
            return;
        }

        // Start a deliberately slow OTLP receiver that delays HTTP responses by 250ms so
        // the 100ms periodic flushTimer is guaranteed to have an in-flight POST when SIGTERM arrives.
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind otlp");
        let otlp_addr = listener.local_addr().unwrap();
        let (in_flight_tx, in_flight_rx) = tokio::sync::oneshot::channel::<()>();
        let (tx, rx) = tokio::sync::oneshot::channel::<String>();
        let server_task = tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let mut expected_len: Option<usize> = None;
                let mut header_end: Option<usize> = None;
                while let Ok(n) = stream.read(&mut chunk).await {
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let headers = String::from_utf8_lossy(&buf[..pos]);
                            for line in headers.lines() {
                                if let Some(v) =
                                    line.to_ascii_lowercase().strip_prefix("content-length:")
                                {
                                    expected_len = v.trim().parse::<usize>().ok();
                                }
                            }
                        }
                    }
                    if let (Some(h_end), Some(c_len)) = (header_end, expected_len) {
                        if buf.len() >= h_end + c_len {
                            break;
                        }
                    }
                }
                // Signal the test that the periodic OTLP POST is actively in flight, then hold
                // the response open while SIGTERM lands on the Node process.
                let _ = in_flight_tx.send(());
                tokio::time::sleep(Duration::from_millis(250)).await;
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                    )
                    .await;
                let _ = stream.shutdown().await;
                let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
            }
        });

        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let app_js = root.join("svc.js");
        fs::write(
            &app_js,
            format!(
                r#"const http = require('node:http');
const srv = http.createServer((req, res) => {{
  res.writeHead(200, {{ 'content-type': 'application/json' }});
  res.end('{{"ok":true}}');
}});
srv.listen({port}, '127.0.0.1');
"#
            ),
        )
        .unwrap();

        let mut env = BTreeMap::new();
        let _prof = prepare_node_probe_for_host(
            root,
            &format!("http://{otlp_addr}"),
            "drain-test-svc",
            "candidate",
            &mut env,
        )
        .unwrap();

        let mut child = Command::new("node")
            .arg(&app_js)
            .envs(&env)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn svc");

        let mut ready = false;
        for _ in 0..40 {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(ready, "svc did not listen");

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = client
            .get(format!("http://127.0.0.1:{port}/drain-check"))
            .send()
            .await
            .expect("call svc");
        assert_eq!(resp.status(), 200);

        // Wait until the 100ms flushTimer has definitively started the OTLP POST (so pendingSpans
        // is empty while inFlightFlushes == 1), then send SIGTERM immediately.
        tokio::time::timeout(Duration::from_secs(2), in_flight_rx)
            .await
            .expect("periodic OTLP flush should start")
            .expect("in_flight signal");
        let started_sigterm = std::time::Instant::now();
        unsafe {
            libc::kill(child.id() as i32, libc::SIGTERM);
        }

        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut status = None;
        while std::time::Instant::now() < deadline {
            if let Ok(Some(st)) = child.try_wait() {
                status = Some(st);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let elapsed_ms = started_sigterm.elapsed().as_millis();
        if status.is_none() {
            let _ = child.kill();
        }
        let _ = child.wait();
        let status = status.expect("child should exit cleanly after draining in-flight flush");
        assert!(
            status.success(),
            "expected clean exit code 0 after SIGTERM flush drain, got {status:?}"
        );
        // Must have waited for the slow 250ms OTLP response instead of exiting immediately!
        assert!(
            elapsed_ms >= 150,
            "node probe exited too fast ({elapsed_ms}ms) without waiting for in-flight periodic OTLP flush"
        );

        let received = tokio::time::timeout(Duration::from_secs(2), rx)
            .await
            .expect("otlp server should finish")
            .expect("otlp payload received");
        server_task.await.unwrap();
        assert!(
            received.contains("drain-test-svc") && received.contains("/drain-check"),
            "expected drained OTLP payload with service & route, got: {received}"
        );
    }
}
