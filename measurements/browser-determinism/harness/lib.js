// Shared definitions: pages, modes, the replay layers and the ways of letting page time pass.
const { chromium } = require('playwright');
const fs = require('fs'), path = require('path');

const BASE = process.env.BASE || 'http://127.0.0.1:8765';
const VIEWPORT = { width: 800, height: 600 };
const CONTEXT = { viewport: VIEWPORT, deviceScaleFactor: 1, timezoneId: 'UTC', locale: 'en-US' }; // every mode, and the recording
const FIXED_EPOCH_MS = Date.UTC(2026, 0, 1, 12, 0, 0); // the pretend "now" for modes that control time
const FRAME_MS = 16;      // one frame of page time in the frame-driven modes
const STEP_MS = 50;       // page time given after each action of a flow
const NAV_VT_MS = 1024;   // virtual time granted for navigation and load (64 frames)
const READY_VT_MS = 512;  // virtual time within which a page's completion flag must be set
const WAIT_REAL_MS = 20000;       // real-time limit for any wait in the real-time modes
const ORDER_WAIT_MS = 5000;       // ordered replay: how long the next answer in recorded order may stay unrequested
const RENDERER_TYPES = new Set(['image', 'font', 'media']); // ordered replay: renderer-made answers, kept in their own order
const FULL_RUNS = 100;            // runs per page and mode in a full run
const RELEASE_GAP_MS = 5;         // ordered replay: host time after each fulfil before the next answer goes out

function browserPaths() {
  const root = process.env.PLAYWRIGHT_BROWSERS_PATH;
  const shellDir = fs.readdirSync(root).find(d => d.startsWith('chromium_headless_shell'));
  const shell = path.join(root, shellDir, 'chrome-headless-shell-linux-arm64', 'chrome-headless-shell');
  return { shell };
}
const launchOptions = (build, args = []) => (build === 'shell' ? { executablePath: browserPaths().shell, args } : { channel: 'chromium', args });

// Each mode names the mode it builds on and what it adds. Fields:
//   build: 'full' (Chromium, new headless) or 'shell' (chrome-headless-shell)
//   replay: null (live server), 'har' (Playwright routeFromHAR), 'ordered' (orderedReplay below)
//   total: the ordered replay keeps renderer-made requests in the one recorded order too
//   clock: Playwright page.clock, set up with one pauseAt call; inject: INJECT (seeded Math.random and crypto)
//   vt: Chromium virtual time (Emulation.setVirtualTimePolicy); frames: frame control (--deterministic-mode, beginFrame)
// Listed as pairs because JavaScript orders integer-like object keys ('1', '4') first; MODE_KEYS keeps this order.
const MODE_LIST = [
  ['1',   { build: 'full',  base: null, adds: 'Chromium (full build, new headless) with Playwright\'s default launch flags; no controls' }],
  ['2',   { build: 'full',  base: '1',   replay: 'har', adds: 'network answered by Playwright\'s HAR replay (routeFromHAR)' }],
  ['2o',  { build: 'full',  base: '1',   replay: 'ordered', adds: 'network answered by the ordered replay (recorded order, recorded delay, one answer at a time with a fixed gap)' }],
  ['2ot', { build: 'full',  base: '2o',  replay: 'ordered', total: true, adds: 'every answer in recorded order, renderer-made ones (image, font, media) included; answers are ordered, requests are not' }],
  ['3h',  { build: 'full',  base: '2',   replay: 'har', clock: true, inject: true, adds: 'injected clock (Playwright page.clock) and injected random sources' }],
  ['3',   { build: 'full',  base: '2o',  replay: 'ordered', clock: true, inject: true, adds: 'injected clock (Playwright page.clock) and injected random sources' }],
  ['1s',  { build: 'shell', base: '1',   adds: 'chrome-headless-shell build instead of the full build' }],
  ['2os', { build: 'shell', base: '1s',  replay: 'ordered', adds: 'network answered by the ordered replay' }],
  ['3s',  { build: 'shell', base: '2os', replay: 'ordered', clock: true, inject: true, adds: 'injected clock (Playwright page.clock) and injected random sources' }],
  ['4v',  { build: 'shell', base: '2os', replay: 'ordered', vt: true, adds: 'Chromium virtual time, without frame control' }],
  ['4f',  { build: 'shell', base: '2os', replay: 'ordered', frames: true, adds: 'frame control (--deterministic-mode, frames issued by beginFrame every 16 ms of real time), without virtual time' }],
  ['4',   { build: 'shell', base: '2os', replay: 'ordered', vt: true, frames: true, adds: 'virtual time and frame control together (4v + 4f)' }],
  ['5',   { build: 'shell', base: '4',   replay: 'ordered', vt: true, frames: true, inject: true, adds: 'injected random sources (the clock stays with virtual time)' }],
  ['5h',  { build: 'shell', base: '5',   replay: 'har', vt: true, frames: true, inject: true, adds: 'Playwright\'s HAR replay instead of the ordered replay' }],
];
const MODES = Object.fromEntries(MODE_LIST), MODE_KEYS = MODE_LIST.map(([k]) => k);
const FRAME_FLAGS = ['--deterministic-mode'];
const modeArgs = M => (M.frames ? FRAME_FLAGS : []);
// Playwright's actionability wait needs rendered frames; under virtual time with frame control the harness issues
// frames only between actions, so the wait never ends. Only those modes click with force (see controls.json).
const forceClicks = M => !!(M.vt && M.frames);
// What else a mode changes in how the harness drives the page, besides the control it adds (the table's legend).
function alsoChanges(M) {
  const x = [];
  if (M.vt) x.push(`waits are fixed virtual-time budgets (${NAV_VT_MS} ms for load, ${STEP_MS} ms after each action, ${READY_VT_MS} ms for a page's completion flag), not waits for a condition in real time`);
  if (forceClicks(M)) x.push('clicks are forced (no actionability wait)');
  if (M.frames) x.push('the screenshot is taken by beginFrame, not page.screenshot');
  return x.join('; ') || '—';
}

