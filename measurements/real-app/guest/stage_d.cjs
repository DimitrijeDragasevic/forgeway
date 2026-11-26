// Stage D's browser side (stage_cd.py, StageD): the session's pages through slice 4's harness
// (measurements/browser-determinism/harness, copied to /opt/mf-cd/harness), unchanged. Each command is one process:
//   node stage_d.cjs CONFIG discover OUT            each page live once: its title, its text length, the login's status;
//                                                    the one login of the stage
//   node stage_d.cjs CONFIG record HAR WORK         the live visits, recorded as slice 4's record-har.js does, interleaved;
//                                                    the recordings chosen by its recordings.js into HAR/; then two
//                                                    visits per page with the shell build, counted for icon requests only
//   node stage_d.cjs CONFIG run tryout|long ARGS... slice 4's run.js with ARGS
//   node stage_d.cjs CONFIG table RUNS TRYOUT HAR OUT  counts of the tryout and the long runs, as JSON
// CONFIG (written by stage_cd.py, mode 0600): base, harness, settle_ms, visits, login (the request the page's own fetch
// sends), login_log (where each login is logged), session_file (where discovery keeps its login's cookies),
// record_failed (where record names the visit that failed and its failed requests, as numbers), icon_log (where each
// run counts the icon requests answered outside the recorded order, countIcons), pages:
// [{ letter, path, target, title }]. The harness's pages are replaced by these, named by letter: the login page (A, no
// target), and each page of the session (target: its path), reached from the login page by navigating to the target
// signed in, once the login page has no request in flight (untilQuiet). Everything written goes to the run's bulk
// folder (the browsers' temporary files to the TMPDIR stage_cd.py sets); OUT of table holds counts, letters, mode
// keys, recording names and classes only.
// A command that fails exits with the kind of its failure, since its message may hold a path and stays in the bulk
// folder: 3 a request failed during a recorded visit, 4 a HAR entry with no response event, 5 an answered request
// missing from the HAR, 6 the login answered with another status, 7 a Playwright time-out or a login page that does
// not go quiet, 1 anything else.
'use strict';
const fs = require('fs'), os = require('os'), path = require('path');
const { AsyncLocalStorage } = require('async_hooks');

const [configPath, command, ...rest] = process.argv.slice(2);
const cfg = JSON.parse(fs.readFileSync(configPath, 'utf8'));
process.env.BASE = cfg.base; // lib.js reads it when first required
const H = cfg.harness;
const L = require(path.join(H, 'lib'));

// The login as the page's fetch sends it; window.__mf holds 0 until it is answered and its body read, then the status
// (300 for a redirect, which fetch does not follow here), -1 for a network failure. The body is read before the status
// is set: fetch resolves on the headers, and navigating away while the body is still arriving aborts the request,
// which record-har.js counts as a failed request.
function loginFlow(target, login) {
  return async (page, t) => {
    await page.evaluate(spec => {
      window.__mf = 0;
      fetch(spec.path, { method: spec.method, headers: spec.headers, body: spec.body, credentials: 'same-origin', redirect: 'manual' })
        .then(r => r.arrayBuffer().then(() => { window.__mf = r.type === 'opaqueredirect' ? 300 : r.status; }))
        .catch(() => { window.__mf = -1; });
    }, login);
    let status = 0;
    try {
      await t.after(() => window.__mf !== 0, L.NAV_VT_MS);
      status = await page.evaluate(() => window.__mf);
    } finally { logLogin(status); }
    if (!loginAccepted(status, login.expect_status)) throw new Error('login answered with status ' + status);
    await leaveFor(page, t, target);
  };
}
// Each login the page's fetch sends, one JSON line in cfg.login_log (numbers and the command only): the command, the
// recorded visit it was sent in (-1 outside the recording), the wall-clock time in ms and its status (0: no answer).
let visitNow = -1;
function logLogin(status) {
  if (cfg.login_log) fs.appendFileSync(cfg.login_log, JSON.stringify({ cmd: command, visit: visitNow, t: Date.now(), status }) + '\n');
}
const loginAccepted = (status, expected) => status === expected || (status === 300 && expected >= 300 && expected < 400);

// Signed in without logging in: the cookies discovery's login left (cfg.session_file) are added to the visit's own
// context, then the target is opened (once the login page is quiet: leaveFor). Discovery logs in once, from the first page with a target, and every later
// visit, in every command and mode, reuses that login: an application may refuse more than a few logins of one
// account within a minute, and the visits and runs of a stage are far more than a few.
function sessionFlow(target) {
  return async (page, t) => {
    await page.context().addCookies(JSON.parse(fs.readFileSync(cfg.session_file, 'utf8')));
    await leaveFor(page, t, target);
  };
}

