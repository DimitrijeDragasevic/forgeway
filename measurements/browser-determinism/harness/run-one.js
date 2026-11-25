// One run of one cell (cells.js): a fresh browser process and a fresh context, the page driven by its mode, the four
// signals hashed. Raw artefacts go under outRoot/<page>-<mode>-<rec>/<run>/. Returns the hashes, or the error of a
// failed run with its kind: the ordered replay's own kind when the replay failed (lib.js, orderedReplay: 'stall',
// 'unrecorded', 'fulfil'), 'error' for any other failure (launch, load, a flow check, a wait, a missing recording).
const fs = require('fs'), path = require('path'), crypto = require('crypto');
const L = require('./lib');
const sha = b => crypto.createHash('sha256').update(b).digest('hex');

async function runOne({ page: pageName, mode: modeName, rec, class: recClass, run, outRoot, harFile }) {
  const P = L.PAGES[pageName], M = L.MODES[modeName];
  const dir = path.join(outRoot, `${pageName}-${modeName}-${rec}`, String(run).padStart(3, '0'));
  fs.mkdirSync(dir, { recursive: true });
  const id = { page: pageName, mode: modeName, rec, class: recClass, run };
  const requests = [], consoleLines = [];
  let browser = null, time = null, replay = null, requestFailures = [];
  try {
    browser = await L.chromium.launch(L.launchOptions(M.build, L.modeArgs(M)));
    const ctx = await browser.newContext(L.CONTEXT);
    if (M.inject) await ctx.addInitScript(L.INJECT);
    const page = await ctx.newPage();
    // whether Chromium's favicon request appears here is shown by a row of controls.json
    page.on('request', r => requests.push(`${r.method()} ${r.url()}`));
    page.on('requestfailed', r => { const f = `FAILED ${r.method()} ${r.url()} ${r.failure() && r.failure().errorText}`; requests.push(f); requestFailures.push(f); });
    page.on('console', m => consoleLines.push(`${m.type()}: ${m.text()}`));
    page.on('pageerror', e => consoleLines.push(`pageerror: ${e.message}`));
    if (M.replay === 'har') await page.routeFromHAR(harFile, { url: /127\.0\.0\.1/, notFound: 'abort' });
    if (M.replay === 'ordered') { replay = L.orderedReplay(harFile, { total: !!M.total }); await page.route(/127\.0\.0\.1/, replay.handler); }

    if (M.vt) {
      const cdp = await ctx.newCDPSession(page);
      const r = await cdp.send('Emulation.setVirtualTimePolicy', { policy: 'pause', initialVirtualTime: L.FIXED_EPOCH_MS / 1000 });
      time = L.vtDriver(page, cdp, r.virtualTimeTicksBase, !!M.frames);
    } else if (M.frames) time = L.frameDriver(page, await ctx.newCDPSession(page));
    else if (M.clock) {
      // one pauseAt call: install() followed by pauseAt() adds the host's real time between the two calls to the
      // page's performance.now() (see controls.json and the README)
      await page.clock.pauseAt(L.FIXED_EPOCH_MS);
      time = L.clockDriver(page);
    } else time = L.realDriver(page);

    await time.nav(L.BASE + P.path);
    if (P.flow) await P.flow(page, time, L.forceClicks(M));
    if (P.ready) await time.after(P.ready, L.READY_VT_MS);
    await time.adv(P.settle);

    // a page that did not load (error page, blank page) must fail the run, never count as an outcome
    const title = await page.title();
    if (title !== P.title) throw new Error(`page did not load: title ${JSON.stringify(title)}, expected ${JSON.stringify(P.title)}`);
    if (!(await page.evaluate(() => document.body && document.body.innerText.trim().length > 0))) throw new Error('page did not load: empty body');
    const { shot, dom } = await time.capture();
    // in a replay mode every request must be answered from the recording
    if (replay && replay.failure()) throw new Error(replay.failure());
    if (M.replay && requestFailures.length) throw new Error('replay: request failed: ' + requestFailures[0]);
    fs.writeFileSync(path.join(dir, 'shot.png'), shot);
    fs.writeFileSync(path.join(dir, 'dom.html'), dom);
    fs.writeFileSync(path.join(dir, 'requests.txt'), requests.join('\n') + '\n');
    fs.writeFileSync(path.join(dir, 'console.txt'), consoleLines.join('\n') + '\n');
    return { ...id, shot: sha(shot), dom: sha(dom), requests: sha(requests.join('\n')), console: sha(consoleLines.join('\n')) };
  } catch (e) {
    const reason = (replay && replay.failure()) || String(e.message).split('\n')[0];
    fs.writeFileSync(path.join(dir, 'error.txt'), reason + '\n' + String(e.stack || e) + '\n');
    return { ...id, error: reason, errorKind: (replay && replay.failureKind()) || 'error' };
  } finally {
    if (replay) replay.stop();
    if (time) await time.stop();
    if (browser) await browser.close().catch(() => {});
  }
}
module.exports = { runOne };
