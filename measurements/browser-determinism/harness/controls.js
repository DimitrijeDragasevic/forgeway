// Usage: HAR_DIR=DIR node harness/controls.js --out FILE [--gap-runs N] [--stall-runs N] [--vt-visits N]
// Tries each control in each build, one flag at a time where flags are involved, and records what happened:
// "result" is the observed value or the exact error. Writes JSON; the README's controls section is read from it.
// HAR_DIR holds the run's recordings (record-har.js): <page>/r1.har and recordings.json.
// Series rows: the ordered replay's release gap on slow (gapSeries; --gap-runs runs per gap, build and recording, on
// the run's own r1 and on the made-up recording of made-up.js); on app, made-up recorded orders that no live visit
// decides, --stall-runs runs each: the image answered third in one total order and in the separate orders, and an XHR
// answered before a later script, in real time and under virtual time; and --vt-visits recordings of app made under
// virtual time, each replayed in modes 4v, 4 and 5.
const fs = require('fs'), os = require('os'), path = require('path');
const L = require('./lib');
const MU = require('./made-up');
const { recordVisit } = require('./record-har');
const { classOf, featuresOf } = require('./recordings');
const { series } = require('./consume');
const arg = (k, d) => { const i = process.argv.indexOf('--' + k); return i > 0 ? process.argv[i + 1] : d; };
const BUILDS = { 'chromium (full, new headless)': 'full', 'chrome-headless-shell': 'shell' };
const HAR_DIR = process.env.HAR_DIR || 'har';
const r1 = page => path.join(HAR_DIR, page, 'r1.har');
const err = e => String(e.message || e).split('\n')[0];
const sleep = ms => new Promise(r => setTimeout(r, ms));
const within = (p, ms, what) => Promise.race([p, new Promise((_, j) => setTimeout(() => j(new Error(`${what} did not return in ${ms / 1000} s`)), ms))]);
const FLAG_SETS = [[], ['--enable-begin-frame-control'], ['--run-all-compositor-stages-before-draw'],
  ['--enable-begin-frame-control', '--run-all-compositor-stages-before-draw'], ['--deterministic-mode']];
const flagName = f => (f.length ? f.join(' ') : 'no flags');
const GAPS_MS = [0, 1, 2, 5, 10, 20];
const GAP_RUNS = +arg('gap-runs', 200), STALL_RUNS = +arg('stall-runs', 10), VT_VISITS = +arg('vt-visits', 5);
const APP_RUN_LIMIT_MS = 90000; // one whole app run (load, flow, settle) in the series rows below
const TMP = fs.mkdtempSync(path.join(os.tmpdir(), 'controls-'));
const writeHar = (name, har) => { const f = path.join(TMP, name + '.har'); fs.writeFileSync(f, JSON.stringify(har)); return f; };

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
// One app run on the shell build under the ordered replay of harFile, driven as mode modeKey drives it (2os: real
// time; 4v: virtual time; 4: virtual time with frame control; 5: 4 with injected random sources). Returns { text, kind }:
// text 'no stall', the replay's failure, or 'other error: ...'; kind null, the replay's failure kind (lib.js,
// orderedReplay: 'stall' is the replay's own stall), or 'other'.
async function appTry(harFile, modeKey, total = false) {
  const M = L.MODES[modeKey];
  return within(withPage(M.build, L.modeArgs(M), async (page, ctx) => {
    if (M.inject) await page.addInitScript(L.INJECT);
    const rp = L.orderedReplay(harFile, { total });
    await page.route(/127\.0\.0\.1/, rp.handler);
    let t;
    if (M.vt) { const { cdp, ticksBase } = await pausedVT(page, ctx); t = L.vtDriver(page, cdp, ticksBase, !!M.frames); }
    else t = L.realDriver(page);
    try { await t.nav(L.BASE + L.PAGES.app.path); await L.PAGES.app.flow(page, t, L.forceClicks(M)); await t.adv(L.PAGES.app.settle); }
    catch (e) { if (!rp.failure()) return { text: 'other error: ' + err(e), kind: 'other' }; }
    finally { rp.stop(); }
    return rp.failure() ? { text: rp.failure(), kind: rp.failureKind() } : { text: 'no stall', kind: null };
  }), APP_RUN_LIMIT_MS, 'app run').catch(e => ({ text: 'other error: ' + err(e), kind: 'other' }));
}
// n app runs: how many ended in the replay's own stall (its bounded wait), and each distinct outcome with its count
async function appSeries(harFile, modeKey, total, n) {
  const outcomes = new Map(); let stalled = 0;
  for (let i = 0; i < n; i++) { const o = await appTry(harFile, modeKey, total); if (o.kind === 'stall') stalled++; outcomes.set(o.text, (outcomes.get(o.text) || 0) + 1); }
  return `stalled ${stalled} of ${n}; ` + [...outcomes].map(([o, c]) => `${c} x ${o}`).join('; ');
}

