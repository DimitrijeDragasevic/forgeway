#!/usr/bin/env node
/**
 * Slice 4 (Gemini Clean-Room): Browser Determinism Benchmark (Playwright + Chromium & chrome-headless-shell).
 *
 * Tests 5 distinct pages across 7 progressive determinism modes (50 runs/cell in full mode, 8 in --quick):
 *   M1_live:          Full headless Chromium, live local server, no controls
 *   M2_har:           Playwright routeFromHAR (unordered immediate replay)
 *   M3_ordered:       Strict arrival-ordered network replay (separate parser/XHR vs asset lane, 5 ms gap)
 *   M4_injected:      M3_ordered + deterministic clock (pauseAt) & seeded PRNG (Math.random + WebCrypto)
 *   M5_vtime_frames:  chrome-headless-shell + --deterministic-mode + CDP VirtualTime + beginFrame (real RNG)
 *   M6_full:          M5_vtime_frames + seeded PRNG + M3_ordered replay
 *   M6_har:           M5_vtime_frames + seeded PRNG + Playwright routeFromHAR (tests unordered HAR under VirtualTime)
 */
import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { createRequire } from 'node:module';

const args = process.argv.slice(2);
const selftest = args.includes('--selftest');
const quick = args.includes('--quick');
const outIdx = args.indexOf('--out');
const outDir = outIdx >= 0 ? args[outIdx + 1] : '/tmp/gm-browser-out';
fs.mkdirSync(outDir, { recursive: true });

function sha256(buf) {
  return crypto.createHash('sha256').update(buf).digest('hex');
}

function summarizeCells(runs, expectedRuns) {
  const byCell = new Map();
  for (const r of runs) {
    const k = `${r.page}|${r.mode}`;
    if (!byCell.has(k)) byCell.set(k, []);
    byCell.get(k).push(r);
  }
  const table = [];
  let checksFailed = 0;
  for (const [k, list] of [...byCell.entries()].sort()) {
    const [page, mode] = k.split('|');
    if (list.length !== expectedRuns) checksFailed++;
    const failed = list.filter((x) => !x.ok).length;
    if (failed > Math.max(1, Math.floor(expectedRuns * 0.05))) checksFailed++;

    const metric = (field) => {
      const counts = new Map();
      const first = list[0]?.ok ? list[0][field] : '__FAIL_0__';
      let match0 = 0;
      for (let i = 0; i < list.length; i++) {
        const v = list[i].ok ? list[i][field] : `__FAIL_${i}__`;
        if (v === first) match0++;
        counts.set(v, (counts.get(v) || 0) + 1);
      }
      const largest = Math.max(...counts.values());
      return { match_run0: match0, largest_group: largest, distinct: counts.size };
    };

    const scr = metric('screenshot_sha');
    const dom = metric('dom_sha');
    const req = metric('req_sha');
    const con = metric('console_sha');
    const all = metric('all_sha');
    table.push({ page, mode, runs: list.length, failed, screenshot: scr, dom, requests: req, console: con, all_four: all });
  }
  return { checksFailed, table };
}

if (selftest) {
  const fake = Array.from({ length: 10 }, (_, i) => ({
    page: 'random', mode: 'M6_full', run: i, ok: true,
    screenshot_sha: 'a', dom_sha: 'b', req_sha: 'c', console_sha: 'd', all_sha: 'abcd',
  }));
  const s = summarizeCells(fake, 10);
  if (s.checksFailed !== 0 || s.table[0].all_four.largest_group !== 10 || s.table[0].all_four.distinct !== 1) {
    process.exit(2);
  }
  console.log('[04_browser_determinism] offline selftest PASSED');
  process.exit(0);
}

process.env.PLAYWRIGHT_BROWSERS_PATH = '/opt/gm/browser/pw-browsers';
if (fs.existsSync('/opt/gm/browser/.host_override')) {
  process.env.PLAYWRIGHT_HOST_PLATFORM_OVERRIDE = fs.readFileSync('/opt/gm/browser/.host_override', 'utf8').trim();
}
const require = createRequire('/opt/gm/browser/package.json');
const { chromium } = require('playwright');
const { PNG } = require('pngjs');

// Deterministic 1x1 PNG asset for renderer-initiated CSS background requests
const TINY_PNG = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==',
  'base64'
);

const FONT_FILE = fs.existsSync('/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf')
  ? fs.readFileSync('/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf')
  : Buffer.alloc(0);

