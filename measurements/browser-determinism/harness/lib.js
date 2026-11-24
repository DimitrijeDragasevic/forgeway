// Shared definitions: pages, modes, and the three ways of letting page time pass.
const { chromium } = require('playwright');
const fs = require('fs'), path = require('path');

const BASE = process.env.BASE || 'http://127.0.0.1:8765';
const VIEWPORT = { width: 800, height: 600 };
const FIXED_EPOCH_MS = Date.UTC(2026, 0, 1, 12, 0, 0); // the pretend "now" for modes that control time
const FRAME_MS = 16;

function browserPaths() {
  const root = process.env.PLAYWRIGHT_BROWSERS_PATH;
  const shellDir = fs.readdirSync(root).find(d => d.startsWith('chromium_headless_shell'));
  const shell = path.join(root, shellDir, 'chrome-headless-shell-linux-arm64', 'chrome-headless-shell');
  return { shell };
}

// Every mode is a set of switches; each mode below adds to an earlier one.
const SHELL_FLAGS = ['--deterministic-mode', '--enable-begin-frame-control', '--run-all-compositor-stages-before-draw'];
const MODES = {
  '1':  { desc: 'Chromium (full build), no controls', build: 'full' },
  '2':  { desc: '1 + network answered from HAR', build: 'full', har: true },
  '3':  { desc: '2 + injected clock and seeded random sources (Playwright clock API + init script)', build: 'full', har: true, clock: true, inject: true },
  '4':  { desc: 'chrome-headless-shell + HAR + virtual time + beginFrame + deterministic flags + V8 --random-seed', build: 'shell', har: true, vt: true, flags: SHELL_FLAGS, v8seed: true },
  // attribution rows: what the build alone, and each Chromium-side control, add
  '1s': { desc: 'chrome-headless-shell, no controls', build: 'shell' },
  '2s': { desc: '1s + network answered from HAR', build: 'shell', har: true },
  '3s': { desc: '2s + injected clock and seeded random sources', build: 'shell', har: true, clock: true, inject: true },
  // --deterministic-mode is left out here: with it page.screenshot() never returns (see controls.json)
  '4n': { desc: '2s + --run-all-compositor-stages-before-draw and V8 --random-seed, no virtual time (real time, normal screenshots)', build: 'shell', har: true, flags: ['--run-all-compositor-stages-before-draw'], v8seed: true },
  '5':  { desc: '4 + injected seeded crypto/Math.random (clock left to virtual time)', build: 'shell', har: true, vt: true, flags: SHELL_FLAGS, v8seed: true, inject: true },
};

// Page-time driver. adv(ms) lets ms of page time pass; until(fn) waits for a page condition.
// "real": wall-clock. "clock": Playwright fake clock. "vt": CDP virtual time driven frame by frame.
function realDriver(page) {
  return {
    async adv(ms) { await page.waitForTimeout(ms); },
    async until(fn) { await page.waitForFunction(fn, null, { timeout: 20000, polling: 10 }); },
    async capture() { return page.screenshot({ timeout: 15000 }); },
  };
}
function clockDriver(page) {
  return {
    async adv(ms) { await page.clock.runFor(ms); },
    async until(fn) {
      for (let i = 0; i < 4000; i++) {
        if (await page.evaluate(fn)) return;
        await page.clock.runFor(10); await new Promise(r => setTimeout(r, 5));
      }
      throw new Error('until: timeout');
    },
    async capture() { return page.screenshot(); },
  };
}
function vtDriver(page, cdp, base) {
  let ticks = 0, lastShot = null;
  async function frame(ms, shot) {
    const expired = new Promise((res, rej) => {
      const t = setTimeout(() => rej(new Error('virtualTimeBudgetExpired timeout')), 20000);
      cdp.once('Emulation.virtualTimeBudgetExpired', () => { clearTimeout(t); res(); });
    });
    await cdp.send('Emulation.setVirtualTimePolicy', { policy: 'pauseIfNetworkFetchesPending', budget: ms });
    await expired;
    ticks += ms;
    const r = await cdp.send('HeadlessExperimental.beginFrame',
      { frameTimeTicks: base + ticks, interval: ms, ...(shot ? { screenshot: { format: 'png' } } : {}) });
    if (shot) lastShot = Buffer.from(r.screenshotData, 'base64');
  }
  return {
    async adv(ms) { for (let t = 0; t < ms; t += FRAME_MS) await frame(Math.min(FRAME_MS, ms - t)); },
    async until(fn) {
      for (let i = 0; i < 2000; i++) {
        if (await page.evaluate(fn)) return;
        await frame(FRAME_MS);
      }
      throw new Error('until: timeout');
    },
    // the frame that carries the screenshot also advances one frame of page time
    async capture() { await frame(FRAME_MS, true); return lastShot; },
  };
}

const INJECT = `(() => {
  let s = 0x9E3779B9;
  const rnd = () => { s |= 0; s = s + 0x6D2B79F5 | 0; let t = Math.imul(s ^ s >>> 15, 1 | s); t = t + Math.imul(t ^ t >>> 7, 61 | t) ^ t; return ((t ^ t >>> 14) >>> 0) / 4294967296; };
  Math.random = rnd;
  const gv = a => { for (let i = 0; i < a.length; i++) a[i] = Math.floor(rnd() * 256) & 255; return a; };
  crypto.getRandomValues = gv;
  crypto.randomUUID = () => { const b = gv(new Uint8Array(16)); b[6] = b[6] & 15 | 64; b[8] = b[8] & 63 | 128;
    const h = Array.from(b, x => x.toString(16).padStart(2, '0')).join('');
    return h.slice(0, 8) + '-' + h.slice(8, 12) + '-' + h.slice(12, 16) + '-' + h.slice(16, 20) + '-' + h.slice(20); };
})();`;

// Scripted flow for the real application (TodoMVC). step() lets a little page time pass after each action.
async function appFlow(page, step) {
  const add = async t => { await page.fill('#new-todo', t); await page.press('#new-todo', 'Enter'); await step(); };
  await add('Buy milk'); await add('Walk the dog'); await add('Write the report');
  // click() with force: Playwright's "stable" check waits for animation frames, which never come under begin-frame control
  const F = { force: true };
  await page.click('#todo-list li:nth-child(2) .toggle', F); await step();
  await page.dblclick('#todo-list li:nth-child(3) label', F); await step();
  await page.fill('#todo-list li:nth-child(3) .edit', 'Write the final report'); await page.press('#todo-list li:nth-child(3) .edit', 'Enter'); await step();
  await page.click('#filters a[href="#/active"]', F); await step();
  await page.click('#filters a[href="#/"]', F); await step();
}

const PAGES = {
  static: { path: '/static.html', title: 'static', settle: 300 },
  timers: { path: '/timers.html', title: 'timers', settle: 1000 },
  random: { path: '/random.html', title: 'random', settle: 300 },
  slow:   { path: '/slow.html', title: 'slow', settle: 100, ready: () => window.__ready === true },
  app:    { path: '/app/', title: 'VanillaJS \u2022 TodoMVC', settle: 300, flow: appFlow },
};

module.exports = { chromium, BASE, VIEWPORT, FIXED_EPOCH_MS, FRAME_MS, browserPaths, MODES, PAGES, INJECT, realDriver, clockDriver, vtDriver };