(async () => {
  const rows = [], versions = {}, gapSeries = [];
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
      await page.routeFromHAR(r1('static'), { url: /127\.0\.0\.1/, notFound: 'abort' });
      await page.goto(L.BASE + '/static.html'); return page.title();
    }));
    await row(build, 'ordered replay: static page title, replay failure', () => withPage(b, [], async page => {
      const rp = L.orderedReplay(r1('static')); await page.route(/127\.0\.0\.1/, rp.handler);
      await page.goto(L.BASE + '/static.html'); const t = await page.title(); rp.stop(); return t + ', ' + (rp.failure() || 'none');
    }));
    await row(build, 'favicon under routeFromHAR: server hits / in request event / seen by page.route', async () => {
      const count = async () => +(await (await fetch(L.BASE + '/__favicons')).text());
      const before = await count(); let seen = 0, routed = 0;
      await withPage(b, [], async page => {
        page.on('request', r => { if (r.url().includes('favicon')) seen++; });
        await page.route(/favicon/, route => { routed++; return route.fallback(); });
        await page.routeFromHAR(r1('static'), { url: /127\.0\.0\.1/, notFound: 'abort' });
        await page.goto(L.BASE + '/static.html'); await page.waitForTimeout(1000);
      });
      return `${(await count()) - before} / ${seen} / ${routed}`;
    });

    // --- release gap of the ordered replay: does the page consume answers in the order they are released? Gap 0 is
    // one answer at a time with no wait after the fulfil. On the run's own recording of slow and on the made-up one,
    // in which all eight first answers are ready at once (the harder case).
    for (const [recording, harFile] of [['r1', r1('slow')], ['made-up', writeHar('slow-made-up', MU.slowReverse())]]) for (const gapMs of GAPS_MS) {
      await row(build, `ordered replay on slow, ${recording} recording, release gap ${gapMs} ms, ${GAP_RUNS} runs: consumed in release order / released in recorded order / distinct console orders / largest group / failed`, async () => {
        const g = { recording, ...(await series(b, harFile, gapMs, GAP_RUNS, 2)) };
        gapSeries.push(g);
        return `${g.consumedInReleaseOrder} / ${g.releasedInRecordedOrder} / ${g.distinctConsoleOrders} / ${g.largestGroup} / ${g.failed}` + (g.failures.length ? ' (' + g.failures.join('; ') + ')' : '');
      });
    }

    // --- app under made-up recorded orders (made-up.js), so that these rows read the same whatever order the run's
    // own visits recorded; each row states how often the order occurred in the recorded live series (recordings.json)
    if (b === 'shell') {
      const liveApp = JSON.parse(fs.readFileSync(r1('app'), 'utf8'));
      const series_ = JSON.parse(fs.readFileSync(path.join(HAR_DIR, 'recordings.json'), 'utf8')), rec = series_.pages.app;
      const paths = o => o.order.map(x => x.split(' ')[1]);
      const live = pred => `${rec.orders.filter(pred).reduce((n, o) => n + o.count, 0)} of ${series_.visits} visits`;
      const exactly = name => live(o => JSON.stringify(paths(o)) === JSON.stringify(MU.APP_ORDERS[name].map(p => '/app/' + p)));
      const imageThird = writeHar('app-image-third', MU.appInOrder(liveApp, 'image-third'));
      const image = MU.APP_ORDERS['image-third'][2];
      if (!image.endsWith('bg.png')) throw new Error('made-up order image-third does not answer bg.png third');
      const freqImage = `in the recorded live series (har/recordings.json) bg.png was answered third in ${live(o => paths(o)[2] === '/app/' + image)}, and the whole order occurred in ${exactly('image-third')}`;
      for (const [total, mode] of [[true, 'one total order (mode 2ot\'s replay)'], [false, 'the separate orders (mode 4\'s replay)']])
        await row(build, `app, made-up order with bg.png answered third of ${MU.APP_ORDERS['image-third'].length} (${freqImage}), ${mode}, virtual time with frame control, ${STALL_RUNS} runs: runs stalled, and each outcome`,
          () => appSeries(imageThird, '4', total, STALL_RUNS));
      const xhr = writeHar('app-xhr-before-script', MU.appInOrder(liveApp, 'xhr-before-script'));
      const freqX = `in the recorded live series (har/recordings.json) a fetch or XHR answer came before a script answer (class X or R+X) in ${live(o => o.class === 'X' || o.class === 'R+X')}, and the whole order occurred in ${exactly('xhr-before-script')}`;
      for (const m of ['2os', '4v', '4'])
        await row(build, `app, made-up order with learn.json (an XHR made by base.js) answered right after base.js and before the seven later scripts (${freqX}), mode ${m}'s replay and time, ${STALL_RUNS} runs: runs stalled, and each outcome`,
          () => appSeries(xhr, m, false, STALL_RUNS));
      const VT_TRIES = 3, VT_MODES = ['4v', '4', '5'];
      await row(build, `app recorded under virtual time without frame control (mode 4v's time, shell build), ${VT_VISITS} visits: per recording, its class and, replayed ${VT_TRIES} runs in each of modes ${VT_MODES.join(', ')}, the runs that stalled; then each outcome`, async () => {
        const recs = [], outcomes = new Map();
        for (let v = 0; v < VT_VISITS; v++) {
          const f = path.join(TMP, `app-vt-${v}.har`);
          const cls = classOf(featuresOf(await within(recordVisit('app', f, { build: 'shell', vt: true }), APP_RUN_LIMIT_MS, 'recording')));
          const stalled = [];
          for (const m of VT_MODES) {
            let k = 0;
            for (let i = 0; i < VT_TRIES; i++) { const o = await appTry(f, m); if (o.kind === 'stall') k++; outcomes.set(o.text, (outcomes.get(o.text) || 0) + 1); }
            stalled.push(`${m} ${k} of ${VT_TRIES}`);
          }
          recs.push(`visit ${v} class ${cls}: stalled ${stalled.join(', ')}`);
        }
        return recs.join('; ') + '; outcomes: ' + [...outcomes].map(([o, c]) => `${c} x ${o}`).join('; ');
      });
    }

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
  fs.writeFileSync(arg('out', 'controls.json'), JSON.stringify({ playwright: require('playwright/package.json').version, builds: versions, gapSeries, rows }, null, 2) + '\n');
  fs.rmSync(TMP, { recursive: true, force: true });
})().catch(e => { console.error(e); process.exit(1); });