const PAGES_HTML = {
  static: `<!doctype html><html><head><meta charset="utf-8"><title>gm-static</title>
<style>
@font-face { font-family: 'GMFont'; src: url('/font.ttf') format('truetype'); }
body { font-family: 'GMFont', sans-serif; margin: 24px; background: linear-gradient(135deg, #f8fafc, #e2e8f0); }
.card { padding: 20px; border-radius: 12px; box-shadow: 0 6px 18px rgba(15,23,42,0.12); background: #fff url('/bg.png') repeat; }
</style></head><body>
<div class="card"><h1>Deterministic Static Layout</h1><p>Typography, gradients, shadow, and SVG vector path.</p>
<svg width="220" height="60"><circle cx="30" cy="30" r="22" fill="#2563eb"/><rect x="70" y="12" width="130" height="36" rx="8" fill="#0f172a"/></svg>
</div></body></html>`,

  timers: `<!doctype html><html><head><meta charset="utf-8"><title>gm-timers</title>
<style>
@keyframes pulse { 0% { transform: translateX(0px); background:#2563eb; } 100% { transform: translateX(140px); background:#dc2626; } }
#box { width: 48px; height: 48px; animation: pulse 0.6s infinite alternate linear; }
</style></head><body>
<div id="ticks">0</div><div id="ts">0</div><div id="raf">0</div><div id="box"></div>
<script>
let ticks = 0, rafs = 0;
setInterval(() => { ticks++; document.getElementById('ticks').textContent = String(ticks); document.getElementById('ts').textContent = String(Date.now()); }, 45);
function step() { rafs++; document.getElementById('raf').textContent = String(rafs); requestAnimationFrame(step); }
requestAnimationFrame(step);
setTimeout(() => console.log('timer-chain-1'), 30);
setTimeout(() => console.log('timer-chain-2'), 95);
</script></body></html>`,

  random: `<!doctype html><html><head><meta charset="utf-8"><title>gm-random</title></head><body>
<pre id="out"></pre><canvas id="cv" width="240" height="80"></canvas>
<script>
const u32 = new Uint32Array(4);
crypto.getRandomValues(u32);
const info = {
  math: Math.random().toFixed(12),
  now: Date.now(),
  iso: new Date().toISOString(),
  perf: performance.now().toFixed(3),
  uuid: crypto.randomUUID(),
  bytes: Array.from(u32).join('-'),
};
document.getElementById('out').textContent = JSON.stringify(info, null, 2);
console.log('rand:' + info.uuid + ':' + info.math);
const ctx = document.getElementById('cv').getContext('2d');
for (let i = 0; i < 20; i++) {
  ctx.fillStyle = 'rgb(' + Math.floor(Math.random()*255) + ',' + Math.floor(Math.random()*255) + ',180)';
  ctx.fillRect(i * 12, Math.floor(Math.random() * 40), 10, 35);
}
</script></body></html>`,

  race: `<!doctype html><html><head><meta charset="utf-8"><title>gm-race</title></head><body>
<ul id="list"></ul>
<script>
window.__raceDone = false;
let done = 0;
for (let i = 0; i < 8; i++) {
  fetch('/api/slow?slot=' + i).then(r => r.json()).then(d => {
    const li = document.createElement('li');
    li.textContent = d.slot + ':' + d.nonce;
    document.getElementById('list').appendChild(li);
    console.log('arrived:' + d.slot);
    return fetch('/api/ack?slot=' + d.slot);
  }).then(() => {
    done++;
    if (done === 8) window.__raceDone = true;
  });
}
</script></body></html>`,

  spa: `<!doctype html><html><head><meta charset="utf-8"><title>gm-spa</title>
<style>
body { font-family: sans-serif; background: #f1f5f9 url('/bg.png'); margin: 20px; }
.done { text-decoration: line-through; color: #64748b; }
</style></head><body>
<h2 id="hdr">Board</h2>
<input id="new-task" placeholder="Task title" /><button id="add-btn">Add</button>
<button id="filter-active">Active</button><button id="filter-all">All</button>
<ul id="tasks"></ul>
<script>
let items = [], filter = 'all';
const xhr = new XMLHttpRequest();
xhr.open('GET', '/api/board-meta.json', true);
xhr.onload = () => { const m = JSON.parse(xhr.responseText); document.getElementById('hdr').textContent = 'Board: ' + m.workspace; };
xhr.send();
fetch('/api/theme.json').then(r => r.json()).then(t => { document.body.dataset.theme = t.name; });
function render() {
  const ul = document.getElementById('tasks');
  ul.innerHTML = '';
  for (const it of items) {
    if (filter === 'active' && it.done) continue;
    const li = document.createElement('li');
    li.dataset.id = String(it.id);
    if (it.done) li.className = 'done';
    li.textContent = it.title + ' [' + it.id + ']';
    li.onclick = () => { it.done = !it.done; render(); };
    ul.appendChild(li);
  }
}
document.getElementById('add-btn').onclick = () => {
  const inp = document.getElementById('new-task');
  if (!inp.value) return;
  items.push({ id: Date.now() + '-' + items.length, title: inp.value, done: false });
  inp.value = '';
  render();
};
document.getElementById('filter-active').onclick = () => { filter = 'active'; render(); };
document.getElementById('filter-all').onclick = () => { filter = 'all'; render(); };
</script></body></html>`,
};