// Replaces the harness's pages, in place (every harness module holds the same object).
function setPages() {
  for (const k of Object.keys(L.PAGES)) delete L.PAGES[k];
  for (const p of cfg.pages) {
    L.PAGES[p.letter] = { path: p.path, title: p.title || '', settle: cfg.settle_ms, varies: [],
      ...(p.target ? { flow: sessionFlow(p.target) } : {}) };
  }
}

async function discover(out) {
  const found = [];
  const browser = await L.chromium.launch(L.launchOptions('full'));
  let signedIn = false;
  try {
    for (const p of cfg.pages) {
      const ctx = await browser.newContext(L.CONTEXT);
      const page = await ctx.newPage(), t = L.realDriver(page);
      const row = { letter: p.letter, title: '', body_chars: 0, login_ok: 1 };
      try {
        await t.nav(L.BASE + p.path);
        if (p.target && signedIn) await L.PAGES[p.letter].flow(page, t, false);
        else if (p.target) {
          await loginFlow(p.target, cfg.login)(page, t);
          fs.writeFileSync(cfg.session_file, JSON.stringify((await ctx.storageState()).cookies), { mode: 0o600 });
          signedIn = true;
        }
        await t.adv(cfg.settle_ms);
        row.title = await page.title();
        row.body_chars = await page.evaluate(() => (document.body ? document.body.innerText.trim().length : 0));
      } catch (e) {
        row.login_ok = 0;
        row.error = String(e.message).split('\n')[0];
      }
      found.push(row);
      await ctx.close();
    }
  } finally { await browser.close().catch(() => {}); }
  fs.writeFileSync(out, JSON.stringify(found) + '\n');
}

// Every browser context of every command is watched. record-har.js and run-one.js make their own browsers and
// contexts and are left unchanged; every browser is launched through L.chromium.launch, which all the harness's modules
// share, so each context its browsers make is watched from its start: the requests in flight on it (for untilQuiet),
// and those that failed, as numbers only: whether each went to the application's host (1) or to another (0), its
// resource type and its Chromium error code (from the tables below; 0 for one not in them), the ms after the context
// was made, whether the context was already closing (1), and whether a flow had already started leaving the login page
// for its target (1). A failed request with leaving 0 was not cut off by our own navigation: it is a real failure.
const APP_HOST = new URL(cfg.base).host;
const RESOURCE_TYPES = ['document', 'stylesheet', 'image', 'media', 'font', 'script', 'texttrack', 'xhr', 'fetch',
  'eventsource', 'websocket', 'manifest', 'other', 'ping', 'prefetch', 'preflight', 'signedexchange', 'cspviolationreport'];
const NET_ERRORS = { FAILED: -2, ABORTED: -3, TIMED_OUT: -7, ACCESS_DENIED: -10, BLOCKED_BY_CLIENT: -20,
  NETWORK_CHANGED: -21, BLOCKED_BY_ADMINISTRATOR: -22, CONTEXT_SHUT_DOWN: -26, BLOCKED_BY_RESPONSE: -27,
  CONNECTION_CLOSED: -100, CONNECTION_RESET: -101, CONNECTION_REFUSED: -102, CONNECTION_ABORTED: -103,
  CONNECTION_FAILED: -104, NAME_NOT_RESOLVED: -105, INTERNET_DISCONNECTED: -106, SSL_PROTOCOL_ERROR: -107,
  ADDRESS_INVALID: -108, ADDRESS_UNREACHABLE: -109, CONNECTION_TIMED_OUT: -118, NAME_RESOLUTION_FAILED: -137,
  NETWORK_ACCESS_DENIED: -138, INVALID_URL: -300, UNKNOWN_URL_SCHEME: -302, TOO_MANY_REDIRECTS: -310,
  INVALID_RESPONSE: -320, EMPTY_RESPONSE: -324, CONTENT_LENGTH_MISMATCH: -354, INCOMPLETE_CHUNKED_ENCODING: -355 };
