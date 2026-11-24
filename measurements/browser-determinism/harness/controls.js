// Usage: HAR_DIR=DIR node harness/controls.js --out FILE
// Tries each control in each build, one flag at a time where flags are involved, and records what happened:
// "result" is the observed value or the exact error. Writes JSON; the README's controls section is read from it.
const fs = require('fs'), path = require('path');
const L = require('./lib');
const arg = (k, d) => { const i = process.argv.indexOf('--' + k); return i > 0 ? process.argv[i + 1] : d; };
const BUILDS = { 'chromium (full, new headless)': 'full', 'chrome-headless-shell': 'shell' };
const HAR_DIR = process.env.HAR_DIR || 'har';
const err = e => String(e.message || e).split('\n')[0];
const sleep = ms => new Promise(r => setTimeout(r, ms));
const within = (p, ms, what) => Promise.race([p, new Promise((_, j) => setTimeout(() => j(new Error(`${what} did not return in ${ms / 1000} s`)), ms))]);
const FLAG_SETS = [[], ['--enable-begin-frame-control'], ['--run-all-compositor-stages-before-draw'],
  ['--enable-begin-frame-control', '--run-all-compositor-stages-before-draw'], ['--deterministic-mode']];
const flagName = f => (f.length ? f.join(' ') : 'no flags');

async function withPage(build, args, fn) {
  const browser = await L.chromium.launch(L.launchOptions(build, args));
  try {
    const ctx = await browser.newContext(L.CONTEXT);
    const page = await ctx.newPage();
    return await fn(page, ctx);
  } finally { await browser.close(); }
}
async function pausedVT(page, ctx) {
  const cdp = await ctx.newCDPSession(page);
  const r = await cdp.send('Emulation.setVirtualTimePolicy', { policy: 'pause', initialVirtualTime: L.FIXED_EPOCH_MS / 1000 });
  return { cdp, ticksBase: r.virtualTimeTicksBase };
}
async function addTodo(page) { await page.fill('#new-todo', 'a'); await page.press('#new-todo', 'Enter'); }

