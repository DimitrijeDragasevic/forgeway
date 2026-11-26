// Usage (on the host or in the VM; needs only node, no browser): node test/run-one.js
// Proves the driver (harness/lib.js runOne) against a stand-in browser and CDP session that keep a virtual clock and
// log every command: each variant sends the frameTimeTicks its definition gives (and the record passes checks.js's
// anchor check); every variant sends the same schedule of budgets and frames, with no frame before the navigation's
// budgets are spent; the commit is taken from the navigation's own loader, and a commit-variant run without it fails
// before any frame while the other variants still run; the session is read from the launched process; a page that did
// not load fails the run; the browser and its server are closed whatever the outcome. Exits 1 at the first failed case.
const assert = require('assert'), fs = require('fs'), os = require('os'), path = require('path'), { EventEmitter } = require('events');
const L = require('../harness/lib');
const K = require('../harness/checks');
const TMP = fs.mkdtempSync(path.join(os.tmpdir(), 'ba-run-one-'));
process.on('exit', () => fs.rmSync(TMP, { recursive: true, force: true }));
let passed = 0;
const pass = msg => { passed++; console.log('ok:', msg); };

// the stand-in's virtual-time base, and the commit's offset from it (ms)
const BASE = 6000, COMMIT_AT = 500;
// The lifecycle events the stand-in emits after Page.navigate, in this order, each at a timestamp of its own (seconds,
// as CDP gives them; all exact in binary, so the tests compare milliseconds exactly). Only the second commit is the
// navigation's own (main frame F1, loader L1); an anchor taken from any other event gives a different commitMs.
const LIFECYCLE = [
  { frameId: 'F1', loaderId: 'L-earlier', name: 'commit', timestamp: 6.25 }, // an earlier loader of the main frame
  { frameId: 'F2', loaderId: 'L1', name: 'commit', timestamp: 6.375 }, // a subframe
  { frameId: 'F1', loaderId: 'L1', name: 'commit', timestamp: (BASE + COMMIT_AT) / 1000, own: true },
  { frameId: 'F1', loaderId: 'L1', name: 'DOMContentLoaded', timestamp: 6.75 },
  { frameId: 'F1', loaderId: 'L1', name: 'load', timestamp: 7 },
];
// A stand-in for launchServer, connect and the /proc session, with options:
//   commit: 'own' (every event of LIFECYCLE), 'other' (all but the navigation's own commit)
//   title: the title the page reports; ready: its readyState; pid: the launched process's id
//   version: the version the connected browser reports, by default one naming the launched process, so a test can
//   tell that a recorded version came from the browser of that launch
function standIn({ commit = 'own', title = null, ready = 'complete', pid = 77, version } = {}) {
  const log = [], closed = { browser: false, server: false };
  let vt = 0;
  const cdp = new EventEmitter();
  cdp.send = async (method, params = {}) => {
    log.push({ method, params: JSON.parse(JSON.stringify(params)), at: vt });
    if (method === 'Emulation.setVirtualTimePolicy') {
      if (params.policy === 'pause') return { virtualTimeTicksBase: BASE };
      setImmediate(() => { vt += params.budget; cdp.emit('Emulation.virtualTimeBudgetExpired', {}); });
      return {};
    }
    if (method === 'Page.navigate') {
      setImmediate(() => {
        for (const { own, ...e } of LIFECYCLE) if (commit === 'own' || !own) cdp.emit('Page.lifecycleEvent', e);
      });
      return { frameId: 'F1', loaderId: 'L1' };
    }
    if (method === 'HeadlessExperimental.beginFrame') return { hasDamage: true, ...(params.screenshot ? { screenshotData: Buffer.from(`png at ${vt}`).toString('base64') } : {}) };
    return {};
  };
  let pageTitle = title;
  const page = {
    evaluate: async fn => (String(fn).includes('readyState') ? ready : { timeline: vt, now: vt, animations: [] }),
    title: async () => pageTitle, content: async () => '<html>page</html>',
  };
  const deps = {
    launchServer: async () => ({ process: () => ({ pid }), wsEndpoint: () => 'ws://stand-in', close: async () => { closed.server = true; } }),
    connect: async () => ({
      version: () => (version === undefined ? `stand-in browser of process ${pid}` : version),
      newContext: async ctx => { log.push({ method: 'newContext', params: ctx }); return { newPage: async () => page, newCDPSession: async () => cdp }; },
      close: async () => { closed.browser = true; },
    }),
    session: p => ({ boot: 'b', pid: p, start: '1', key: `b:${p}:1` }),
  };
  return { deps, log, closed, setTitle: t => { pageTitle = t; } };
}
async function run(page, variant, opts = {}) {
  const s = standIn(opts);
  if (opts.title === undefined || opts.title === null) s.setTitle(L.PAGES[page].title);
  const rec = await L.runOne({ page, variant, run: 0, outRoot: path.join(TMP, `${page}-${variant}-${passed}`) }, s.deps);
  return { rec, ...s };
}
const frames = log => log.filter(c => c.method === 'HeadlessExperimental.beginFrame');
const budgets = log => log.filter(c => c.method === 'Emulation.setVirtualTimePolicy' && c.params.budget);
// the schedule with frameTimeTicks taken out: what every variant must share
const schedule = log => log.map(c => { const p = { ...c.params }; delete p.frameTimeTicks; return `${c.method} ${JSON.stringify(p)} @${c.at}`; });