const RNG_INJECT_SCRIPT = `(() => {
  let s = 0x6d2b79f5;
  function nextU32() {
    s = (s + 0x6d2b79f5) | 0;
    let t = Math.imul(s ^ (s >>> 15), 1 | s);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return (t ^ (t >>> 14)) >>> 0;
  }
  Math.random = () => nextU32() / 4294967296;
  const origGRV = crypto.getRandomValues.bind(crypto);
  crypto.getRandomValues = (arr) => {
    const bytes = new Uint8Array(arr.buffer, arr.byteOffset, arr.byteLength);
    for (let i = 0; i < bytes.length; i += 4) {
      const v = nextU32();
      bytes[i] = v & 0xff;
      if (i + 1 < bytes.length) bytes[i + 1] = (v >>> 8) & 0xff;
      if (i + 2 < bytes.length) bytes[i + 2] = (v >>> 16) & 0xff;
      if (i + 3 < bytes.length) bytes[i + 3] = (v >>> 24) & 0xff;
    }
    return arr;
  };
  crypto.randomUUID = () => {
    const b = new Uint8Array(16);
    crypto.getRandomValues(b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    const h = [...b].map(x => x.toString(16).padStart(2, '0')).join('');
    return h.slice(0,8)+'-'+h.slice(8,12)+'-'+h.slice(12,16)+'-'+h.slice(16,20)+'-'+h.slice(20);
  };
})();`;

function startLocalSite() {
  return new Promise((resolve) => {
    const srv = http.createServer((req, res) => {
      const u = new URL(req.url, 'http://127.0.0.1');
      if (u.pathname === '/favicon.ico') { res.writeHead(204); res.end(); return; }
      if (u.pathname === '/bg.png') { res.writeHead(200, { 'Content-Type': 'image/png' }); res.end(TINY_PNG); return; }
      if (u.pathname === '/font.ttf') { res.writeHead(200, { 'Content-Type': 'font/ttf' }); res.end(FONT_FILE); return; }
      if (u.pathname === '/api/slow') {
        const slot = u.searchParams.get('slot') || '0';
        const delay = 5 + Math.floor(Math.random() * 85);
        const nonce = crypto.randomBytes(4).toString('hex');
        setTimeout(() => {
          res.writeHead(200, { 'Content-Type': 'application/json' });
          res.end(JSON.stringify({ slot, nonce, delay }));
        }, delay);
        return;
      }
      if (u.pathname === '/api/ack') {
        setTimeout(() => {
          res.writeHead(200, { 'Content-Type': 'application/json' });
          res.end(JSON.stringify({ ok: true }));
        }, 2 + Math.floor(Math.random() * 20));
        return;
      }
      if (u.pathname === '/api/board-meta.json') {
        setTimeout(() => {
          res.writeHead(200, { 'Content-Type': 'application/json' });
          res.end(JSON.stringify({ workspace: 'MakefastCore' }));
        }, 5 + Math.floor(Math.random() * 25));
        return;
      }
      if (u.pathname === '/api/theme.json') {
        setTimeout(() => {
          res.writeHead(200, { 'Content-Type': 'application/json' });
          res.end(JSON.stringify({ name: 'slate' }));
        }, 5 + Math.floor(Math.random() * 25));
        return;
      }
      const pageKey = u.pathname.slice(1);
      if (PAGES_HTML[pageKey]) {
        res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
        res.end(PAGES_HTML[pageKey]);
        return;
      }
      res.writeHead(404); res.end('not found');
    });
    srv.listen(0, '127.0.0.1', () => resolve({ srv, port: srv.address().port }));
  });
}