// ---- page time drivers. Interface: nav(url), adv(ms), after(cond, vtMs), capture() -> { shot, dom }, stop().
// after(cond): real-time drivers wait until cond holds and then give STEP_MS; virtual-time drivers give a fixed
// budget and then require cond, so every capture happens at a fixed virtual time.

async function pollUntil(page, fn, tick) {
  const t0 = Date.now();
  while (Date.now() - t0 < WAIT_REAL_MS) { if (await page.evaluate(fn)) return; await tick(); }
  throw new Error('condition not met within ' + WAIT_REAL_MS + ' ms: ' + String(fn));
}
const realNav = page => url => page.goto(url, { waitUntil: 'load', timeout: WAIT_REAL_MS });
// The serialised page is taken first: Playwright's screenshot is told not to touch the caret (caret: 'initial').
const realCapture = page => async () => { const dom = await page.content(); const shot = await page.screenshot({ caret: 'initial', timeout: 15000 }); return { shot, dom }; };

function realDriver(page) {
  const wait = ms => page.waitForTimeout(ms);
  return {
    nav: realNav(page), adv: wait, capture: realCapture(page), stop() {},
    async after(cond) { await pollUntil(page, cond, () => wait(10)); await wait(STEP_MS); },
  };
}
// Playwright clock, paused: the page reads fake time only. Real time passes as in the real-time modes, and the fake
// clock is moved forward by the same amount in 10 ms slices so that the page's timers run.
function clockDriver(page) {
  const adv = async ms => { for (let t = 0; t < ms; t += 10) { const s = Math.min(10, ms - t); await page.clock.runFor(s); await page.waitForTimeout(s); } };
  return {
    nav: realNav(page), adv, capture: realCapture(page), stop() {},
    async after(cond) { await pollUntil(page, cond, () => adv(10)); await adv(STEP_MS); },
  };
}
// Frame control in real time: a pump issues a frame every 16 ms of real time from page creation to capture.
function frameDriver(page, cdp) {
  let pumping = true;
  const pump = (async () => { while (pumping) { await cdp.send('HeadlessExperimental.beginFrame', {}).catch(() => {}); await new Promise(r => setTimeout(r, FRAME_MS)); } })();
  const wait = ms => page.waitForTimeout(ms);
  return {
    nav: realNav(page), adv: wait,
    async after(cond) { await pollUntil(page, cond, () => wait(10)); await wait(STEP_MS); },
    // the frame that carries the screenshot runs the page's animation frame; the serialised page is taken right after it
    async capture() { pumping = false; await pump; const r = await cdp.send('HeadlessExperimental.beginFrame', { screenshot: { format: 'png' } });
      if (!r.screenshotData) throw new Error('beginFrame returned no screenshot'); return { shot: Buffer.from(r.screenshotData, 'base64'), dom: await page.content() }; },
    async stop() { pumping = false; await pump; },
  };
}
// Virtual time, policy pauseIfNetworkFetchesPending: no virtual time passes while the replay holds an answer, so the
// page sees replayed answers in the order they are released but with no virtual time passing for their delay. Two
// things seen only in traces (not committed; README, "Virtual time and the recorded order"): a budget ended while
// fetches were still pending, and an answered script did not run until no other fetch was pending.
// With frame control a frame is issued by beginFrame after each 16 ms budget; without it the compositor runs in real time.
function vtDriver(page, cdp, ticksBase, frames) {
  let ticks = 0;
  async function frame(ms, shot) {
    const expired = new Promise((res, rej) => {
      const t = setTimeout(() => rej(new Error('virtualTimeBudgetExpired not received in 20 s')), 20000);
      cdp.once('Emulation.virtualTimeBudgetExpired', () => { clearTimeout(t); res(); });
    });
    await cdp.send('Emulation.setVirtualTimePolicy', { policy: 'pauseIfNetworkFetchesPending', budget: ms });
    await expired;
    ticks += ms;
    if (!frames) return null;
    const r = await cdp.send('HeadlessExperimental.beginFrame', { frameTimeTicks: ticksBase + ticks, interval: ms, ...(shot ? { screenshot: { format: 'png' } } : {}) });
    if (shot && !r.screenshotData) throw new Error('beginFrame returned no screenshot');
    return shot ? Buffer.from(r.screenshotData, 'base64') : null;
  }
  const adv = async ms => { for (let t = 0; t < ms; t += FRAME_MS) await frame(Math.min(FRAME_MS, ms - t)); };
  const require_ = async (cond, what) => { if (!(await page.evaluate(cond))) throw new Error(what + ': ' + String(cond)); };
  return {
    async nav(url) {
      await cdp.send('Page.navigate', { url });
      await adv(NAV_VT_MS);
      await require_(() => document.readyState === 'complete', `page not loaded after ${NAV_VT_MS} ms of virtual time`);
    },
    adv,
    async after(cond, vtMs = STEP_MS) { await adv(vtMs); await require_(cond, `condition not met after ${vtMs} ms of virtual time`); },
    async capture() {
      if (frames) { const shot = await frame(FRAME_MS, true); return { shot, dom: await page.content() }; }
      return realCapture(page)(); // virtual time is paused here, so no page timer runs between the two captures
    },
    stop() {},
  };
}