function failedRequest(r, w) {
  let host = '';
  try { host = new URL(r.url()).host; } catch (e) { /* not a URL: another host */ }
  const text = String((r.failure() || {}).errorText || ''), m = /^net::ERR_([A-Z_]+)$/.exec(text);
  return { app: host === APP_HOST ? 1 : 0, type: RESOURCE_TYPES.indexOf(r.resourceType()) + 1,
    error: (m && NET_ERRORS[m[1]]) || 0, ms: Date.now() - w.began, closing: w.closing, leaving: w.leaving };
}
const watched = new WeakMap(); // context -> its watch
let lastWatch = null;          // the watch of the context made last
function watchContext(ctx) {
  const w = { began: Date.now(), closing: 0, leaving: 0, inFlight: new Set(), failed: [] }, close = ctx.close;
  ctx.on('request', r => { const from = r.redirectedFrom && r.redirectedFrom(); if (from) w.inFlight.delete(from); w.inFlight.add(r); });
  ctx.on('requestfinished', r => w.inFlight.delete(r));
  ctx.on('requestfailed', r => { w.inFlight.delete(r); w.failed.push(failedRequest(r, w)); });
  ctx.close = (...c) => { w.closing = 1; return close.apply(ctx, c); };
  watched.set(ctx, w);
  lastWatch = w;
  return w;
}
function watchLaunches(chromium) {
  const launch = chromium.launch;
  chromium.launch = async (...a) => {
    const browser = await launch.apply(chromium, a), newContext = browser.newContext;
    if (typeof newContext === 'function') {
      browser.newContext = async (...o) => {
        const ctx = await newContext.apply(browser, o), newPage = ctx.newPage;
        watchContext(ctx);
        if (typeof newPage === 'function') ctx.newPage = async (...a) => { const page = await newPage.apply(ctx, a); iconRoutes(page); return page; };
        return ctx;
      };
    }
    return browser;
  };
}

// Before a flow leaves the login page for its target, the same for every page with a target in every command and mode:
// it waits until no request of the login page's own frame tree has been in flight for QUIET_MS, polled in real time
// (the page's own time may be paused), for at most QUIET_LIMIT_MS, and then fails as a time-out (exit 7, or a failed
// run in run.js). Leaving earlier aborts what the login page still loads, which record-har.js counts as a failed
// request. A request that fails on its own still fails the visit; one that never ends is the time-out.
const QUIET_MS = 50, QUIET_POLL_MS = 10, QUIET_LIMIT_MS = 5000;
const onPage = (r, page) => { try { return r.frame().page() === page; } catch (e) { return false; } };
async function untilQuiet(page) {
  const w = watched.get(page.context());
  if (!w) throw new Error('the page\'s context was not made through L.chromium.launch; its requests cannot be counted');
  const t0 = Date.now();
  let quietSince = null;
  for (;;) {
    const now = Date.now();
    if ([...w.inFlight].some(r => onPage(r, page))) quietSince = null;
    else if (quietSince === null) quietSince = now;
    if (quietSince !== null && now - quietSince >= QUIET_MS) return;
    if (now - t0 >= QUIET_LIMIT_MS) {
      const e = new Error(`a request of the login page still in flight after ${QUIET_LIMIT_MS} ms`);
      e.name = 'TimeoutError';
      throw e;
    }
    await new Promise(r => setTimeout(r, QUIET_POLL_MS));
  }
}
// A navigation to the target that fails has TARGET_NAV added to its error's stack (the end of run-one.js's error.txt),
// so the tryout can tell it from the page's first navigation (tryFailure, WAITS); its message stays as it was.
const TARGET_NAV = 'stage_d: during the navigation to the target';
async function leaveFor(page, t, target) {
  await untilQuiet(page);
  watched.get(page.context()).leaving = 1;
  try { await t.nav(L.BASE + target); } catch (e) {
    if (e instanceof Error) e.stack = String(e.stack) + '\n' + TARGET_NAV;
    throw e;
  }
}

