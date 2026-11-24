// Usage (on the host or in the VM; needs only node): node test/tryout.js
// Proves the tryout (cells.js, run.js) with made-up tries and stand-in browsers, no real browser: the three outcomes of
// a long cell (every try passed: measured; every try ended in the ordered replay's own stall: left out; anything else,
// a cell with no tries included: the run stops); run.js stopping after the tryout when a recording file is missing
// (ENOENT) and when every replay cell fails at browser launch, naming the cell and its counts per kind; a repeat's
// run.js stopping when its left-out cells are not the first run's; the cells of the order series; and the order
// series table per class. Exits 1 at the first failed case.
const assert = require('assert'), cp = require('child_process'), fs = require('fs'), os = require('os'), path = require('path');
const TMP = fs.mkdtempSync(path.join(os.tmpdir(), 'tryout-'));
process.on('exit', () => fs.rmSync(TMP, { recursive: true, force: true }));
const Module = require('module'), load = Module._load;
Module._load = function (req, ...a) { return req === 'playwright' ? { chromium: {} } : load.call(this, req, ...a); };
const C = require('../harness/cells');
const { renderTable } = require('../harness/table');
let passed = 0;
const pass = msg => { passed++; console.log('ok:', msg); };

const STALL = { error: 'replay: GET http://h/d.json (xhr), next in recorded order, was not requested within 5000 ms', errorKind: 'stall' };
const tries = (c, ...rows) => ({ [C.cellId(c)]: rows.map((r, run) => ({ ...c, run, ...(r === 'ok' ? { shot: 'h' } : r) })) });

