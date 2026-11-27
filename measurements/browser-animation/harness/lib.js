// Shared definitions: pages, variants, the frame schedule, and one run of one page in a fresh browser process.
const fs = require('fs'), path = require('path'), crypto = require('crypto');

const BASE = process.env.BASE || 'http://127.0.0.1:8765';
const CONTEXT = { viewport: { width: 800, height: 600 }, deviceScaleFactor: 1, timezoneId: 'UTC', locale: 'en-US' };
const FIXED_EPOCH_MS = Date.UTC(2026, 0, 1, 12, 0, 0); // the page's "now" when virtual time starts
const FRAME_MS = 16;        // virtual time per budget, and the step between two frames
const NAV_VT_MS = 1024;     // virtual time granted for navigation and load, in FRAME_MS budgets, with no frame issued
const SETTLE_FRAMES = 40;   // frames issued after load before the capture frame (640 virtual ms)
const FULL_RUNS = 100;      // runs per page and variant in a full run
const QUICK_RUNS = 5;       // the same in a quick run
const FAIL_SHARE = 0.05;    // a cell with more failed runs than max(1, this share of its runs) fails the checks
const LAUNCH_ARGS = ['--deterministic-mode'];
const BUDGET_WAIT_MS = 20000; // real-time limit for one budget to expire

// The variants differ in one thing only: the frameTimeTicks that HeadlessExperimental.beginFrame is given. Every
// variant runs the same schedule of budgets and frames (runOne). Frame k (1..SETTLE_FRAMES+1) is issued after the
// k-th budget that follows the navigation's NAV_VT_MS; the last one carries the screenshot.
//   anchor(rec): the time in ms (TimeTicks, as beginFrame takes it) that frame k is stepped from: frame k gets
//   anchor + k * FRAME_MS. null: no frameTimeTicks, Chromium takes the frame time from its own clock.
const VARIANT_LIST = [
  ['unstepped', { anchor: null,
    adds: 'beginFrame without frameTimeTicks: Chromium takes each frame\'s time from its own clock (the control)' }],
  ['init', { anchor: rec => rec.initMs, needsInit: true,
    adds: 'frameTimeTicks stepped from the navigation\'s first lifecycle event: frame k at init + k × 16 ms, where init is the timestamp of the Page.lifecycleEvent "init" of the navigation (this build emits no "commit" event)' }],
  ['base', { anchor: rec => rec.baseMs + NAV_VT_MS,
    adds: 'frameTimeTicks stepped from the virtual-time base: frame k at base + 1024 + k × 16 ms, the virtual time at which it is issued (the anchor slice browser-determinism uses)' }],
];
const VARIANTS = Object.fromEntries(VARIANT_LIST), VARIANT_KEYS = VARIANT_LIST.map(([k]) => k);

// animated: whether the page is built to animate; the still page is the control for the screenshot method.
const PAGES = {
  keyframes: { path: '/keyframes.html', title: 'keyframes', animated: true },
  still: { path: '/still.html', title: 'still', animated: false },
};
const PAGE_KEYS = Object.keys(PAGES);

const sha = b => crypto.createHash('sha256').update(b).digest('hex');

// The identity of a browser process: the VM's boot id, the process id and its start time in clock ticks after boot
// (field 22 of /proc/<pid>/stat). A pid can be reused; with its start time and the boot it names one process.
function parseStatStart(stat) {
  // the command name (field 2) is in parentheses and may hold spaces and ')': the fields after it follow the last ')'
  const rest = stat.slice(stat.lastIndexOf(')') + 2).trim().split(/\s+/);
  const start = rest[22 - 3];
  if (!/^\d+$/.test(start || '')) throw new Error('no start time in /proc stat: ' + JSON.stringify(stat.slice(0, 80)));
  return start;
}
function procSession(pid, proc = '/proc') {
  if (!Number.isInteger(pid) || pid <= 0) throw new Error('browser process id not known: ' + pid);
  const boot = fs.readFileSync(path.join(proc, 'sys/kernel/random/boot_id'), 'utf8').trim();
  const start = parseStatStart(fs.readFileSync(path.join(proc, String(pid), 'stat'), 'utf8'));
  return { boot, pid, start, key: `${boot}:${pid}:${start}` };
}

function shellPath() {
  const root = process.env.PLAYWRIGHT_BROWSERS_PATH;
  const dir = fs.readdirSync(root).find(d => d.startsWith('chromium_headless_shell'));
  if (!dir) throw new Error('chrome-headless-shell not found in ' + root);
  return path.join(root, dir, 'chrome-headless-shell-linux-arm64', 'chrome-headless-shell');
}
// The browser is started with launchServer, which gives its process (and so its pid), and is driven through connect.
// Tests pass their own deps; nothing else does.
const realDeps = () => {
  const { chromium } = require('playwright');
  return {
    launchServer: () => chromium.launchServer({ executablePath: shellPath(), args: LAUNCH_ARGS }),
    connect: ws => chromium.connect(ws),
    session: pid => procSession(pid),
  };
};

// One virtual-time budget under pauseIfNetworkFetchesPending; resolves when Chromium reports it expired.
async function budget(cdp, ms) {
  let timer;
  const expired = new Promise((res, rej) => {
    timer = setTimeout(() => rej(new Error(`virtualTimeBudgetExpired not received in ${BUDGET_WAIT_MS} ms`)), BUDGET_WAIT_MS);
    cdp.once('Emulation.virtualTimeBudgetExpired', () => { clearTimeout(timer); res(); });
  });
  await cdp.send('Emulation.setVirtualTimePolicy', { policy: 'pauseIfNetworkFetchesPending', budget: ms });
  await expired;
}

