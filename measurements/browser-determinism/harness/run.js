// Usage: node harness/run.js --pages a,b --modes 1,2 --runs N --out DIR [--conc 2] [--har DIR]
// Each run is a fresh browser process + fresh context. Raw artefacts are written under DIR/<page>-<mode>/<run>/
// and one JSON line per run (hashes) is appended to DIR/runs.jsonl. Nothing is masked or normalised.
const fs = require('fs'), path = require('path'), crypto = require('crypto');
const L = require('./lib');

const arg = (k, d) => { const i = process.argv.indexOf('--' + k); return i > 0 ? process.argv[i + 1] : d; };
const sha = b => crypto.createHash('sha256').update(b).digest('hex');

async function runOne(pageName, modeName, run, outRoot, harDir) {
  const P = L.PAGES[pageName], M = L.MODES[modeName];
  const dir = path.join(outRoot, `${pageName}-${modeName}`, String(run).padStart(3, '0'));
  fs.mkdirSync(dir, { recursive: true });
  const args = [...(M.flags || [])];
  if (M.v8seed) args.push('--js-flags=--random-seed=42');
  const launch = M.build === 'shell' ? { executablePath: L.browserPaths().shell, args } : { channel: 'chromium', args };
  const browser = await L.chromium.launch(launch);
  const requests = [], consoleLines = [];
  try {
    const ctx = await browser.newContext({ viewport: L.VIEWPORT, deviceScaleFactor: 1 });
    if (M.inject) await ctx.addInitScript(L.INJECT);
    const page = await ctx.newPage();
    page.on('request', r => requests.push(`${r.method()} ${r.url()}`));
    page.on('requestfailed', r => requests.push(`FAILED ${r.method()} ${r.url()} ${r.failure() && r.failure().errorText}`));
    page.on('console', m => consoleLines.push(`${m.type()}: ${m.text()}`));
    page.on('pageerror', e => consoleLines.push(`pageerror: ${e.message}`));
    if (M.har) await page.routeFromHAR(path.join(harDir, `${pageName}.har`), { url: /127\.0\.0\.1/, notFound: 'abort' });

    let time, cdp;
    if (M.vt) {
      cdp = await ctx.newCDPSession(page);
      const r = await cdp.send('Emulation.setVirtualTimePolicy', { policy: 'pause', initialVirtualTime: L.FIXED_EPOCH_MS / 1000 });
      time = L.vtDriver(page, cdp, r.virtualTimeTicksBase);
    } else if (M.clock) {
      await page.clock.install({ time: L.FIXED_EPOCH_MS });
      await page.clock.pauseAt(L.FIXED_EPOCH_MS + 100);
      time = L.clockDriver(page);
    } else time = L.realDriver(page);

    const url = L.BASE + P.path;
    if (M.vt) {
      // Virtual time stands still unless a budget is granted, so keep granting one frame at a time until the
      // page has fired its load event (a single fixed grant sometimes ran out before load, and load never came).
      let isLoaded = false;
      page.once('load', () => { isLoaded = true; });
      await cdp.send('Page.navigate', { url });
      for (let i = 0; i < 500 && !isLoaded; i++) await time.adv(L.FRAME_MS);
      if (!isLoaded) throw new Error('page did not load: no load event after 500 virtual frames');
    } else await page.goto(url, { waitUntil: 'load', timeout: 20000 });

    if (P.flow) await P.flow(page, () => time.adv(50));
    if (P.ready) await time.until(P.ready);
    await time.adv(P.settle);

    // a page that did not load (error page, blank page) must fail the run, never count as an identical result
    const title = await page.title();
    if (title !== P.title) throw new Error(`page did not load: title ${JSON.stringify(title)}, expected ${JSON.stringify(P.title)}`);
    if (!(await page.evaluate(() => document.body && document.body.innerText.trim().length > 0))) throw new Error('page did not load: empty body');
    const shot = await time.capture();
    const dom = await page.content();
    fs.writeFileSync(path.join(dir, 'shot.png'), shot);
    fs.writeFileSync(path.join(dir, 'dom.html'), dom);
    fs.writeFileSync(path.join(dir, 'requests.txt'), requests.join('\n') + '\n');
    fs.writeFileSync(path.join(dir, 'console.txt'), consoleLines.join('\n') + '\n');
    return { page: pageName, mode: modeName, run, shot: sha(shot), dom: sha(dom), requests: sha(requests.join('\n')), console: sha(consoleLines.join('\n')) };
  } catch (e) {
    fs.writeFileSync(path.join(dir, 'error.txt'), String(e.stack || e) + '\n');
    return { page: pageName, mode: modeName, run, error: String(e.message).split('\n')[0] };
  } finally { await browser.close().catch(() => {}); }
}

(async () => {
  const pages = arg('pages', Object.keys(L.PAGES).join(',')).split(',');
  const modes = arg('modes', '1,2,3,4').split(',');
  const runs = +arg('runs', 5), conc = +arg('conc', 2);
  const out = path.resolve(arg('out', 'out')), har = path.resolve(arg('har', 'har'));
  fs.mkdirSync(out, { recursive: true });
  const jobs = [];
  // interleave modes and pages so that load from other work hits every combination alike
  for (let r = 0; r < runs; r++) for (const p of pages) for (const m of modes) jobs.push([p, m, r]);
  const log = fs.createWriteStream(path.join(out, 'runs.jsonl'), { flags: 'a' });
  let next = 0, done = 0; const t0 = Date.now();
  async function worker() {
    while (next < jobs.length) {
      const [p, m, r] = jobs[next++];
      const res = await runOne(p, m, r, out, har);
      log.write(JSON.stringify(res) + '\n');
      if (++done % 20 === 0 || done === jobs.length) console.log(`${done}/${jobs.length} ${Math.round((Date.now() - t0) / 1000)}s`);
    }
  }
  await Promise.all(Array.from({ length: conc }, worker));
  log.end();
})();