{ // the three outcomes of a long cell
  const cell = rec => ({ page: 'app', mode: '4v', rec, class: 'X', long: true });
  const cs = ['passed', 'stalled', 'mixed', 'some', 'enoent', 'kinds', 'none'].map(cell);
  const [ok, st, mixed, some, enoent, kinds, none] = cs;
  const unrec = { error: 'replay: request not in the recording: GET http://h/x', errorKind: 'unrecorded' };
  const t = C.judgeTryout(cs, { ...tries(ok, 'ok', 'ok', 'ok'), ...tries(st, STALL, STALL, STALL),
    ...tries(mixed, STALL, 'ok', STALL), ...tries(some, 'ok', { error: 'page did not load: empty body', errorKind: 'error' }, 'ok'),
    ...tries(enoent, ...[0, 1, 2].map(() => ({ error: "ENOENT: no such file or directory, open 'r9.har'", errorKind: 'error' }))),
    ...tries(kinds, STALL, unrec, STALL) });
  assert.deepStrictEqual(t.map(x => [x.rec, x.tried]), [['passed', 'passed'], ['stalled', 'stalled'], ['mixed', 'other'], ['some', 'other'], ['enoent', 'other'], ['kinds', 'other'], ['none', 'other']]);
  assert.deepStrictEqual(t[5].counts, { stall: 2, unrecorded: 1 });
  assert.strictEqual(C.countsText(t[5]), '3 tries: stall 2, unrecorded 1');
  assert.strictEqual(C.countsText(t[6]), '0 tries');
  assert.deepStrictEqual(C.leftOut(t).map(x => x.rec), ['stalled']);
  assert.deepStrictEqual(C.stops(t).map(x => x.rec), ['mixed', 'some', 'enoent', 'kinds', 'none']);
  // a cell of the order series (not long) is never left out and never stops the run
  const s = C.judgeTryout([{ ...st, long: false }, { ...mixed, long: false }], { ...tries(st, STALL, STALL, STALL), ...tries(mixed, STALL, 'ok', STALL) });
  assert.deepStrictEqual([C.leftOut(s).length, C.stops(s).length], [0, 0]);
  pass('tryout: every try passed is measured, every try stalled is left out, anything else (no tries included) stops the run');
}
{ // the long cells are the measured ones: every cell less the left-out ones; the order series adds every other order
  const recs = { pages: { app: { chosen: [{ rec: 'r1', class: 'none' }, { rec: 'r2', class: 'X' }], orders: [{ rec: 'r1', class: 'none' }, { rec: 'r2', class: 'X' }, { rec: 'r3', class: 'R+X' }] } } };
  const cells = C.cellsOf(recs, ['app'], ['1s', '4v', '2os', '5h']);
  assert.deepStrictEqual(cells.map(C.cellId), ['app|1s|live', 'app|4v|r1', 'app|4v|r2', 'app|2os|r1', 'app|2os|r2', 'app|5h|r1', 'app|5h|r2']);
  const tried = C.tryCells(recs, ['app'], ['1s', '4v', '2os', '5h']);
  assert.deepStrictEqual(tried.map(c => C.cellId(c) + (c.long ? '' : ' series')), ['app|4v|r1', 'app|4v|r2', 'app|2os|r1', 'app|2os|r2', 'app|5h|r1', 'app|5h|r2', 'app|4v|r3 series']);
  const t = C.judgeTryout(tried, Object.assign({}, ...tried.map(c => (c.rec === 'r1' || !C.STALL_MODES.includes(c.mode) ? tries(c, 'ok', 'ok') : tries(c, STALL, STALL)))));
  assert.deepStrictEqual(C.expectedCells(cells, t).map(C.cellId), ['app|1s|live', 'app|4v|r1', 'app|2os|r1', 'app|2os|r2', 'app|5h|r1', 'app|5h|r2']);
  assert.deepStrictEqual(C.STALL_MODES, ['4v', '4', '5']);
  pass('the long cells less the left-out ones are run; the order series tries every other order in 4v, 4 and 5 only');
}
{ // the order series per class, on a made-up series: counted, and rendered in table.md
  const cell = (mode, rec, cls) => ({ page: 'app', mode, rec, class: cls, long: false });
  const cs = [cell('4v', 'r1', 'none'), cell('4v', 'r2', 'none'), cell('4v', 'r3', 'R'), cell('4v', 'r4', 'X'), cell('4v', 'r5', 'X'), cell('4v', 'r6', 'X'), cell('4', 'r4', 'X')];
  const t = C.judgeTryout(cs, Object.assign({}, ...cs.map(c => tries(c, ...(c.class !== 'X' ? ['ok', 'ok'] : c.rec === 'r6' ? [STALL, 'ok'] : [STALL, STALL])))));
  assert.deepStrictEqual(C.stallSeries(t), [
    { page: 'app', mode: '4v', class: 'none', recordings: 2, stalled: 0, passed: 2, other: 0 },
    { page: 'app', mode: '4v', class: 'R', recordings: 1, stalled: 0, passed: 1, other: 0 },
    { page: 'app', mode: '4v', class: 'X', recordings: 3, stalled: 2, passed: 0, other: 1 },
    { page: 'app', mode: '4', class: 'X', recordings: 1, stalled: 1, passed: 0, other: 0 }]);
  const md = renderTable([], { tryout: { runs: 2, cells: t }, recordings: { visits: 6, pages: {} } });
  const at = md.indexOf('| page | mode | class | recordings | every try stalled | every try passed | other |');
  assert.ok(at > 0);
  assert.deepStrictEqual(md.slice(at).split('\n').slice(2, 6), ['| app | 4v | none | 2 | 0 | 2 | 0 |', '| app | 4v | R | 1 | 0 | 1 | 0 |', '| app | 4v | X | 3 | 2 | 0 | 1 |', '| app | 4 | X | 1 | 1 | 0 | 0 |']);
  pass('the order series per page, mode and class: every try stalled, every try passed, other');
}