(async () => {
  const rows = [], versions = {};
  const row = async (build, control, fn) => {
    let r; try { r = { build, control, result: String(await fn()) }; } catch (e) { r = { build, control, result: 'error: ' + err(e) }; }
    rows.push(r); console.log(r.build + ' | ' + r.control + ' | ' + r.result);
  };
  for (const [build, b] of Object.entries(BUILDS)) {
    const br = await L.chromium.launch(L.launchOptions(b));
    versions[build] = br.version(); await br.close();

    // --- injected clock: why mode 3 sets up Playwright's clock with one pauseAt call
    await row(build, 'page.clock install(T) then pauseAt(T+100) at once: performance.now() at load, 5 launches', async () => {
      const v = [];
      for (let i = 0; i < 5; i++) v.push(await withPage(b, [], async page => {
        await page.clock.install({ time: L.FIXED_EPOCH_MS }); await page.clock.pauseAt(L.FIXED_EPOCH_MS + 100);
        await page.goto(L.BASE + '/static.html'); return page.evaluate(() => performance.now());
      }));
      return v.join(', ');
    });
    await row(build, 'page.clock install(T), 50 ms of host time, pauseAt(T+100): performance.now() at load', () => withPage(b, [], async page => {
      await page.clock.install({ time: L.FIXED_EPOCH_MS }); await sleep(50); await page.clock.pauseAt(L.FIXED_EPOCH_MS + 100);
      await page.goto(L.BASE + '/static.html'); return page.evaluate(() => performance.now());
    }));
    await row(build, 'page.clock pauseAt(T) alone: performance.now() and Date.now() - T at load, 5 launches', async () => {
      const v = [];
      for (let i = 0; i < 5; i++) v.push(await withPage(b, [], async page => {
        await page.clock.pauseAt(L.FIXED_EPOCH_MS); await sleep(i * 20);
        await page.goto(L.BASE + '/static.html'); return page.evaluate(T => performance.now() + '/' + (Date.now() - T), L.FIXED_EPOCH_MS);
      }));
      return v.join(', ');
    });

    // --- replay layers and the favicon request
    await row(build, 'routeFromHAR: static page title', () => withPage(b, [], async page => {
      await page.routeFromHAR(path.join(HAR_DIR, 'static.har'), { url: /127\.0\.0\.1/, notFound: 'abort' });
      await page.goto(L.BASE + '/static.html'); return page.title();
    }));
    await row(build, 'ordered replay: static page title, replay failure', () => withPage(b, [], async page => {
      const rp = L.orderedReplay(path.join(HAR_DIR, 'static.har')); await page.route(/127\.0\.0\.1/, rp.handler);
      await page.goto(L.BASE + '/static.html'); const t = await page.title(); rp.stop(); return t + ', ' + (rp.failure() || 'none');
    }));
    await row(build, 'favicon under routeFromHAR: server hits / in request event / seen by page.route', async () => {
      const count = async () => +(await (await fetch(L.BASE + '/__favicons')).text());
      const before = await count(); let seen = 0, routed = 0;
      await withPage(b, [], async page => {
        page.on('request', r => { if (r.url().includes('favicon')) seen++; });
        await page.route(/favicon/, route => { routed++; return route.fallback(); });
        await page.routeFromHAR(path.join(HAR_DIR, 'static.har'), { url: /127\.0\.0\.1/, notFound: 'abort' });
        await page.goto(L.BASE + '/static.html'); await page.waitForTimeout(1000);
      });
      return `${(await count()) - before} / ${seen} / ${routed}`;
    });

    // --- virtual time without frame control
    await row(build, 'virtual time, no frame control: readyState, setInterval count, rAF count after 1024 virtual ms on timers', () => withPage(b, [], async (page, ctx) => {
      const { cdp } = await pausedVT(page, ctx); const t = L.vtDriver(page, cdp, 0, false);
      await t.nav(L.BASE + '/timers.html');
      return page.evaluate(() => document.readyState + ', ' + document.getElementById('count').textContent + ', ' + document.getElementById('frames').textContent);
    }));
    await row(build, 'virtual time paused, no frame control: page.screenshot()', () => withPage(b, [], async (page, ctx) => {
      const { cdp } = await pausedVT(page, ctx); await L.vtDriver(page, cdp, 0, false).nav(L.BASE + '/static.html');
      return 'bytes=' + (await within(page.screenshot({ caret: 'initial' }), 10000, 'page.screenshot()')).length;
    }));
    await row(build, 'virtual time paused, no frame control: unforced click lands', () => withPage(b, [], async (page, ctx) => {
      const { cdp } = await pausedVT(page, ctx); const t = L.vtDriver(page, cdp, 0, false);
      await t.nav(L.BASE + '/app/'); await addTodo(page); await t.adv(64);
      await page.click('#todo-list li .toggle', { timeout: 5000 }); await t.adv(64);
      return 'class=' + await page.evaluate(() => document.querySelector('#todo-list li').className);
    }));

    // --- frame control, one flag set at a time
    for (const flags of FLAG_SETS) {
      await row(build, `HeadlessExperimental.beginFrame with screenshot, ${flagName(flags)}`, () => withPage(b, flags, async (page, ctx) => {
        await within(page.goto(L.BASE + '/static.html'), 10000, 'page.goto');
        const cdp = await ctx.newCDPSession(page);
        const r = await within(cdp.send('HeadlessExperimental.beginFrame', { screenshot: { format: 'png' } }), 10000, 'beginFrame');
        return 'screenshot base64 length=' + (r.screenshotData || '').length;
      }));
      await row(build, `page.screenshot(), ${flagName(flags)}`, () => withPage(b, flags, async page => {
        await within(page.goto(L.BASE + '/static.html'), 10000, 'page.goto');
        return 'bytes=' + (await within(page.screenshot({ caret: 'initial' }), 10000, 'page.screenshot()')).length;
      }));
    }
    await row(build, '--deterministic-mode, frames issued every 16 ms of real time: unforced click lands', () => withPage(b, ['--deterministic-mode'], async (page, ctx) => {
      const t = L.frameDriver(page, await ctx.newCDPSession(page));
      try { await t.nav(L.BASE + '/app/'); await addTodo(page); await page.click('#todo-list li .toggle', { timeout: 5000 }); await t.adv(64);
        return 'class=' + await page.evaluate(() => document.querySelector('#todo-list li').className); }
      finally { await t.stop(); }
    }));
    await row(build, '--deterministic-mode with virtual time, frames only between actions: unforced click', () => withPage(b, ['--deterministic-mode'], async (page, ctx) => {
      const { cdp, ticksBase } = await pausedVT(page, ctx); const t = L.vtDriver(page, cdp, ticksBase, true);
      await t.nav(L.BASE + '/app/'); await addTodo(page); await t.adv(64);
      await page.click('#todo-list li .toggle', { timeout: 5000 });
      return 'clicked';
    }));

    // --- V8 seed: what it fixes and what it does not
    await row(build, '--js-flags=--random-seed=42: Math.random() in 3 launches', async () => {
      const v = []; for (let i = 0; i < 3; i++) v.push(await withPage(b, ['--js-flags=--random-seed=42'], async page => { await page.goto('about:blank'); return page.evaluate(() => Math.random()); }));
      return v.join(', ');
    });
    await row(build, '--js-flags=--random-seed=42: crypto.getRandomValues(4 bytes) in 3 launches', async () => {
      const v = []; for (let i = 0; i < 3; i++) v.push(await withPage(b, ['--js-flags=--random-seed=42'], async page => { await page.goto('about:blank'); return page.evaluate(() => Array.from(crypto.getRandomValues(new Uint8Array(4))).join('.')); }));
      return v.join(', ');
    });
  }
  fs.writeFileSync(arg('out', 'controls.json'), JSON.stringify({ playwright: require('playwright/package.json').version, builds: versions, rows }, null, 2) + '\n');
})().catch(e => { console.error(e); process.exit(1); });