(async () => {
  const navBudgets = L.NAV_VT_MS / L.FRAME_MS, n = L.SETTLE_FRAMES + 1;
  const runs = {};
  for (const v of L.VARIANT_KEYS) runs[v] = await run('keyframes', v);

  // each variant sends what its definition gives
  for (const v of L.VARIANT_KEYS) {
    const { rec, log } = runs[v];
    assert.ok(!rec.error, `${v}: ${rec.error}`);
    const sent = frames(log).map(c => c.params.frameTimeTicks);
    const want = Array.from({ length: n }, (_, i) => (v === 'commit' ? BASE + COMMIT_AT + (i + 1) * 16 : v === 'base' ? BASE + 1024 + (i + 1) * 16 : undefined));
    assert.deepStrictEqual(sent, want, `${v}: frameTimeTicks sent`);
    assert.deepStrictEqual(rec.frames.map(f => f.ticks), want.map(x => (x === undefined ? null : x)), `${v}: frameTimeTicks recorded`);
    if (v === 'unstepped') assert.ok(frames(log).every(c => !('frameTimeTicks' in c.params)), 'unstepped: no frameTimeTicks key at all');
    assert.strictEqual(K.anchorProblem(rec), null, `${v}: the record passes the anchor check`);
  }
  pass('unstepped sends no frameTimeTicks; commit sends commit + k × 16; base sends base + 1024 + k × 16; each record passes the anchor check');
  // base's frame k is issued at the virtual time it names: base + 1024 + k × 16
  assert.deepStrictEqual(frames(runs.base.log).map(c => BASE + c.at), frames(runs.base.log).map(c => c.params.frameTimeTicks));
  pass('a base-variant frame names the virtual time at which it is issued');

  // the same schedule in every variant, and no frame during navigation
  assert.deepStrictEqual(schedule(runs.commit.log), schedule(runs.unstepped.log));
  assert.deepStrictEqual(schedule(runs.base.log), schedule(runs.unstepped.log));
  pass('every variant sends the same budgets and frames at the same virtual times; only frameTimeTicks differ');
  { const log = runs.commit.log, firstFrame = log.indexOf(frames(log)[0]);
    assert.strictEqual(budgets(log.slice(0, firstFrame)).length, navBudgets + 1);
    assert.strictEqual(budgets(log).length, navBudgets + n);
    assert.ok(budgets(log).every(c => c.params.budget === 16 && c.params.policy === 'pauseIfNetworkFetchesPending'));
    assert.ok(frames(log).every((c, i) => c.params.interval === 16 && !!c.params.screenshot === (i === n - 1)));
    assert.strictEqual(log.findIndex(c => c.method === 'Page.navigate') < firstFrame, true);
    pass(`no frame before the navigation's ${navBudgets} budgets; then one 16 ms budget before each of ${n} frames, the last with the screenshot`); }
  assert.deepStrictEqual(log0(runs.commit.log), { policy: 'pause', initialVirtualTime: L.FIXED_EPOCH_MS / 1000 });
  assert.deepStrictEqual(runs.commit.log.find(c => c.method === 'newContext').params, L.CONTEXT);
  pass('virtual time starts paused at the fixed epoch, in the fixed browser context');

  // the commit is the navigation's own: every other event has a timestamp of its own, so an anchor taken from load,
  // from DOMContentLoaded, from the earlier loader's commit or from the subframe's gives another commitMs
  assert.strictEqual(new Set(LIFECYCLE.map(e => e.timestamp)).size, LIFECYCLE.length);
  assert.strictEqual(runs.commit.rec.commitMs, BASE + COMMIT_AT);
  for (const e of LIFECYCLE.filter(x => !x.own)) assert.notStrictEqual(runs.commit.rec.commitMs, e.timestamp * 1000, `anchored to ${e.frameId} ${e.loaderId} ${e.name}`);
  assert.deepStrictEqual(runs.commit.rec.lifecycle, [{ name: 'commit', ms: 6500 }, { name: 'DOMContentLoaded', ms: 6750 }, { name: 'load', ms: 7000 }]);
  pass("the commit and lifecycle are taken from the navigation's own loader and main frame, not from load, an earlier loader or a subframe");
  { const { rec, log, closed } = await run('keyframes', 'commit', { commit: 'other' });
    assert.match(rec.error, /no Page.lifecycleEvent "commit" for the navigation's loader; seen: DOMContentLoaded, load/);
    assert.strictEqual(frames(log).length, 0);
    assert.ok(!rec.shot && !rec.dom);
    assert.ok(closed.browser && closed.server);
    pass('a commit-variant run without the navigation\'s commit fails before any frame, naming the events seen, and closes the browser'); }
  for (const v of ['unstepped', 'base']) {
    const { rec } = await run('keyframes', v, { commit: 'other' });
    assert.ok(!rec.error, rec.error); assert.strictEqual(rec.commitMs, null); assert.strictEqual(K.anchorProblem(rec), null);
  }
  pass('without the commit, the unstepped and base variants still run');

  // the session, the outputs, the failures
  { const { rec, closed } = await run('still', 'base', { pid: 4321 });
    assert.strictEqual(rec.session.key, 'b:4321:1');
    assert.strictEqual(rec.browser, 'stand-in browser of process 4321');
    assert.ok(closed.browser && closed.server);
    const dir = path.join(TMP, `still-base-${passed}`, 'still-base', '000');
    assert.strictEqual(L.sha(fs.readFileSync(path.join(dir, 'shot.png'))), rec.shot);
    assert.strictEqual(L.sha(fs.readFileSync(path.join(dir, 'dom.html'))), rec.dom);
    pass('the session and the browser version are read from the launched process; the screenshot and page are saved with the hashes recorded; browser and server closed'); }
  { const { rec, log, closed } = await run('keyframes', 'base', { title: 'Not found' });
    assert.match(rec.error, /page did not load: title "Not found", expected "keyframes"/);
    assert.strictEqual(frames(log).length, 0); assert.ok(closed.browser && closed.server);
    pass('a page with the wrong title fails the run before any frame'); }
  { const { rec, log, closed } = await run('keyframes', 'commit', { version: '' });
    assert.match(rec.error, /the browser did not report its version/);
    assert.strictEqual(log.filter(c => c.method === 'Page.navigate').length, 0); assert.ok(closed.browser && closed.server);
    pass('a browser that reports no version fails the run before the navigation, and is closed'); }
  { const { rec } = await run('keyframes', 'base', { ready: 'loading' });
    assert.match(rec.error, /page not loaded after 1024 ms of virtual time: readyState loading/);
    pass('a page not loaded after the navigation budgets fails the run'); }

  console.log(`run-one tests: ${passed} passed`);
})().catch(e => { console.error(e); process.exit(1); });

function log0(log) { return log.find(c => c.method === 'Emulation.setVirtualTimePolicy').params; }
