// Stage D's browser side (stage_cd.py, StageD): the session's pages through slice 4's harness
// (measurements/browser-determinism/harness, copied to /opt/mf-cd/harness), unchanged. Each command is one process:
//   node stage_d.cjs CONFIG discover OUT            each page live once: its title, its text length, the login's status;
//                                                    the one login of the stage
//   node stage_d.cjs CONFIG record HAR WORK         the live visits, recorded as slice 4's record-har.js does, interleaved;
//                                                    the recordings chosen by its recordings.js into HAR/
//   node stage_d.cjs CONFIG run tryout|long ARGS... slice 4's run.js with ARGS
//   node stage_d.cjs CONFIG table RUNS TRYOUT HAR OUT  counts of the tryout and the long runs, as JSON
// CONFIG (written by stage_cd.py, mode 0600): base, harness, settle_ms, visits, login (the request the page's own fetch
// sends), login_log (where each login is logged), session_file (where discovery keeps its login's cookies),
// record_failed (where record names the visit that failed and its failed requests, as numbers), pages:
// [{ letter, path, target, title }]. The harness's pages are replaced by these, named by letter: the login page (A, no
// target), and each page of the session (target: its path), reached from the login page by navigating to the target
// signed in. Everything written goes to the run's bulk folder (the browsers' temporary files to the TMPDIR stage_cd.py
// sets); OUT of table holds counts, letters, mode keys, recording names and classes only.
// A command that fails exits with the kind of its failure, since its message may hold a path and stays in the bulk
// folder: 3 a request failed during a recorded visit, 4 a HAR entry with no response event, 5 an answered request
// missing from the HAR, 6 the login answered with another status, 7 a Playwright time-out, 1 anything else.
'use strict';
const fs = require('fs'), path = require('path');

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
    await t.nav(L.BASE + target);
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
// context, then the target is opened. Discovery logs in once, from the first page with a target, and every later
// visit, in every command and mode, reuses that login: an application may refuse more than a few logins of one
// account within a minute, and the visits and runs of a stage are far more than a few.
function sessionFlow(target) {
  return async (page, t) => {
    await page.context().addCookies(JSON.parse(fs.readFileSync(cfg.session_file, 'utf8')));
    await t.nav(L.BASE + target);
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

// The requests a recorded visit's context saw fail, as numbers only: whether each went to the application's host (1)
// or to another (0), its resource type and its Chromium error code (from the tables below; 0 for one not in them), the
// ms after the context was made, and whether the context was already closing (1). record-har.js makes the browser and
// the context and fails the visit on any failed request; it is left unchanged, so the browser it launches is watched
// through the launch function the harness's modules share (L.chromium).
const RESOURCE_TYPES = ['document', 'stylesheet', 'image', 'media', 'font', 'script', 'texttrack', 'xhr', 'fetch',
  'eventsource', 'websocket', 'manifest', 'other', 'ping', 'prefetch', 'preflight', 'signedexchange', 'cspviolationreport'];
const NET_ERRORS = { FAILED: -2, ABORTED: -3, TIMED_OUT: -7, ACCESS_DENIED: -10, BLOCKED_BY_CLIENT: -20,
  NETWORK_CHANGED: -21, BLOCKED_BY_ADMINISTRATOR: -22, CONTEXT_SHUT_DOWN: -26, BLOCKED_BY_RESPONSE: -27,
  CONNECTION_CLOSED: -100, CONNECTION_RESET: -101, CONNECTION_REFUSED: -102, CONNECTION_ABORTED: -103,
  CONNECTION_FAILED: -104, NAME_NOT_RESOLVED: -105, INTERNET_DISCONNECTED: -106, SSL_PROTOCOL_ERROR: -107,
  ADDRESS_INVALID: -108, ADDRESS_UNREACHABLE: -109, CONNECTION_TIMED_OUT: -118, NAME_RESOLUTION_FAILED: -137,
  NETWORK_ACCESS_DENIED: -138, INVALID_URL: -300, UNKNOWN_URL_SCHEME: -302, TOO_MANY_REDIRECTS: -310,
  INVALID_RESPONSE: -320, EMPTY_RESPONSE: -324, CONTENT_LENGTH_MISMATCH: -354, INCOMPLETE_CHUNKED_ENCODING: -355 };
function failedRequest(r, appHost, ms, closing) {
  let host = '';
  try { host = new URL(r.url()).host; } catch (e) { /* not a URL: another host */ }
  const text = String((r.failure() || {}).errorText || ''), m = /^net::ERR_([A-Z_]+)$/.exec(text);
  return { app: host === appHost ? 1 : 0, type: RESOURCE_TYPES.indexOf(r.resourceType()) + 1,
    error: (m && NET_ERRORS[m[1]]) || 0, ms, closing };
}
function watchFailures(chromium, base) {
  const appHost = new URL(base).host, watch = { requests: [] }, launch = chromium.launch;
  chromium.launch = async (...a) => {
    const browser = await launch.apply(chromium, a), newContext = browser.newContext;
    browser.newContext = async (...o) => {
      const ctx = await newContext.apply(browser, o), began = Date.now(), close = ctx.close, requests = [];
      let closing = 0;
      watch.requests = requests;
      ctx.on('requestfailed', r => requests.push(failedRequest(r, appHost, Date.now() - began, closing)));
      ctx.close = (...c) => { closing = 1; return close.apply(ctx, c); };
      return ctx;
    };
    return browser;
  };
  return watch;
}

async function record(harDir, work) {
  const { recordVisit } = require(path.join(H, 'record-har'));
  const R = require(path.join(H, 'recordings'));
  const names = Object.keys(L.PAGES), series = Object.fromEntries(names.map(n => [n, []]));
  const watch = watchFailures(L.chromium, cfg.base);
  for (let v = 0; v < cfg.visits; v++) for (const name of names) {
    fs.mkdirSync(path.join(work, name), { recursive: true });
    const file = path.join(work, name, `v${String(v).padStart(3, '0')}.har`);
    visitNow = v;
    watch.requests = [];
    let har;
    try { har = await recordVisit(name, file); } catch (e) {
      // the failing visit, by page letter and number, and its failed requests as numbers (its message stays in the
      // command's log)
      if (cfg.record_failed) {
        fs.writeFileSync(cfg.record_failed, JSON.stringify({ page: name, visit: v, requests: watch.requests }) + '\n');
      }
      throw e;
    }
    series[name].push({ visit: v, file, har });
  }
  const rec = { visits: cfg.visits, features: R.FEATURES.map(({ id, text }) => ({ id, text })), pages: {} };
  for (const [name, vs] of Object.entries(series)) {
    const c = R.choose(vs);
    fs.mkdirSync(path.join(harDir, name), { recursive: true });
    for (const o of c.orders) fs.copyFileSync(vs[o.visits[0]].file, path.join(harDir, name, o.rec + '.har'));
    rec.pages[name] = c;
  }
  fs.writeFileSync(path.join(harDir, 'recordings.json'), JSON.stringify(rec, null, 1) + '\n');
}

function runHarness(args) {
  process.argv = [process.argv[0], path.join(H, 'run.js'), ...args];
  require(path.join(H, 'run.js')); // runs at require time and exits non-zero on a failure
}

// Counts only. kinds: per kind of run ('passed', or the failure kind of run-one.js), how many.
function table(runsDir, tryoutFile, harDir, out) {
  const C = require(path.join(H, 'cells')), T = require(path.join(H, 'table'));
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
      tried_twice: C.triedTwice(tr).length, verdicts, kinds };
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
      failed: rows.filter(r => r.error).length, kinds: kindsOf(rows), stats: T.stats(rows) });
  }
  const order = (a, b) => pages.indexOf(a.page) - pages.indexOf(b.page) || modes.indexOf(a.mode) - modes.indexOf(b.mode)
    || String(a.rec).localeCompare(String(b.rec), 'en', { numeric: true });
  result.cells.sort(order);
  fs.writeFileSync(out, JSON.stringify(result) + '\n');
}

setPages();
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

module.exports = { loginAccepted, exitCodeOf, loginFlow, ran };