// Ordered replay: answers come from the recording, released in recorded order: the order in which the recording run's
// answers arrived (Playwright's response events), a sequence number record-har.js stores in each HAR entry as _arrival. Each answer is released no
// earlier than its recorded duration after the page asked for it.
// Answers to requests the renderer makes during style and layout (RENDERER_TYPES) are kept out of the page-made order:
// under frame control such a request is sent only when a frame is issued, so holding script answers for it deadlocks.
// Among themselves they keep recorded order, but only against those already requested: one waits for an
// earlier-recorded renderer answer that is pending, never for a request that has not been made. total: true puts every
// answer in the one order (mode 2ot).
// Releases are serialised: one answer at a time, each after the previous fulfil has resolved and then gapMs of host
// time (RELEASE_GAP_MS). Order alone is not enough: answers fulfilled in the same event-loop turn reach the page in
// either order (controls.json, release-gap series). When a page-made and a renderer-made answer are both releasable, the
// one earlier in recorded order goes first.
// A request that is not in the recording fails the run, and so does an answer that has waited ORDER_WAIT_MS since its
// delay passed for a request recorded before it that has not been made: the stall. failure() returns the first
// failure's reason and failureKind() its kind, set here where it is raised: 'stall', 'unrecorded' (a request not in
// the recording) or 'fulfil' (a fulfil that failed). The tryout leaves a cell out only on the kind 'stall' (cells.js).
// clock: the time and timers it runs on, real by default; only test/replay-queue.js passes its own, so that its
// cases do not depend on host load. No run passes it, and nothing outside the call sets it.
const REAL_CLOCK = { now: () => performance.now(), setTimeout: (fn, ms) => setTimeout(fn, ms), clearTimeout: t => clearTimeout(t) };
function orderedReplay(harFile, { total = false, gapMs = RELEASE_GAP_MS, clock = REAL_CLOCK } = {}) {
  const har = JSON.parse(fs.readFileSync(harFile, 'utf8'));
  const all = har.log.entries.map((e, i) => {
    if (!Number.isInteger(e._arrival)) throw new Error(`${harFile}: entry ${i} has no _arrival; record with harness/record-har.js`);
    return { e, key: e.request.method + ' ' + e.request.url, type: e._resourceType, seq: e._arrival,
      renderer: !total && RENDERER_TYPES.has(e._resourceType), delay: Math.max(0, Math.round(e.time)),
      route: null, ready: false, readyAt: 0, released: false };
  }).sort((a, b) => a.seq - b.seq);
  const entries = all.filter(x => !x.renderer), rendered = all.filter(x => x.renderer);
  let next = 0, failure = null, kind = null, watchdog = null, busy = false;
  const fail = (msg, k) => { if (!failure) { failure = msg; kind = k; } };
  const sleep = ms => new Promise(r => clock.setTimeout(r, ms));
  async function respond(x) {
    x.released = true;
    const r = x.e.response, c = r.content || {};
    const headers = {};
    for (const h of r.headers || []) if (!/^(content-length|transfer-encoding|connection|keep-alive|date)$/i.test(h.name)) headers[h.name] = h.value;
    const body = c.text === undefined ? '' : Buffer.from(c.text, c.encoding === 'base64' ? 'base64' : 'utf8');
    await x.route.fulfill({ status: r.status, headers, body }).catch(err => fail('replay: fulfil failed for ' + x.key + ': ' + err.message.split('\n')[0], 'fulfil'));
  }
  // the next answer that may go out: the next page-made one in recorded order if it is ready, and the earliest-recorded
  // pending renderer-made one if it is ready; of the two, the one earlier in recorded order
  function releasable() {
    while (next < entries.length && entries[next].released) next++; // past the page-made answers already released
    const p = next < entries.length && entries[next].ready ? entries[next] : null;
    const pending = rendered.find(x => x.route && !x.released), r = pending && pending.ready ? pending : null;
    return p && r ? (p.seq < r.seq ? p : r) : p || r;
  }
  async function pump() {
    if (busy) return;
    busy = true;
    for (let x; (x = releasable()); ) { await respond(x); if (gapMs) await sleep(gapMs); }
    busy = false;
    arm();
  }
  // page-made answers whose delay has passed but that wait for the next request in recorded order, not yet made
  const blocked = () => (next < entries.length && !entries[next].route ? entries.filter(x => x.ready && !x.released) : []);
  function arm() {
    if (watchdog) return;
    const held = blocked();
    if (!held.length) return;
    const since = Math.min(...held.map(x => x.readyAt));
    watchdog = clock.setTimeout(() => {
      watchdog = null;
      const h = blocked();
      if (!h.length || Math.min(...h.map(x => x.readyAt)) + ORDER_WAIT_MS > clock.now()) return arm();
      const n = entries[next];
      fail(`replay: ${n.key} (${n.type}), next in recorded order, was not requested within ${ORDER_WAIT_MS} ms while ${h.length} answer(s) waited for it`, 'stall');
      for (const x of h) { x.released = true; x.route.abort().catch(() => {}); }
    }, Math.max(0, since + ORDER_WAIT_MS - clock.now()));
  }
  const handler = (route, request) => {
    const key = request.method() + ' ' + request.url();
    const x = all.find(y => !y.route && y.key === key);
    if (!x || failure) { fail('replay: request not in the recording: ' + key, 'unrecorded'); return route.abort(); }
    x.route = route;
    clock.setTimeout(() => { x.ready = true; x.readyAt = clock.now(); pump(); }, x.delay);
    pump();
  };
  return { handler, failure: () => failure, failureKind: () => kind, stop: () => { clock.clearTimeout(watchdog); watchdog = null; } };
}