// run.js end to end on a made-up recordings directory, with a stand-in playwright (and, for the repeat, a stand-in run-one)
const harDir = path.join(TMP, 'har');
fs.mkdirSync(path.join(harDir, 'static'), { recursive: true });
fs.writeFileSync(path.join(harDir, 'recordings.json'), JSON.stringify({ visits: 1, pages: { static: { chosen: [{ rec: 'r1', class: 'none' }], orders: [{ rec: 'r1', class: 'none' }] } } }));
const stub = (name, body) => { const f = path.join(TMP, name + '.js'); fs.writeFileSync(f, `const Module = require('module'), load = Module._load;\n${body}\n`); return f; };
const page = '{ on() {}, route: async () => {}, addInitScript: async () => {} }';
const BROWSER_OPENS = stub('opens', `const browser = { newContext: async () => ({ newPage: async () => (${page}), addInitScript: async () => {} }), close: async () => {} };
Module._load = function (req, ...a) { return req === 'playwright' ? { chromium: { launch: async () => browser } } : load.call(this, req, ...a); };`);
const LAUNCH_FAILS = stub('launch-fails', `Module._load = function (req, ...a) { return req === 'playwright' ? { chromium: { launch: async () => { throw new Error('browserType.launch: Target page, context or browser has been closed'); } } } : load.call(this, req, ...a); };`);
// every try of every cell passes, except the cells listed in STALLS (comma-separated cell ids), whose tries stall
const RUN_ONE = stub('run-one', `const stalls = (process.env.STALLS || '').split(',');
const fake = { runOne: async j => ({ page: j.page, mode: j.mode, rec: j.rec, class: j.class, run: j.run, ...(stalls.includes(j.page + '|' + j.mode + '|' + j.rec) ? ${JSON.stringify(STALL)} : { shot: 'h', dom: 'd', requests: 'r', console: 'c' }) }) };
Module._load = function (req, ...a) { if (req === 'playwright') return { chromium: {} }; if (req === './run-one') return fake; return load.call(this, req, ...a); };`);
function runJs(name, stubFile, modes, extra = [], env = {}) {
  const out = path.join(TMP, name);
  const p = cp.spawnSync(process.execPath, ['-r', stubFile, path.join(__dirname, '../harness/run.js'), '--pages', 'static', '--modes', modes, '--runs', '2', '--out', out,
    '--har', harDir, '--tryout-runs', '2', '--tryout-out', path.join(out + '-tryout.json'), ...extra], { encoding: 'utf8', env: { ...process.env, ...env } });
  return { status: p.status, stderr: p.stderr, stdout: p.stdout, tryout: path.join(out + '-tryout.json'), long: fs.existsSync(path.join(out, 'runs.jsonl')) };
}
{ // a recording file removed: every try fails with ENOENT; the old rule (every try failed the same way) left the cell out
  const r = runJs('enoent', BROWSER_OPENS, '2o');
  assert.strictEqual(r.status, 1, r.stdout + r.stderr);
  assert.match(r.stderr, /tryout: the run stops: 1 long cell\(s\) where neither every try passed nor every try stalled: static\|2o\|r1 \(2 tries: error 2; first reason: ENOENT: no such file or directory/);
  assert.strictEqual(r.long, false);
  pass('run.js: a removed recording file stops the run after the tryout, naming the cell and its counts per kind');
}
{ // every replay cell fails at browser launch: the same way every time, and still not a reason to leave a cell out
  const r = runJs('launch', LAUNCH_FAILS, '2o,2ot');
  assert.strictEqual(r.status, 1, r.stdout + r.stderr);
  assert.match(r.stderr, /2 long cell\(s\) .*: static\|2o\|r1 \(2 tries: error 2; first reason: browserType\.launch: .*\); static\|2ot\|r1 \(2 tries: error 2;/);
  assert.strictEqual(r.long, false);
  pass('run.js: every replay cell failing at browser launch stops the run after the tryout');
}
{ // a repeat stops when its left-out cells are not the first run's; with the same ones it goes on to the long cells
  const first = runJs('first', RUN_ONE, '2o,4v', [], { STALLS: 'static|4v|r1' });
  assert.strictEqual(first.status, 0, first.stderr);
  assert.match(first.stdout, /left out: static\|4v\|r1 \(replay: /);
  assert.strictEqual(first.long, true);
  const same = runJs('same', RUN_ONE, '2o,4v', ['--first-tryout', first.tryout], { STALLS: 'static|4v|r1' });
  assert.strictEqual(same.status, 0, same.stderr);
  assert.match(same.stdout, /tryout: the same left-out cells as the first run \(1\)/);
  const differ = runJs('differ', RUN_ONE, '2o,4v', ['--first-tryout', first.tryout], { STALLS: '' });
  assert.strictEqual(differ.status, 1, differ.stdout);
  assert.match(differ.stderr, /the left-out cells differ from the first run's .*: only in the first run: static\|4v\|r1; only in this run: none/);
  assert.strictEqual(differ.long, false);
  pass('run.js: a repeat whose left-out cells differ from the first run\'s stops after the tryout');
}
console.log(`${passed} cases passed`);
