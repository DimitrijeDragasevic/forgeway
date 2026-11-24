// Usage (on the host or in the VM; needs only node): node test/tryout.js
// Proves the tryout (cells.js, run.js) with made-up tries and stand-in browsers, no real browser: the outcomes of a
// long cell (every try passed: measured; every try stalled in 4v, 4 or 5: left out; mixed stalls and passes, a failure
// of another kind, no tries, or every try stalled in another mode: the run stops); the second set for a cell with a
// failure of another kind, with the cell judged on the stalls and passes of both sets, what tryout.json keeps of the
// first and table.md's list of the cells tried twice; run.js tryout stopping the run,
// with the reason in its stop file, when a recording file is missing (ENOENT), when every replay cell fails at browser
// launch, and when a cell stalls outside 4v, 4 and 5; a passing second set letting the run go on; a repeat's tryout
// stopping when its left-out cells are not the first run's; run.js long refusing a tryout that stops the run; the cells
// of the order series; and the order series table
// per class. Exits 1 at the first failed case.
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

{ // the outcomes of a long cell, from one set of tries
  const cell = (rec, mode = '4v') => ({ page: 'app', mode, rec, class: 'X', long: true });
  const cs = ['passed', 'stalled', 'mixed', 'some', 'enoent', 'kinds', 'none'].map(r => cell(r)).concat([cell('stalled-2o', '2o')]);
  const [ok, st, mixed, some, enoent, kinds, none, st2o] = cs;
  const unrec = { error: 'replay: request not in the recording: GET http://h/x', errorKind: 'unrecorded' };
  const t = C.judgeTryout(cs, { ...tries(ok, 'ok', 'ok', 'ok'), ...tries(st, STALL, STALL, STALL),
    ...tries(mixed, STALL, 'ok', STALL), ...tries(some, 'ok', { error: 'page did not load: empty body', errorKind: 'error' }, 'ok'),
    ...tries(enoent, ...[0, 1, 2].map(() => ({ error: "ENOENT: no such file or directory, open 'r9.har'", errorKind: 'error' }))),
    ...tries(kinds, STALL, unrec, STALL), ...tries(st2o, STALL, STALL, STALL) });
  assert.deepStrictEqual(t.map(x => [x.rec, x.tried]), [['passed', 'passed'], ['stalled', 'stalled'], ['mixed', 'mixed'], ['some', 'other'], ['enoent', 'other'], ['kinds', 'other'], ['none', 'other'], ['stalled-2o', 'stalled']]);
  assert.deepStrictEqual(t[5].counts, { stall: 2, unrecorded: 1 });
  assert.strictEqual(C.countsText(t[5]), '3 tries: stall 2, unrecorded 1');
  assert.strictEqual(C.countsText(t[6]), '0 tries');
  assert.deepStrictEqual(C.leftOut(t).map(x => x.rec), ['stalled']);
  assert.deepStrictEqual(C.stops(t).map(x => [x.rec, C.stopReason(x)]), [['mixed', 'stalls and passes mixed'], ['some', 'a failure of another kind than the stall'],
    ['enoent', 'a failure of another kind than the stall'], ['kinds', 'a failure of another kind than the stall'], ['none', 'no tries'],
    ['stalled-2o', 'every try stalled, in a mode outside 4v, 4, 5']]);
  // a cell of the order series (not long) is never left out and never stops the run
  const s = C.judgeTryout([{ ...st, long: false }, { ...mixed, long: false }], { ...tries(st, STALL, STALL, STALL), ...tries(mixed, STALL, 'ok', STALL) });
  assert.deepStrictEqual([C.leftOut(s).length, C.stops(s).length], [0, 0]);
  pass('tryout: passed is measured, stalled in 4v/4/5 is left out; mixed, another failure, no tries or a stall in another mode stops the run');
}
{ // a failure of another kind than the stall: a second set; the cell is judged on both; tryout.json keeps the first
  const ERR = { error: 'page did not load: empty body', errorKind: 'error' }, unrec = { error: 'replay: request not in the recording: GET http://h/x', errorKind: 'unrecorded' };
  assert.deepStrictEqual([[STALL, 'ok'], [STALL, STALL], ['ok', ERR], [STALL, unrec], [], undefined].map(rows => C.needsRetry(rows && rows.map(r => (r === 'ok' ? {} : r)))),
    [false, false, true, true, false, false]);
  const cell = rec => ({ page: 'app', mode: '4v', rec, class: 'X', long: true });
  const cs = ['recovers', 'stalls', 'again', 'once'].map(cell), [rec, sta, again, once] = cs;
  const t = C.judgeTryout(cs, { ...tries(rec, 'ok', ERR, 'ok'), ...tries(sta, STALL, unrec, STALL), ...tries(again, ERR, ERR, 'ok'), ...tries(once, 'ok', 'ok', 'ok') },
    { ...tries(rec, 'ok', 'ok', 'ok'), ...tries(sta, STALL, STALL, STALL), ...tries(again, 'ok', unrec, 'ok') });
  assert.deepStrictEqual(t.map(x => [x.rec, x.tried, x.first && x.first.tried]), [['recovers', 'passed', 'other'], ['stalls', 'stalled', 'other'], ['again', 'other', 'other'], ['once', 'passed', undefined]]);
  assert.deepStrictEqual(t[0].first.counts, { passed: 2, error: 1 });
  assert.strictEqual(C.countsText(t[2]), '3 tries: passed 2, unrecorded 1; first set 3 tries: error 2, passed 1');
  assert.deepStrictEqual(C.leftOut(t).map(x => x.rec), ['stalls']);
  assert.deepStrictEqual(C.stops(t).map(x => [x.rec, C.stopReason(x)]), [['again', 'a failure of another kind than the stall in the second set too']]);
  assert.deepStrictEqual(C.triedTwice(t).map(x => x.rec), ['recovers', 'stalls', 'again']);
  // table.md names the cells tried twice, counted against all tried cells
  const md = renderTable([], { tryout: { runs: 3, cells: t }, recordings: { visits: 6, pages: { app: { classes: { X: 1 } } } } });
  assert.match(md, / 3 of the 4 tried cells were tried twice \(tryout\.json, first\): app\|4v\|recovers, app\|4v\|stalls, app\|4v\|again\./);
  pass('tryout: a cell with a failure of another kind is tried a second time, the first set is kept, and table.md lists it');
}
{ // a cell tried twice is judged on the stalls and passes of both sets: the second set never hides what the first showed
  const ERR = { error: 'page did not load: empty body', errorKind: 'error' };
  const cell = rec => ({ page: 'app', mode: '4', rec, class: 'X', long: true });
  const cs = ['stall-then-passes', 'passes-then-stalls', 'stalls-then-stalls', 'errors-then-passes'].map(cell), [a, b, c, d] = cs;
  const t = C.judgeTryout(cs, { ...tries(a, STALL, ERR, 'ok'), ...tries(b, 'ok', 'ok', ERR), ...tries(c, STALL, STALL, ERR), ...tries(d, ERR, ERR, ERR) },
    { ...tries(a, 'ok', 'ok', 'ok'), ...tries(b, STALL, STALL, STALL), ...tries(c, STALL, STALL, STALL), ...tries(d, 'ok', 'ok', 'ok') });
  assert.deepStrictEqual(t.map(x => [x.rec, x.tried]), [['stall-then-passes', 'mixed'], ['passes-then-stalls', 'mixed'], ['stalls-then-stalls', 'stalled'], ['errors-then-passes', 'passed']]);
  assert.deepStrictEqual(C.stops(t).map(x => [x.rec, C.stopReason(x)]), [['stall-then-passes', 'stalls and passes mixed over the two sets'], ['passes-then-stalls', 'stalls and passes mixed over the two sets']]);
  assert.deepStrictEqual(C.leftOut(t).map(x => x.rec), ['stalls-then-stalls']);
  // the same in a mode outside 4v, 4, 5: only stalls over the two sets stops the run
  const o = C.judgeTryout([{ ...c, mode: '2o' }], tries({ ...c, mode: '2o' }, STALL, STALL, ERR), tries({ ...c, mode: '2o' }, STALL, STALL, STALL));
  assert.deepStrictEqual(C.stops(o).map(C.stopReason), ['every try of the two sets that stalled or passed stalled, in a mode outside 4v, 4, 5']);
  pass('tryout: a cell tried twice mixing stalls and passes over the two sets stops the run; only stalls is left out; only passes is measured');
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
  cs.splice(6, 0, cell('4v', 'r7', 'X'));
  const ERR = { error: 'page did not load', errorKind: 'error' };
  const t = C.judgeTryout(cs, Object.assign({}, ...cs.map(c => tries(c, ...(c.class !== 'X' ? ['ok', 'ok'] : c.rec === 'r6' ? [STALL, 'ok'] : c.rec === 'r7' ? [ERR, 'ok'] : [STALL, STALL])))));
  assert.deepStrictEqual(C.stallSeries(t), [
    { page: 'app', mode: '4v', class: 'none', recordings: 2, stalled: 0, passed: 2, mixed: 0, other: 0 },
    { page: 'app', mode: '4v', class: 'R', recordings: 1, stalled: 0, passed: 1, mixed: 0, other: 0 },
    { page: 'app', mode: '4v', class: 'X', recordings: 4, stalled: 2, passed: 0, mixed: 1, other: 1 },
    { page: 'app', mode: '4', class: 'X', recordings: 1, stalled: 1, passed: 0, mixed: 0, other: 0 }]);
  const md = renderTable([], { tryout: { runs: 2, cells: t }, recordings: { visits: 6, pages: {} } });
  const at = md.indexOf('| page | mode | class | recordings | every try stalled | every try passed | stalls and passes | failure of another kind |');
  assert.ok(at > 0);
  assert.deepStrictEqual(md.slice(at).split('\n').slice(2, 6), ['| app | 4v | none | 2 | 0 | 2 | 0 | 0 |', '| app | 4v | R | 1 | 0 | 1 | 0 | 0 |', '| app | 4v | X | 4 | 2 | 0 | 1 | 1 |', '| app | 4 | X | 1 | 1 | 0 | 0 | 0 |']);
  pass('the order series per page, mode and class: every try stalled, every try passed, stalls and passes, a failure of another kind');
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
// every try of every cell passes, except the cells listed in STALLS (comma-separated cell ids), whose tries stall, and
// those in FLAKY, whose first try of the first set fails with an error of another kind
const RUN_ONE = stub('run-one', `const stalls = (process.env.STALLS || '').split(','), flaky = (process.env.FLAKY || '').split(',');
const fake = { runOne: async j => { const id = j.page + '|' + j.mode + '|' + j.rec;
  return { page: j.page, mode: j.mode, rec: j.rec, class: j.class, run: j.run, ...(stalls.includes(id) ? ${JSON.stringify(STALL)}
    : flaky.includes(id) && j.run === 0 && j.outRoot.endsWith('/tryout') ? { error: 'page did not load', errorKind: 'error' } : { shot: 'h', dom: 'd', requests: 'r', console: 'c' }) }; } };
Module._load = function (req, ...a) { if (req === 'playwright') return { chromium: {} }; if (req === './run-one') return fake; return load.call(this, req, ...a); };`);
// run.js tryout, then, as vm/measure.sh does, run.js long only when the tryout did not stop the run
function runJs(name, stubFile, modes, extra = [], env = {}) {
  const out = path.join(TMP, name), tryout = out + '-tryout.json', stopFile = out + '-stopped.txt';
  const node = args => cp.spawnSync(process.execPath, ['-r', stubFile, path.join(__dirname, '../harness/run.js'), ...args, '--pages', 'static', '--modes', modes, '--out', out, '--har', harDir],
    { encoding: 'utf8', env: { ...process.env, ...env } });
  const p = node(['tryout', '--tryout-runs', '2', '--tryout-out', tryout, '--stop-out', stopFile, ...extra]);
  const l = p.status === 0 && node(['long', '--runs', '2', '--tryout', tryout]);
  assert.ok(!l || l.status === 0, l && l.stderr);
  return { status: p.status, stderr: p.stderr, stdout: p.stdout, tryout, stopped: fs.existsSync(stopFile) && fs.readFileSync(stopFile, 'utf8'), long: fs.existsSync(path.join(out, 'runs.jsonl')) };
}
{ // a recording file removed: every try fails with ENOENT; the old rule (every try failed the same way) left the cell out
  const r = runJs('enoent', BROWSER_OPENS, '2o');
  assert.strictEqual(r.status, 1, r.stdout + r.stderr);
  assert.match(r.stderr, /tryout: the run stops: 1 long cell\(s\) neither measured nor left out: static\|2o\|r1 \(a failure of another kind than the stall in the second set too; 2 tries: error 2; first set 2 tries: error 2; first reason: ENOENT: no such file or directory/);
  assert.strictEqual(r.stopped, r.stderr);
  assert.strictEqual(r.long, false);
  pass('run.js: a removed recording file stops the run after the second set of the tryout, naming the cell and its counts per kind in the stop file');
}
{ // every replay cell fails at browser launch: the same way every time, and still not a reason to leave a cell out
  const r = runJs('launch', LAUNCH_FAILS, '2o,2ot');
  assert.strictEqual(r.status, 1, r.stdout + r.stderr);
  assert.match(r.stderr, /2 long cell\(s\) .*: static\|2o\|r1 \(.*; 2 tries: error 2; first set 2 tries: error 2; first reason: browserType\.launch: .*\); static\|2ot\|r1 \(.*; 2 tries: error 2;/);
  assert.strictEqual(r.long, false);
  pass('run.js: every replay cell failing at browser launch stops the run after the tryout');
}
{ // a try that fails once in the first set: the second set passes and the run goes on to the long cells
  const r = runJs('flaky', RUN_ONE, '2o,4v', [], { FLAKY: 'static|2o|r1' });
  assert.strictEqual(r.status, 0, r.stderr);
  assert.match(r.stdout, /tried a second time: static\|2o\|r1; left out: none/);
  const c = JSON.parse(fs.readFileSync(r.tryout, 'utf8')).cells.find(x => x.mode === '2o');
  assert.deepStrictEqual([c.tried, c.counts, c.first.tried, c.first.counts], ['passed', { passed: 2 }, 'other', { error: 1, passed: 1 }]);
  assert.strictEqual(r.long, true);
  pass('run.js: a cell with one failed try passes its second set, tryout.json keeps the first set, and the long cells run');
}
{ // every try of a long cell stalled outside 4v, 4 and 5: the run stops
  const r = runJs('stall-2o', RUN_ONE, '2o', [], { STALLS: 'static|2o|r1' });
  assert.strictEqual(r.status, 1, r.stdout);
  assert.match(r.stopped, /static\|2o\|r1 \(every try stalled, in a mode outside 4v, 4, 5; 2 tries: stall 2/);
  assert.strictEqual(r.long, false);
  pass('run.js: a long cell that stalls outside 4v, 4 and 5 stops the run instead of being left out');
}
{ // run.js long refuses a tryout that stops the run, so no long cell runs on it even when the stop was not acted on
  const r = runJs('stall-2o-long', RUN_ONE, '2o', [], { STALLS: 'static|2o|r1' });
  const l = cp.spawnSync(process.execPath, ['-r', RUN_ONE, path.join(__dirname, '../harness/run.js'), 'long', '--runs', '2', '--tryout', r.tryout, '--pages', 'static', '--modes', '2o', '--out', path.join(TMP, 'stall-2o-long'), '--har', harDir], { encoding: 'utf8' });
  assert.strictEqual(l.status, 1, l.stdout);
  assert.match(l.stderr, /the tryout in .* stops the run; no long cell is run/);
  assert.strictEqual(fs.existsSync(path.join(TMP, 'stall-2o-long', 'runs.jsonl')), false);
  pass('run.js long: a tryout that stops the run is refused and no long cell runs');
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
  assert.match(differ.stopped, /the left-out cells differ from the first run's .*: only in the first run: static\|4v\|r1; only in this run: none/);
  assert.strictEqual(differ.long, false);
  pass('run.js: a repeat whose left-out cells differ from the first run\'s stops after the tryout');
}
console.log(`${passed} cases passed`);