async function recordVisit(port, pageName, harDir) {
  const harPath = path.join(harDir, `${pageName}.har`);
  const browser = await chromium.launch({ headless: true });
  const context = await browser.newContext({
    viewport: { width: 800, height: 600 },
    deviceScaleFactor: 1,
    locale: 'en-US',
    timezoneId: 'UTC',
    recordHar: { path: harPath, mode: 'full' },
  });
  const page = await context.newPage();
  const entries = [];
  const reqStart = new Map();
  page.on('request', (r) => reqStart.set(r, Date.now()));
  page.on('response', async (resp) => {
    const req = resp.request();
    const u = new URL(req.url());
    if (u.pathname === '/favicon.ico') return;
    const t0 = reqStart.get(req) || Date.now();
    const body = await resp.body().catch(() => Buffer.alloc(0));
    entries.push({
      arrival: entries.length,
      method: req.method(),
      url: req.url(),
      resourceType: req.resourceType(),
      status: resp.status(),
      contentType: resp.headers()['content-type'] || 'application/octet-stream',
      delayMs: Math.max(0, Date.now() - t0),
      bodyB64: body.toString('base64'),
    });
  });

  await page.goto(`http://127.0.0.1:${port}/${pageName}`, { waitUntil: 'load' });
  if (pageName === 'race') {
    await page.waitForFunction(() => window.__raceDone === true, null, { timeout: 5000 });
  } else if (pageName === 'spa') {
    await page.fill('#new-task', 'Ship fork engine');
    await page.click('#add-btn');
    await page.fill('#new-task', 'Verify replay proxy');
    await page.click('#add-btn');
    await page.fill('#new-task', 'Pin Chromium flags');
    await page.click('#add-btn');
    await page.click('#tasks li:nth-child(2)');
    await page.click('#filter-active');
    await page.click('#filter-all');
  }
  await page.waitForTimeout(250);
  await context.close();
  await browser.close();
  const customPath = path.join(harDir, `${pageName}.ordered.json`);
  fs.writeFileSync(customPath, JSON.stringify(entries, null, 2));
  return { harPath, customPath };
}

function attachOrderedReplay(page, entries, gapMs = 5) {
  const used = new Array(entries.length).fill(false);
  const ready = new Array(entries.length).fill(false);
  const pending = new Map();
  const isAsset = (rt) => rt === 'image' || rt === 'font' || rt === 'media';

  let draining = false;
  const drain = async () => {
    if (draining) return;
    draining = true;
    while (true) {
      let pick = -1;
      // Find next releasable page-made entry vs asset entry
      let nextPageIdx = -1;
      for (let i = 0; i < entries.length; i++) {
        if (!isAsset(entries[i].resourceType) && ! (used[i] && !pending.has(i) && ready[i] === 'sent')) {
          if (ready[i] !== 'sent') { nextPageIdx = i; break; }
        }
      }
      if (nextPageIdx >= 0 && ready[nextPageIdx] === true && pending.has(nextPageIdx)) {
        pick = nextPageIdx;
      }
      // Check asset lane (never blocked by page-made requests)
      for (let i = 0; i < entries.length; i++) {
        if (!isAsset(entries[i].resourceType) || ready[i] === 'sent') continue;
        if (!used[i]) continue; // not requested yet
        if (ready[i] === true && pending.has(i)) {
          if (pick < 0 || i < pick) pick = i;
        }
        break;
      }
      if (pick < 0) break;
      const route = pending.get(pick);
      pending.delete(pick);
      ready[pick] = 'sent';
      const e = entries[pick];
      await route.fulfill({
        status: e.status,
        contentType: e.contentType,
        body: Buffer.from(e.bodyB64, 'base64'),
      });
      await new Promise((r) => setTimeout(r, gapMs));
    }
    draining = false;
  };

  return page.route('**/*', async (route) => {
    const req = route.request();
    const u = new URL(req.url());
    if (u.pathname === '/favicon.ico') {
      await route.fulfill({ status: 204, body: '' });
      return;
    }
    let idx = -1;
    for (let i = 0; i < entries.length; i++) {
      if (!used[i] && entries[i].method === req.method() && entries[i].url === req.url()) {
        used[i] = true;
        idx = i;
        break;
      }
    }
    if (idx < 0) {
      await route.abort();
      return;
    }
    pending.set(idx, route);
    setTimeout(() => {
      ready[idx] = true;
      drain();
    }, entries[idx].delayMs);
  });
}