const SHELL_VISITS = 2;
const targetOf = letter => (cfg.pages.find(p => p.letter === letter) || {}).target || null;
async function record(harDir, work) {
  const { recordVisit } = require(path.join(H, 'record-har'));
  const R = require(path.join(H, 'recordings'));
  const names = Object.keys(L.PAGES), series = Object.fromEntries(names.map(n => [n, []]));
  for (let v = 0; v < cfg.visits; v++) for (const name of names) {
    fs.mkdirSync(path.join(work, name), { recursive: true });
    const file = path.join(work, name, `v${String(v).padStart(3, '0')}.har`);
    visitNow = v;
    lastWatch = null;
    let har;
    try { har = await recordVisit(name, file); } catch (e) {
      // the failing visit, by page letter and number, and its failed requests as numbers (its message stays in the
      // command's log)
      if (cfg.record_failed) {
        const requests = lastWatch ? lastWatch.failed : [];
        fs.writeFileSync(cfg.record_failed, JSON.stringify({ page: name, visit: v, requests }) + '\n');
      }
      throw e;
    }
    series[name].push({ visit: v, file, har });
  }
  // SHELL_VISITS more visits of every page, recorded the same way with the headless shell build, for their icon
  // requests only (below); they are not chosen or replayed, and one that fails counts -1 (its message goes to the log).
  visitNow = -1;
  const shell = Object.fromEntries(names.map(n => [n, []]));
  for (let v = 0; v < SHELL_VISITS; v++) for (const name of names) {
    const c = { visit: v + 1, before_target: -1, total: -1 };
    try {
      Object.assign(c, iconCounts(await recordVisit(name, path.join(work, name, `shell-${v + 1}.har`), { build: 'shell' }), targetOf(name)));
    } catch (e) { console.error(e); }
    shell[name].push(c);
  }
  const rec = { visits: cfg.visits, features: R.FEATURES.map(({ id, text }) => ({ id, text })), pages: {}, icons: {} };
  for (const [name, vs] of Object.entries(series)) {
    const c = R.choose(vs);
    fs.mkdirSync(path.join(harDir, name), { recursive: true });
    for (const o of c.orders) fs.copyFileSync(vs[o.visits[0]].file, path.join(harDir, name, o.rec + '.har'));
    rec.pages[name] = c;
    // per page, as numbers: the icon requests (iconCounts) of each recording (full build) and of each shell visit
    rec.icons[name] = { full: c.orders.map(o => ({ rec: o.rec, ...iconCounts(vs[o.visits[0]].har, targetOf(name)) })),
      shell: shell[name] };
  }
  fs.writeFileSync(path.join(harDir, 'recordings.json'), JSON.stringify(rec, null, 1) + '\n');
}

function runHarness(args) {
  countIcons();
  process.argv = [process.argv[0], path.join(H, 'run.js'), ...args];
  require(path.join(H, 'run.js')); // runs at require time and exits non-zero on a failure
}

// The tryout's failed tries, by cause: the first line of each try's error.txt (run-one.js writes one per failed try,
// under RUNS/tryout and RUNS/tryout-2) matched against TRY_CAUSES in order; the cause is the first match's index + 1,
// 0 for none. Beside the cause, as numbers only: the Chromium error code in the line (NET_ERRORS; 0 for none), and for
// a request the line names (the replay's stall, an unrecorded request, a failed fulfil, a failed request), its
// resource type (RESOURCE_TYPES; 0 when unknown) and its part of the page's recording: 0 before the target's document
// (the login page, or a page without a target), 1 the target's document or after it, -1 not in the recording.
const TRY_CAUSES = [
  /^replay: .* next in recorded order, was not requested within /, // 1 the ordered replay's stall
  /^replay: request not in the recording: /,                        // 2 a request not in the recording
  /^replay: fulfil failed for /,                                    // 3 a fulfil that failed
  /^replay: request failed: /,                                      // 4 a request that failed in a replay mode
  /^a request of the login page still in flight after /,            // 5 the login page did not go quiet (untilQuiet)
  /^page did not load: title /,                                     // 6 another title
  /^page did not load: empty body/,                                 // 7 an empty body
  /Timeout \d+ms exceeded/,                                         // 8 a Playwright time-out
  /net::ERR_/,                                                      // 9 a navigation that failed
  /closed|crashed/i,                                                // 10 the browser, context or page went away
  /ENOENT/,                                                         // 11 a missing file
];
const TRY_KEYS = [/^replay: (\S+ \S+) \(([^)]*)\), next in recorded order/, /^replay: request not in the recording: (\S+ \S+)/,
  /^replay: fulfil failed for (\S+ \S+):/, /^replay: request failed: FAILED (\S+ \S+) /];
