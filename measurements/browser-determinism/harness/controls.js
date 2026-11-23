// Usage: node harness/controls.js --out FILE
// Checks which control works in which build, with the exact error when it does not. Writes JSON.
const fs = require('fs'), path = require('path');
const L = require('./lib');
const arg = (k, d) => { const i = process.argv.indexOf('--' + k); return i > 0 ? process.argv[i + 1] : d; };
const BUILDS = {
  'chromium (full, new headless)': () => ({ channel: 'chromium' }),
  'chrome-headless-shell': () => ({ executablePath: L.browserPaths().shell }),
};
const err = e => String(e.message || e).split('\n')[0];
const FLAGS = ['--deterministic-mode', '--enable-begin-frame-control', '--run-all-compositor-stages-before-draw'];

async function withPage(launch, args, fn) {
  const browser = await L.chromium.launch({ ...launch, args });
  try {
    const ctx = await browser.newContext({ viewport: L.VIEWPORT });
    const page = await ctx.newPage();
    return await fn(page, ctx);
  } finally { await browser.close(); }
}
async function check(rows, build, control, fn) {
  try { rows.push({ build, control, works: true, detail: String(await fn()) }); }
  catch (e) { rows.push({ build, control, works: false, detail: err(e) }); }
}

(async () => {
  const rows = [];
  const versions = {};
  for (const [build, mk] of Object.entries(BUILDS)) {
    const launch = mk();
    versions[build] = await withPage(launch, [], async page => (await page.evaluate(() => navigator.userAgent)));
    const b = await L.chromium.launch(launch); versions[build] = b.version() + ' | ' + versions[build]; await b.close();

    await check(rows, build, 'page.clock (install, pauseAt, runFor)', () => withPage(launch, [], async page => {
      await page.clock.install({ time: L.FIXED_EPOCH_MS }); await page.clock.pauseAt(L.FIXED_EPOCH_MS + 100);
      await page.goto('about:blank');
      await page.evaluate(() => { window.t = []; setTimeout(() => window.t.push(Date.now()), 500); });
      await page.clock.runFor(500);
      return 'timer fired at fake Date.now()=' + (await page.evaluate(() => window.t[0]));
    }));
    await check(rows, build, 'routeFromHAR (replay from recording)', () => withPage(launch, [], async page => {
      await page.routeFromHAR(path.join(process.env.HAR_DIR || 'har', 'static.har'), { url: /127\.0\.0\.1/, notFound: 'abort' });
      await page.goto(L.BASE + '/static.html'); return 'title=' + await page.title();
    }));
    await check(rows, build, 'Emulation.setVirtualTimePolicy (pause, budget, expiry event)', () => withPage(launch, [], async (page, ctx) => {
      const cdp = await ctx.newCDPSession(page);
      await cdp.send('Emulation.setVirtualTimePolicy', { policy: 'pause', initialVirtualTime: L.FIXED_EPOCH_MS / 1000 });
      await cdp.send('Page.navigate', { url: L.BASE + '/timers.html' });
      const exp = new Promise((r, j) => { cdp.once('Emulation.virtualTimeBudgetExpired', r); setTimeout(() => j(new Error('no expiry event in 10s')), 10000); });
      await cdp.send('Emulation.setVirtualTimePolicy', { policy: 'pauseIfNetworkFetchesPending', budget: 1000 });
      await exp;
      return 'Date.now() after 1000 ms budget = ' + (await page.evaluate(() => Date.now()));
    }));
    await check(rows, build, 'HeadlessExperimental.beginFrame, without --enable-begin-frame-control', () => withPage(launch, [], async (page, ctx) => {
      const cdp = await ctx.newCDPSession(page);
      const r = await cdp.send('HeadlessExperimental.beginFrame', { screenshot: { format: 'png' } });
      return 'screenshot bytes=' + (r.screenshotData || '').length;
    }));
    await check(rows, build, 'HeadlessExperimental.beginFrame, with ' + FLAGS.join(' '), () => withPage(launch, FLAGS, async (page, ctx) => {
      const cdp = await ctx.newCDPSession(page);
      const r = await cdp.send('HeadlessExperimental.beginFrame', { screenshot: { format: 'png' } });
      return 'screenshot bytes(base64)=' + (r.screenshotData || '').length;
    }));
    await check(rows, build, 'Playwright page.screenshot() with --enable-begin-frame-control', () => withPage(launch, FLAGS, async page => {
      await page.goto(L.BASE + '/static.html');
      const s = await Promise.race([page.screenshot(), new Promise((_, j) => setTimeout(() => j(new Error('page.screenshot() did not return in 10s')), 10000))]);
      return 'bytes=' + s.length;
    }));
    await check(rows, build, 'Playwright page.screenshot() with --deterministic-mode only', () => withPage(launch, ['--deterministic-mode'], async page => {
      await page.goto(L.BASE + '/static.html');
      const s = await Promise.race([page.screenshot(), new Promise((_, j) => setTimeout(() => j(new Error('page.screenshot() did not return in 10s')), 10000))]);
      return 'bytes=' + s.length;
    }));
    await check(rows, build, '--js-flags=--random-seed=42 (same Math.random in two launches)', async () => {
      const vals = [];
      for (let i = 0; i < 2; i++) vals.push(await withPage(launch, ['--js-flags=--random-seed=42'], async page => { await page.goto('about:blank'); return page.evaluate(() => Math.random()); }));
      if (vals[0] !== vals[1]) throw new Error('different values: ' + vals.join(' vs '));
      return 'both launches: ' + vals[0];
    });
    await check(rows, build, '--js-flags=--random-seed=42 also fixes crypto.getRandomValues', async () => {
      const vals = [];
      for (let i = 0; i < 2; i++) vals.push(await withPage(launch, ['--js-flags=--random-seed=42'], async page => { await page.goto('about:blank'); return page.evaluate(() => Array.from(crypto.getRandomValues(new Uint8Array(4))).join(',')); }));
      if (vals[0] !== vals[1]) throw new Error('different values: ' + vals.join(' vs '));
      return 'both launches: ' + vals[0];
    });
    await check(rows, build, 'launch with --deterministic-mode', () => withPage(launch, ['--deterministic-mode'], async page => { await page.goto(L.BASE + '/static.html'); return 'page loaded, title=' + await page.title(); }));
  }
  fs.writeFileSync(arg('out', 'controls.json'), JSON.stringify({ playwright: require('playwright/package.json').version, builds: versions, rows }, null, 2) + '\n');
  for (const r of rows) console.log((r.works ? 'WORKS ' : 'FAILS ') + r.build + ' | ' + r.control + ' | ' + r.detail);
})();