const INJECT = `(() => {
  let s = 0x9E3779B9;
  const rnd = () => { s |= 0; s = s + 0x6D2B79F5 | 0; let t = Math.imul(s ^ s >>> 15, 1 | s); t = t + Math.imul(t ^ t >>> 7, 61 | t) ^ t; return ((t ^ t >>> 14) >>> 0) / 4294967296; };
  Math.random = rnd;
  const gv = a => { const b = new Uint8Array(a.buffer, a.byteOffset, a.byteLength); for (let i = 0; i < b.length; i++) b[i] = Math.floor(rnd() * 256); return a; };
  crypto.getRandomValues = gv;
  crypto.randomUUID = () => { const b = gv(new Uint8Array(16)); b[6] = b[6] & 15 | 64; b[8] = b[8] & 63 | 128;
    const h = Array.from(b, x => x.toString(16).padStart(2, '0')).join('');
    return h.slice(0, 8) + '-' + h.slice(8, 12) + '-' + h.slice(12, 16) + '-' + h.slice(16, 20) + '-' + h.slice(20); };
})();`;

// Scripted flow for the real application (TodoMVC). Each action is followed by a check that it took effect, so an
// action that does not land fails the run instead of producing a different outcome.
async function appFlow(page, t, force) {
  const C = force ? { force: true } : {};
  const count = n => `document.querySelectorAll('#todo-list li').length === ${n}`; // an expression string, evaluated in the page
  const add = async (text, n) => { await page.fill('#new-todo', text); await page.press('#new-todo', 'Enter'); await t.after(count(n)); };
  await add('Buy milk', 1); await add('Walk the dog', 2); await add('Write the report', 3);
  await page.click('#todo-list li:nth-child(2) .toggle', C);
  await t.after(() => document.querySelector('#todo-list li:nth-child(2)').classList.contains('completed'));
  await page.dblclick('#todo-list li:nth-child(3) label', C);
  await t.after(() => document.querySelector('#todo-list li:nth-child(3)').classList.contains('editing'));
  await page.fill('#todo-list li:nth-child(3) .edit', 'Write the final report'); await page.press('#todo-list li:nth-child(3) .edit', 'Enter');
  await t.after(() => { const li = document.querySelector('#todo-list li:nth-child(3)'); return !li.classList.contains('editing') && li.querySelector('label').textContent === 'Write the final report'; });
  await page.click('#filters a[href="#/active"]', C);
  await t.after(() => location.hash === '#/active' && document.querySelector('#filters a.selected').getAttribute('href') === '#/active' && document.querySelectorAll('#todo-list li').length === 2);
  await page.click('#filters a[href="#/"]', C);
  await t.after(() => location.hash === '#/' && document.querySelector('#filters a.selected').getAttribute('href') === '#/' && document.querySelectorAll('#todo-list li').length === 3);
}

// varies: the signals the page is built to vary on with no controls; the analysis checks each one in modes 1 and 1s.
const PAGES = {
  static: { path: '/static.html', title: 'static', settle: 300, varies: [] },
  timers: { path: '/timers.html', title: 'timers', settle: 1000, varies: ['shot', 'dom'] },
  random: { path: '/random.html', title: 'random', settle: 300, varies: ['shot', 'dom', 'console'] },
  slow:   { path: '/slow.html', title: 'slow', settle: 100, ready: () => window.__ready === true, varies: ['dom', 'requests', 'console'] },
  app:    { path: '/app/', title: 'VanillaJS • TodoMVC', settle: 300, flow: appFlow, varies: ['dom', 'requests'] },
};

module.exports = { chromium, BASE, CONTEXT, FIXED_EPOCH_MS, FRAME_MS, STEP_MS, NAV_VT_MS, READY_VT_MS, ORDER_WAIT_MS, RENDERER_TYPES, RELEASE_GAP_MS, FULL_RUNS, browserPaths, launchOptions, MODES, MODE_KEYS, modeArgs, forceClicks, alsoChanges,
  PAGES, INJECT, realDriver, clockDriver, frameDriver, vtDriver, orderedReplay };