// What the page reports after the capture frame: diagnostics, not signals. Read after the screenshot and the
// serialised page, so reading them cannot change either.
const PROBE = () => ({
  timeline: document.timeline.currentTime, now: performance.now(),
  animations: document.getAnimations().map(a => ({ target: a.effect && a.effect.target ? a.effect.target.id : null, name: a.animationName, start: a.startTime, current: a.currentTime })),
});

// One run: a fresh browser process and context, virtual time paused at FIXED_EPOCH_MS, the page navigated, NAV_VT_MS of
// virtual time granted with no frame, then SETTLE_FRAMES frames and the capture frame, each after one FRAME_MS budget.
// Returns the run's record: its session, the browser's version, the virtual-time base, the timestamp of the navigation's "init" lifecycle event, the frameTimeTicks actually sent
// with each frame, the screenshot and serialised-page hashes and the probe; or the record with error set.
async function runOne({ page: pageName, variant, run, outRoot }, deps = realDeps()) {
  const P = PAGES[pageName], V = VARIANTS[variant];
  if (!P || !V) throw new Error(`unknown page or variant: ${pageName} ${variant}`);
  const dir = path.join(outRoot, `${pageName}-${variant}`, String(run).padStart(3, '0'));
  fs.mkdirSync(dir, { recursive: true });
  const rec = { page: pageName, variant, run, session: null, browser: null, baseMs: null, initMs: null, lifecycle: [], frames: [] };
  let server = null, browser = null;
  try {
    server = await deps.launchServer();
    rec.session = deps.session(server.process().pid);
    browser = await deps.connect(server.wsEndpoint());
    // the version of the browser this run launched, as it reports it: summary.json's build takes it from the records
    rec.browser = browser.version();
    if (!rec.browser) throw new Error('the browser did not report its version');
    const ctx = await browser.newContext(CONTEXT);
    const page = await ctx.newPage();
    const cdp = await ctx.newCDPSession(page);
    const life = [];
    cdp.on('Page.lifecycleEvent', e => life.push(e));
    await cdp.send('Page.enable');
    await cdp.send('Page.setLifecycleEventsEnabled', { enabled: true });
    const vt = await cdp.send('Emulation.setVirtualTimePolicy', { policy: 'pause', initialVirtualTime: FIXED_EPOCH_MS / 1000 });
    rec.baseMs = vt.virtualTimeTicksBase;
    const nav = await cdp.send('Page.navigate', { url: BASE + P.path });
    if (nav.errorText) throw new Error('navigation failed: ' + nav.errorText);
    for (let t = 0; t < NAV_VT_MS; t += FRAME_MS) await budget(cdp, FRAME_MS);
    const ready = await page.evaluate(() => document.readyState);
    if (ready !== 'complete') throw new Error(`page not loaded after ${NAV_VT_MS} ms of virtual time: readyState ${ready}`);
    const title = await page.title();
    if (title !== P.title) throw new Error(`page did not load: title ${JSON.stringify(title)}, expected ${JSON.stringify(P.title)}`);
    // the main frame's lifecycle events of this navigation, with their timestamps (seconds of TimeTicks) in ms
    rec.lifecycle = life.filter(e => e.frameId === nav.frameId && e.loaderId === nav.loaderId).map(e => ({ name: e.name, ms: e.timestamp * 1000 }));
    const init = rec.lifecycle.find(e => e.name === 'init');
    rec.initMs = init ? init.ms : null;
    if (V.needsInit && rec.initMs === null) {
      throw new Error(`no Page.lifecycleEvent "init" for the navigation's loader; seen: ${rec.lifecycle.map(e => e.name).join(', ') || 'none'}`);
    }
    const anchor = V.anchor ? V.anchor(rec) : null;
    let shot = null;
    for (let k = 1; k <= SETTLE_FRAMES + 1; k++) {
      await budget(cdp, FRAME_MS);
      const last = k === SETTLE_FRAMES + 1;
      const params = { interval: FRAME_MS };
      if (anchor !== null) params.frameTimeTicks = anchor + k * FRAME_MS;
      if (last) params.screenshot = { format: 'png' };
      const r = await cdp.send('HeadlessExperimental.beginFrame', params);
      // what was sent, read back from the parameters themselves
      rec.frames.push({ k, ticks: 'frameTimeTicks' in params ? params.frameTimeTicks : null, damage: !!r.hasDamage });
      if (last) {
        if (!r.screenshotData) throw new Error('the capture frame returned no screenshot');
        shot = Buffer.from(r.screenshotData, 'base64');
      }
    }
    const dom = await page.content();
    rec.probe = await page.evaluate(PROBE);
    fs.writeFileSync(path.join(dir, 'shot.png'), shot);
    fs.writeFileSync(path.join(dir, 'dom.html'), dom);
    rec.shot = sha(shot); rec.dom = sha(dom);
  } catch (e) {
    rec.error = String(e && e.message || e).split('\n')[0];
    fs.writeFileSync(path.join(dir, 'error.txt'), rec.error + '\n' + String(e && e.stack || e) + '\n');
  } finally {
    if (browser) await browser.close().catch(() => {});
    if (server) await server.close().catch(() => {});
  }
  return rec;
}

module.exports = { BASE, CONTEXT, FIXED_EPOCH_MS, FRAME_MS, NAV_VT_MS, SETTLE_FRAMES, FULL_RUNS, QUICK_RUNS, FAIL_SHARE, LAUNCH_ARGS,
  VARIANTS, VARIANT_KEYS, PAGES, PAGE_KEYS, sha, parseStatStart, procSession, shellPath, runOne };