// The tryout's failed tries also say whether the request they name is one of the browser's own icon requests of the
// recording (iconUrls): 1 it is, 0 it is not, -1 no request named or no recording to look in.
// For a request not in the recording (cause 2), match: how it stands to the recording's entries with its method and
// path (origin and path, the query left out): 1 such an entry exists and only its query differs, 2 an entry with the
// same method and URL exists (the request was made more times than it was recorded: the ordered replay answers each
// entry once), 0 none has its method and path; -1 for another cause or no recording to look in. A body cannot make a
// request unrecorded: the ordered replay looks a request up by method and URL only. With match 1, the type and part
// are those of the first such entry in recorded order.
// For a Playwright time-out (cause 8), wait: which wait timed out (WAITS, by the call the line starts with; the
// target's navigation is told apart by TARGET_NAV in the error's stack), 0 a call not in WAITS; -1 for another cause.
// For a line no cause names (cause 0), error: the first of ERROR_KINDS it matches, 0 for none; -1 for another cause.
const WAITS = [
  (call, text) => call === 'page.goto' && !text.includes(TARGET_NAV), // 1 the page's first navigation (run-one.js)
  (call, text) => call === 'page.goto' && text.includes(TARGET_NAV),  // 2 the flow's navigation to the target (leaveFor)
  call => call === 'page.screenshot',                                 // 3 the capture's screenshot (lib.js, realCapture)
  call => !!call,                                                     // 4 another call named
];
const ERROR_KINDS = [
  /^virtualTimeBudgetExpired not received /,           // 1 a virtual-time budget that never ended (lib.js, vtDriver)
  /^beginFrame returned no screenshot/,                // 2 a frame without its screenshot (lib.js)
  /^page not loaded after \d+ ms of virtual time/,     // 3 a load not done within its virtual-time budget (lib.js)
  /^condition not met after \d+ ms of virtual time/,   // 4 a condition not met within its virtual-time budget (lib.js)
  /^condition not met within \d+ ms/,                  // 5 a condition not met in real time (lib.js, pollUntil)
  /^login answered with status /,                      // 6 the login's own check (loginFlow)
  /^[A-Za-z]+\.[A-Za-z]+: /,                           // 7 another failure of a named Playwright or CDP call
  /^$/,                                                // 8 an empty message
];
const pathOf = u => { try { const x = new URL(u); return x.origin + x.pathname; } catch (e) { return null; } };
function tryFailure(text, harFile, target) {
  const line = text.split('\n')[0];
  const cause = TRY_CAUSES.findIndex(re => re.test(line)) + 1, net = /net::ERR_([A-Z_]+)/.exec(line);
  const key = TRY_KEYS.map(re => re.exec(line)).find(Boolean);
  let type = key && key[2] ? RESOURCE_TYPES.indexOf(key[2]) + 1 : 0, part = -1, icon = -1, match = -1;
  if (key) {
    try {
      const es = byArrival(JSON.parse(fs.readFileSync(harFile, 'utf8')));
      const sp = key[1].indexOf(' '), method = key[1].slice(0, sp), url = key[1].slice(sp + 1), p = pathOf(url);
      let at = es.findIndex(e => e.request.method + ' ' + e.request.url === key[1]);
      const samePath = es.findIndex(e => e.request.method === method && p !== null && pathOf(e.request.url) === p);
      if (cause === 2) { match = at >= 0 ? 2 : samePath >= 0 ? 1 : 0; if (at < 0) at = samePath; }
      const doc = targetDoc(es, target);
      icon = iconUrls(es).has(hrefOf(url)) ? 1 : 0;
      if (at >= 0) {
        if (!type) type = RESOURCE_TYPES.indexOf(es[at]._resourceType) + 1;
        part = target && doc < 0 ? -1 : target && at >= doc ? 1 : 0;
      }
    } catch (e) { /* no recording to look in: part, icon and match stay -1 */ }
  }
  const call = (/^([A-Za-z]+\.[A-Za-z]+): /.exec(line) || [])[1];
  const wait = cause === 8 ? WAITS.findIndex(w => w(call, text)) + 1 : -1;
  const error = cause === 0 ? ERROR_KINDS.findIndex(re => re.test(line)) + 1 : -1;
  return { cause, net: (net && NET_ERRORS[net[1]]) || 0, type, part, icon, match, wait, error };
}

// The browser's own icon requests of a recording, as URLs: Chromium's default one (ICON_DEFAULT at the origin of each
// recorded document) and each icon a recorded document declares (a <link> whose rel has the token "icon", as in
// "shortcut icon"), resolved against that document. A recording's entries, in recorded order (byArrival); its target's
// document (targetDoc), -1 for none.
const ICON_DEFAULT = '/favicon.ico';
const byArrival = har => har.log.entries.slice().sort((a, b) => a._arrival - b._arrival);
const targetDoc = (es, target) => (target
  ? es.findIndex(e => e._resourceType === 'document' && (u => u.pathname + u.search)(new URL(e.request.url)) === target) : -1);