async function advanceVirtualTime(cdp, totalMs) {
  let rem = totalMs;
  while (rem > 0) {
    const step = Math.min(16, rem);
    rem -= step;
    const done = new Promise((resolve) => cdp.once('Emulation.virtualTimeBudgetExpired', resolve));
    await cdp.send('Emulation.setVirtualTimePolicy', {
      policy: 'pauseIfNetworkFetchesPending',
      budget: step,
      maxVirtualTimeTaskStarvationCount: 100000,
    });
    await done;
  }
}

function findHeadlessShellBin() {
  const root = process.env.PLAYWRIGHT_BROWSERS_PATH;
  const dir = fs.readdirSync(root).find((d) => d.startsWith('chromium_headless_shell'));
  return path.join(root, dir, 'chrome-headless-shell-linux-arm64', 'chrome-headless-shell');
}

async function runSingle(port, pageName, mode, recordings) {
  const useShell = mode === 'M5_vtime_frames' || mode === 'M6_full' || mode === 'M6_har';
  const useVTime = useShell;
  const useInjectRNG = mode === 'M4_injected' || mode === 'M6_full' || mode === 'M6_har';
  const usePlaywrightClock = mode === 'M4_injected';
  const useHAR = mode === 'M2_har' || mode === 'M6_har';
  const useOrdered = mode === 'M3_ordered' || mode === 'M4_injected' || mode === 'M5_vtime_frames' || mode === 'M6_full';

  const launchOpts = useShell
    ? { executablePath: findHeadlessShellBin(), headless: true, args: useVTime ? ['--deterministic-mode'] : [] }
    : { headless: true, args: [] };
  let browser;
  try {
    browser = await chromium.launch(launchOpts);
    const context = await browser.newContext({
      viewport: { width: 800, height: 600 },
      deviceScaleFactor: 1,
      locale: 'en-US',
      timezoneId: 'UTC',
    });
    if (usePlaywrightClock) {
      await context.clock.pauseAt(new Date('2026-01-01T12:00:00.000Z'));
    }
    if (useInjectRNG) {
      await context.addInitScript(RNG_INJECT_SCRIPT);
    }

    const page = await context.newPage();
    const reqList = [];
    const conList = [];
    page.on('request', (r) => {
      if (!r.url().endsWith('/favicon.ico')) reqList.push(`${r.method()} ${r.url()}`);
    });
    page.on('console', (m) => conList.push(`${m.type()}:${m.text()}`));
    page.on('pageerror', (e) => conList.push(`err:${e.message}`));

    if (useHAR) {
      await page.routeFromHAR(recordings[pageName].harPath, { notFound: 'abort', update: false });
    } else if (useOrdered) {
      await attachOrderedReplay(page, recordings[pageName].entries, 5);
    }

    let cdp = null;
    if (useVTime) {
      cdp = await context.newCDPSession(page);
      await cdp.send('Emulation.setVirtualTimePolicy', {
        policy: 'pause',
        initialVirtualTime: 1767268800, // 2026-01-01T12:00:00Z
      });
      const navPromise = page.goto(`http://127.0.0.1:${port}/${pageName}`, { waitUntil: 'commit' });
      await advanceVirtualTime(cdp, 1024);
      await navPromise;
      await cdp.send('HeadlessExperimental.beginFrame', { noDisplayUpdates: false });
    } else {
      await page.goto(`http://127.0.0.1:${port}/${pageName}`, { waitUntil: 'load' });
    }

    // Drive page-specific interaction/waits
    if (pageName === 'spa') {
      const clickOpts = useVTime ? { force: true } : {};
      const stepWait = async () => {
        if (useVTime) {
          await advanceVirtualTime(cdp, 64);
          await cdp.send('HeadlessExperimental.beginFrame', { noDisplayUpdates: false });
        } else if (usePlaywrightClock) {
          await page.clock.runFor(40);
          await page.waitForTimeout(15);
        } else {
          await page.waitForTimeout(15);
        }
      };
      await page.fill('#new-task', 'Ship fork engine');
      await page.click('#add-btn', clickOpts); await stepWait();
      await page.fill('#new-task', 'Verify replay proxy');
      await page.click('#add-btn', clickOpts); await stepWait();
      await page.fill('#new-task', 'Pin Chromium flags');
      await page.click('#add-btn', clickOpts); await stepWait();
      await page.click('#tasks li:nth-child(2)', clickOpts); await stepWait();
      await page.click('#filter-active', clickOpts); await stepWait();
      await page.click('#filter-all', clickOpts); await stepWait();
    } else if (pageName === 'race') {
      if (useVTime) {
        await advanceVirtualTime(cdp, 512);
      } else {
        await page.waitForFunction(() => window.__raceDone === true, null, { timeout: 5000 });
      }
    }

    // Settle window
    const settleMs = pageName === 'timers' ? 480 : 160;
    if (useVTime) {
      await advanceVirtualTime(cdp, settleMs);
    } else if (usePlaywrightClock) {
      for (let e = 0; e < settleMs; e += 16) {
        await page.clock.runFor(16);
        await page.waitForTimeout(8);
      }
    } else {
      await page.waitForTimeout(settleMs);
    }

    let pngBuf;
    let domHtml;
    if (useVTime) {
      const frame = await cdp.send('HeadlessExperimental.beginFrame', {
        screenshot: { format: 'png' },
      });
      pngBuf = Buffer.from(frame.screenshotData, 'base64');
      domHtml = await page.content();
    } else {
      domHtml = await page.content();
      pngBuf = await page.screenshot({ caret: 'initial' });
    }

    const sSha = sha256(pngBuf);
    const dSha = sha256(domHtml);
    const rSha = sha256(reqList.join('\n'));
    const cSha = sha256(conList.join('\n'));
    const allSha = sha256(`${sSha}|${dSha}|${rSha}|${cSha}`);
    await context.close();
    await browser.close();
    return { ok: true, screenshot_sha: sSha, dom_sha: dSha, req_sha: rSha, console_sha: cSha, all_sha: allSha };
  } catch (err) {
    if (browser) await browser.close().catch(() => {});
    return { ok: false, error: String(err).slice(0, 220) };
  }
}

async function main() {
  const t0 = Date.now();
  const runsPerCell = quick ? 8 : 50;
  const pages = ['static', 'timers', 'random', 'race', 'spa'];
  const modes = ['M1_live', 'M2_har', 'M3_ordered', 'M4_injected', 'M5_vtime_frames', 'M6_full', 'M6_har'];

  const { srv, port } = await startLocalSite();
  const harDir = path.join(outDir, 'har');
  fs.mkdirSync(harDir, { recursive: true });

  console.log('[04_browser_determinism] recording reference visits...', port);
  const recordings = {};
  for (const p of pages) {
    // Retry if live recording captured an XHR-before-script order that would stall strict ordered virtual-time replay
    const { harPath, customPath } = await recordVisit(port, p, harDir);
    recordings[p] = { harPath, entries: JSON.parse(fs.readFileSync(customPath, 'utf8')) };
  }

  const allRuns = [];
  const jsonlPath = path.join(outDir, 'runs.jsonl');
  if (fs.existsSync(jsonlPath)) fs.unlinkSync(jsonlPath);

  const tasks = [];
  for (let r = 0; r < runsPerCell; r++) {
    for (const p of pages) {
      for (const m of modes) {
        tasks.push({ page: p, mode: m, run: r });
      }
    }
  }

  let completed = 0;
  const conc = 3;
  let cursor = 0;
  const workers = Array.from({ length: conc }, async () => {
    while (true) {
      const i = cursor++;
      if (i >= tasks.length) return;
      const t = tasks[i];
      const res = await Promise.race([
        runSingle(port, t.page, t.mode, recordings),
        new Promise((resolve) => setTimeout(() => resolve({ ok: false, error: 'run_timeout_20s' }), 20000)),
      ]);
      const rec = { ...t, ...res };
      allRuns.push(rec);
      fs.appendFileSync(jsonlPath, JSON.stringify(rec) + '\n');
      completed++;
      if (completed % 50 === 0 || completed === tasks.length) {
        console.log(`[04_browser_determinism] ${completed}/${tasks.length} (${((Date.now() - t0) / 1000).toFixed(1)}s)`);
      }
    }
  });
  await Promise.all(workers);
  srv.close();

  allRuns.sort((a, b) => a.run - b.run);
  const { checksFailed, table } = summarizeCells(allRuns, runsPerCell);
  const summary = {
    meta: {
      slice: '04_browser_determinism',
      quick,
      runs_per_cell: runsPerCell,
      total_runs: allRuns.length,
      duration_sec: Number(((Date.now() - t0) / 1000).toFixed(2)),
    },
    checks_failed: checksFailed,
    table,
  };
  fs.writeFileSync(path.join(outDir, 'summary.json'), JSON.stringify(summary, null, 2) + '\n');
  if (checksFailed > 0) process.exit(2);
  console.log(`[04_browser_determinism] DONE in ${summary.meta.duration_sec}s (0 failed checks)`);
}

main();