const hrefOf = u => { try { return new URL(u).href; } catch (e) { return u; } };
function bodyOf(e) {
  const c = (e.response && e.response.content) || {};
  return c.encoding === 'base64' ? Buffer.from(c.text || '', 'base64').toString('utf8') : String(c.text || '');
}
const ATTR = name => new RegExp(`\\b${name}\\s*=\\s*(?:"([^"]*)"|'([^']*)'|([^\\s>]+))`, 'i');
function iconUrls(es) {
  const urls = new Set(), value = m => m[1] ?? m[2] ?? m[3];
  for (const e of es) {
    if (e._resourceType !== 'document') continue;
    let base;
    try { base = new URL(e.request.url); } catch (x) { continue; }
    urls.add(new URL(ICON_DEFAULT, base).href);
    for (const tag of bodyOf(e).match(/<link\b[^>]*>/gi) || []) {
      const rel = ATTR('rel').exec(tag), href = ATTR('href').exec(tag);
      if (!rel || !href || !value(rel).toLowerCase().split(/\s+/).includes('icon')) continue;
      try { urls.add(new URL(value(href).replace(/&amp;/g, '&'), base).href); } catch (x) { /* not a URL */ }
    }
  }
  return urls;
}
// A recording's icon requests (iconUrls): before_target, how many came before the target's document (every one on a
// page without a target; -1 when the target's document is not in the recording), and total, how many in all.
function iconCounts(har, target) {
  const es = byArrival(har), icons = iconUrls(es), doc = targetDoc(es, target);
  const at = es.map((e, i) => (icons.has(hrefOf(e.request.url)) ? i : -1)).filter(i => i >= 0);
  return { before_target: target && doc < 0 ? -1 : at.filter(i => doc < 0 || i < doc).length, total: at.length };
}
// The browser's own icon requests are answered at once from the recording, outside any recorded order, in every replay
// mode and build. The browser makes them on its own schedule, not the page's: left in the ordered replay's order, an
// icon request the browser makes after a page request recorded later holds that page answer, and an icon request it
// makes but the replay holds keeps the login page from going quiet (untilQuiet), so the flow never asks for the next
// page request. Each recording keeps its icon entries; the ordered replay (L.orderedReplay, replaced in place, since
// every harness module holds the same L) is given the recording without them, so they take no part in its order,
// and each page route a replay mode registers (page.route of the ordered replay, page.routeFromHAR) is followed by
// stage D's own route on the same URLs. Playwright tries the route registered last first: ours answers each recorded
// icon entry (by method and URL, once each, as the ordered replay answers an entry) and passes every other request
// back to the harness's route (route.fallback), as it would have gone. An icon request asked for more times than it
// was recorded thus goes to the harness's route too. A build that never asks for an icon has nothing held here, and
// untilQuiet still waits on every request of the login page, icon requests included.
const recordedIcons = har => { const icons = iconUrls(byArrival(har)); return har.log.entries.filter(e => icons.has(hrefOf(e.request.url))); };
const replayIcons = new WeakMap(); // an ordered replay's handler -> its recording's icon entries
function iconsApart(L) {
  const orderedReplay = L.orderedReplay;
  L.orderedReplay = (harFile, o) => {
    const har = JSON.parse(fs.readFileSync(harFile, 'utf8')), icons = recordedIcons(har);
    if (!icons.length) return orderedReplay(harFile, o);
    // orderedReplay reads its file when called, so the file without the icon entries is removed at once
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'mf-order-')), file = path.join(dir, 'order.har');
    let replay;
    try {
      fs.writeFileSync(file, JSON.stringify({ ...har, log: { ...har.log, entries: har.log.entries.filter(e => !icons.includes(e)) } }));
      replay = orderedReplay(file, o);
    } finally { fs.rmSync(dir, { recursive: true, force: true }); }
    replayIcons.set(replay.handler, icons);
    return replay;
  };
}
// The recorded answer as the ordered replay gives it (lib.js, respond): its status, headers but those that describe
// the recorded connection, and its body.
function answerOf(e) {
  const r = e.response, c = r.content || {}, headers = {};
  for (const h of r.headers || []) if (!/^(content-length|transfer-encoding|connection|keep-alive|date)$/i.test(h.name)) headers[h.name] = h.value;
  return { status: r.status, headers, body: c.text === undefined ? '' : Buffer.from(c.text, c.encoding === 'base64' ? 'base64' : 'utf8') };
}
// The counts of the run-one.js run in progress (countIcons), as numbers: answered, the icon requests answered here;
// fulfil_failed, those whose answer could not be given (the request then fails, and so does the run).
const iconRun = new AsyncLocalStorage();
function iconRoute(page, route, url, icons) {
  const counts = iconRun.getStore(), left = icons.map(e => ({ e, key: e.request.method + ' ' + e.request.url }));
  if (!left.length) return undefined;
  return route.call(page, url, async r => {
    const req = r.request(), key = req.method() + ' ' + req.url(), i = left.findIndex(x => x.key === key);
    if (i < 0) return r.fallback();
    const [{ e }] = left.splice(i, 1);
    if (counts) counts.answered++;
    return r.fulfill(answerOf(e)).catch(() => { if (counts) counts.fulfil_failed++; });
  });
}
function iconRoutes(page) {
  const route = page.route, fromHar = page.routeFromHAR;
  if (typeof route !== 'function') return;
  page.route = async (url, handler, ...o) => {
    const done = await route.call(page, url, handler, ...o);
    if (replayIcons.has(handler)) await iconRoute(page, route, url, replayIcons.get(handler));
    return done;
  };
  if (typeof fromHar === 'function') {
    page.routeFromHAR = async (harFile, options, ...o) => {
      const done = await fromHar.call(page, harFile, options, ...o);
      await iconRoute(page, route, (options && options.url) || '**/*', recordedIcons(JSON.parse(fs.readFileSync(harFile, 'utf8'))));
      return done;
    };
  }
}
// Each run of run.js, as one JSON line in cfg.icon_log: its set (the last part of its outRoot: tryout, tryout-2, or
// the long runs' folder), page, mode, recording and run, and its counts (iconRun). run.js takes runOne from
// run-one.js's exports when it is required, so they are wrapped before.
function countIcons() {
  const R = require(path.join(H, 'run-one')), runOne = R.runOne;
  R.runOne = async job => {
    const counts = { answered: 0, fulfil_failed: 0 };
    try { return await iconRun.run(counts, () => runOne(job)); } finally {
      if (cfg.icon_log) {
        fs.appendFileSync(cfg.icon_log, JSON.stringify({ set: path.basename(String(job.outRoot)), page: job.page, mode: job.mode,
          rec: job.rec, run: job.run, ...counts }) + '\n');
      }
    }
  };
}
// Per page and mode: the tryout's cells, verdicts, stops and left-out cells, its tries per kind (both sets), and its
// failed tries per cause (tryFailure), each with how many tries had it.
function tryoutGroups(C, tr, runsDir, harDir) {
  const groups = new Map(), targets = Object.fromEntries(cfg.pages.map(p => [p.letter, p.target || null]));
  const group = (page, mode) => {
    const k = page + '|' + mode;
    if (!groups.has(k)) groups.set(k, { page, mode, cells: 0, left_out: 0, stops: 0, verdicts: {}, kinds: {}, failures: new Map() });
    return groups.get(k);
  };
  const out = new Set(C.leftOut(tr).map(C.cellId)), stop = new Set(C.stops(tr).map(C.cellId));
  for (const t of tr) {
    const g = group(t.page, t.mode);
    g.cells++; g.left_out += out.has(C.cellId(t)) ? 1 : 0; g.stops += stop.has(C.cellId(t)) ? 1 : 0;
    g.verdicts[t.tried] = (g.verdicts[t.tried] || 0) + 1;
    for (const s of [t.counts, t.first ? t.first.counts : {}]) for (const [k, n] of Object.entries(s)) g.kinds[k] = (g.kinds[k] || 0) + n;
  }
  for (const set of ['tryout', 'tryout-2']) {
    const dir = path.join(runsDir, set);
    if (!fs.existsSync(dir)) continue;
    for (const cell of fs.readdirSync(dir).sort()) {
      const m = /^([A-Z]+)-([0-9a-z]+)-(r[0-9]+)$/.exec(cell);
      if (!m) continue;
      for (const run of fs.readdirSync(path.join(dir, cell)).sort()) {
        const f = path.join(dir, cell, run, 'error.txt');
        if (!fs.existsSync(f)) continue;
        const x = tryFailure(fs.readFileSync(f, 'utf8'), path.join(harDir, m[1], m[3] + '.har'), targets[m[1]]);
        const seen = group(m[1], m[2]).failures, k = [x.cause, x.net, x.type, x.part, x.icon, x.match, x.wait, x.error].join('|');
        seen.set(k, { ...x, tries: ((seen.get(k) || {}).tries || 0) + 1 });
      }
    }
  }
  return [...groups.values()].map(g => ({ ...g, failures: [...g.failures.values()] }));
}

// The runs' icon counts (cfg.icon_log, countIcons) added up per page and mode of the tryout (both sets) and per long
// cell: runs, how many runs were counted; answered, the icon requests answered outside the order in all; with, the
// runs with at least one; max, the most in one run; fulfil_failed, the answers that could not be given.
function iconTotals() {
  const by = new Map(), lines = cfg.icon_log && fs.existsSync(cfg.icon_log) ? fs.readFileSync(cfg.icon_log, 'utf8').split('\n') : [];
  for (const line of lines) {
    if (!line.trim()) continue;
    const r = JSON.parse(line), k = /^tryout/.test(r.set) ? `tryout|${r.page}|${r.mode}` : `long|${r.page}|${r.mode}|${r.rec}`;
    const t = by.get(k) || { runs: 0, answered: 0, with: 0, max: 0, fulfil_failed: 0 };
    t.runs++; t.answered += r.answered; t.with += r.answered > 0 ? 1 : 0; t.max = Math.max(t.max, r.answered);
    t.fulfil_failed += r.fulfil_failed;
    by.set(k, t);
  }
  return k => by.get(k) || { runs: 0, answered: 0, with: 0, max: 0, fulfil_failed: 0 };
}

// Counts only. kinds: per kind of run ('passed', or the failure kind of run-one.js), how many.
function table(runsDir, tryoutFile, harDir, out) {
  const C = require(path.join(H, 'cells')), T = require(path.join(H, 'table')), icons = iconTotals();
  const rec = JSON.parse(fs.readFileSync(path.join(harDir, 'recordings.json'), 'utf8'));
  const pages = Object.keys(L.PAGES), modes = L.MODE_KEYS;
  const kindsOf = rows => rows.reduce((k, r) => { const x = r.error ? r.errorKind || 'error' : 'passed'; k[x] = (k[x] || 0) + 1; return k; }, {});
  const result = { modes, pages, cells: [], expected_cells: null, tryout: null };
  if (fs.existsSync(tryoutFile)) {
    const tr = JSON.parse(fs.readFileSync(tryoutFile, 'utf8')).cells, verdicts = {}, kinds = {};
    for (const t of tr) {
      verdicts[t.tried] = (verdicts[t.tried] || 0) + 1;
      for (const s of [t.counts, t.first ? t.first.counts : {}]) for (const [k, n] of Object.entries(s)) kinds[k] = (kinds[k] || 0) + n;
    }
    result.tryout = { cells: tr.length, left_out: C.leftOut(tr).length, stops: C.stops(tr).length,
      tried_twice: C.triedTwice(tr).length, verdicts, kinds,
      groups: tryoutGroups(C, tr, runsDir, harDir).map(g => ({ ...g, icons: icons(`tryout|${g.page}|${g.mode}`) })) };
    if (!C.stops(tr).length) result.expected_cells = C.expectedCells(C.cellsOf(rec, pages, modes), tr).length;
  }
  const runsFile = path.join(runsDir, 'runs.jsonl'), byCell = new Map();
  if (fs.existsSync(runsFile)) {
    for (const line of fs.readFileSync(runsFile, 'utf8').split('\n')) {
      if (!line.trim()) continue;
      const r = JSON.parse(line), id = C.cellId(r);
      if (!byCell.has(id)) byCell.set(id, []);
      byCell.get(id).push(r);
    }
  }
  for (const rows of byCell.values()) {
    const r0 = rows[0];
    result.cells.push({ page: r0.page, mode: r0.mode, rec: r0.rec, class: r0.class, runs: rows.length,
      failed: rows.filter(r => r.error).length, kinds: kindsOf(rows), stats: T.stats(rows),
      icons: icons(`long|${r0.page}|${r0.mode}|${r0.rec}`) });
  }
  const order = (a, b) => pages.indexOf(a.page) - pages.indexOf(b.page) || modes.indexOf(a.mode) - modes.indexOf(b.mode)
    || String(a.rec).localeCompare(String(b.rec), 'en', { numeric: true });
  result.cells.sort(order);
  fs.writeFileSync(out, JSON.stringify(result) + '\n');
}

setPages();
if (L.chromium && typeof L.chromium.launch === 'function') watchLaunches(L.chromium);
if (typeof L.orderedReplay === 'function') iconsApart(L);
const commands = {
  discover: () => discover(rest[0]),
  record: () => record(rest[0], rest[1]),
  run: () => runHarness(rest),
  table: () => table(rest[0], rest[1], rest[2], rest[3]),
};
if (!commands[command]) { console.error('usage: stage_d.cjs CONFIG discover|record|run|table ...'); process.exit(2); }
const FAILURE_KINDS = [[/request failed during the recording/, 3], [/has no response event/, 4],
  [/missing from the HAR/, 5], [/^login answered with status/, 6]];
const exitCodeOf = e => (e && e.name === 'TimeoutError' ? 7
  : (FAILURE_KINDS.find(([re]) => re.test(String(e && e.message))) || [null, 1])[1]);
const ran = Promise.resolve(commands[command]()).catch(e => { console.error(e); process.exit(exitCodeOf(e)); });

module.exports = { loginAccepted, exitCodeOf, loginFlow, watchContext, untilQuiet, iconRun, tryFailure, table, ran };
