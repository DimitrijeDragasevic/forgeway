// Usage (on the host or in the VM; needs node and diff): node test/analyze-cells.js
// Proves analyze.js's verdict on a made-up full run, no browser, one check per case: the cells the tryout left out
// (every try stalled; modes 4v, 4 and 5 only) are absent and the run is accepted, with their own row and the spread
// over recordings in table.md (its range from the largest group, a row only for a page and mode with two measured
// recordings, the left-out ones named and not counted); a tryout with a long cell that is neither measured nor left out,
// a missing cell, a cell not expected, a cell short of runs, a full run asking for other
// than 100 runs per cell, a failed release-gap series, a page that did not vary in its no-control mode, and a cell over
// the failure-rate limit each reject it. Exits 1 at the first failed case.
const assert = require('assert'), cp = require('child_process'), fs = require('fs'), os = require('os'), path = require('path');
const TMP = fs.mkdtempSync(path.join(os.tmpdir(), 'analyze-cells-'));
process.on('exit', () => fs.rmSync(TMP, { recursive: true, force: true }));
// analyze.js loads playwright (through lib.js) and pngjs; a stand-in for each, loaded before it with node -r
const STUB = path.join(TMP, 'stub.js');
fs.writeFileSync(STUB, `const Module = require('module'), load = Module._load;
const png = { width: 1, height: 1, data: Buffer.alloc(4) };
Module._load = function (req, ...a) {
  if (req === 'playwright') return { chromium: {} };
  if (req === 'pngjs') return { PNG: Object.assign(function () { return { ...png, data: Buffer.alloc(4) }; }, { sync: { read: () => png, write: () => Buffer.alloc(1) } }) };
  return load.call(this, req, ...a);
};\n`);
const Module = require('module'), load = Module._load;
Module._load = function (req, ...a) { return req === 'playwright' ? { chromium: {} } : load.call(this, req, ...a); };
const L = require('../harness/lib');
const C = require('../harness/cells');
let passed = 0;
const pass = msg => { passed++; console.log('ok:', msg); };

const pages = Object.keys(L.PAGES);
const orders = recs => recs.map(([rec, cls, count]) => ({ rec, class: cls, count, visits: [0], order: [], features: [] }));
const recordings = { visits: 40, pages: Object.fromEntries(pages.map(p => [p, p === 'app'
  ? { classes: { none: 30, R: 0, X: 10, 'R+X': 0 }, chosen: [{ rec: 'r1', class: 'none' }, { rec: 'r2', class: 'X' }, { rec: 'r3', class: 'none' }], orders: orders([['r1', 'none', 25], ['r2', 'X', 10], ['r3', 'none', 5]]) }
  : { classes: { none: 40, R: 0, X: 0, 'R+X': 0 }, chosen: [{ rec: 'r1', class: 'none' }], orders: orders([['r1', 'none', 40]]) }])) };
const gap = (build, recording) => ({ build, recording, gapMs: L.RELEASE_GAP_MS, runs: 200, failed: 0, failures: [], consumedInReleaseOrder: 200, releasedInRecordedOrder: 200 });
const controls = { gapSeries: ['full', 'shell'].flatMap(b => ['r1', 'made-up'].map(r => gap(b, r))) };
const cells = C.cellsOf(recordings, pages, L.MODE_KEYS);
const STALL = 'replay: GET http://127.0.0.1:8080/app/learn.json not released after 5000 ms';
// the cells whose tries all stall: app's X recording in the modes that hold answers in recorded order under virtual time
const stalls = c => c.page === 'app' && c.rec === 'r2' && C.STALL_MODES.includes(c.mode);
const tried = C.tryCells(recordings, pages, L.MODE_KEYS);
// bad: cells whose every try fails in another way than the stall (both sets), which stops the run
const tryoutOf = (bad = []) => ({ runs: 3, cells: C.judgeTryout(tried, Object.fromEntries(tried.map(c =>
  [C.cellId(c), [0, 1, 2].map(run => ({ ...c, run, ...(bad.includes(C.cellId(c)) ? { error: 'page did not load: empty body', errorKind: 'error' }
    : stalls(c) ? { error: STALL, errorKind: 'stall' } : { shot: 'h' }) }))]))) });
const tryout = tryoutOf();

// one made-up full run: every cell the tryout did not leave out, N runs each; mode 1 and 1s vary as each page is built
// to. drop: cells left out; extra: cells added; short: { cell: runs }; failures: { cell: failed runs }; flat: no variation;
// odd: cells whose run 0 has a screenshot unlike the other runs'; tried: the tryout.json; tag: analyze.js --tag.
function fixture(name, { N = L.FULL_RUNS, drop = [], extra = [], short = {}, failures = {}, flat = false, odd = [], tried = tryout, gaps = controls, tag = 'full' } = {}) {
  const dir = path.join(TMP, name), IN = path.join(dir, 'out'), OUT = path.join(dir, 'res');
  fs.mkdirSync(path.join(OUT, 'har'), { recursive: true }); fs.mkdirSync(IN, { recursive: true });
  fs.writeFileSync(path.join(OUT, 'har', 'recordings.json'), JSON.stringify(recordings));
  fs.writeFileSync(path.join(OUT, 'tryout.json'), JSON.stringify(tried));
  fs.writeFileSync(path.join(OUT, 'controls.json'), JSON.stringify(gaps));
  const rows = [];
  for (const c of [...C.expectedCells(cells, tryout.cells), ...extra]) {
    if (drop.includes(C.cellId(c))) continue;
    const base = c.rec === 'live';
    for (let run = 0; run < (short[C.cellId(c)] ?? N); run++) {
      if (run < (failures[C.cellId(c)] || 0)) { rows.push({ ...c, run, error: 'page did not load: empty body', errorKind: 'error' }); continue; }
      const v = sig => (base && !flat && L.PAGES[c.page].varies.includes(sig) ? `${sig}-${run % 2}` : run === 0 && sig === 'shot' && odd.includes(C.cellId(c)) ? 'shot-odd' : sig);
      const r = { ...c, run, shot: v('shot'), dom: v('dom'), requests: v('requests'), console: v('console') };
      if (base || odd.includes(C.cellId(c))) { // the files analyze reads for a signal that varies: examples and the tolerant screenshot column
        const d = path.join(IN, `${c.page}-${c.mode}-${c.rec}`, String(run).padStart(3, '0')); fs.mkdirSync(d, { recursive: true });
        for (const [f, s] of [['shot.png', 'shot'], ['dom.html', 'dom'], ['requests.txt', 'requests'], ['console.txt', 'console']]) fs.writeFileSync(path.join(d, f), r[s] + '\n');
      }
      rows.push(r);
    }
  }
  fs.writeFileSync(path.join(IN, 'runs.jsonl'), rows.map(r => JSON.stringify(r)).join('\n') + '\n');
  const p = cp.spawnSync(process.execPath, ['-r', STUB, path.join(__dirname, '../harness/analyze.js'), '--in', IN, '--out', OUT, '--runs', String(N), '--tag', tag], { encoding: 'utf8' });
  const read = f => fs.readFileSync(path.join(OUT, f), 'utf8');
  return { status: p.status, stderr: p.stderr, checks: p.status === null || !fs.existsSync(path.join(OUT, 'checks.txt')) ? '' : read('checks.txt'), table: fs.existsSync(path.join(OUT, 'table.md')) ? read('table.md') : '' };
}
const failedLines = r => r.checks.split('\n').filter(l => l.startsWith('CHECK FAILED'));
// a rejected run: exit 1 and exactly one failed check, matching re
const rejectedBy = (r, re) => { assert.strictEqual(r.status, 1, r.stderr); const f = failedLines(r); assert.strictEqual(f.length, 1, f.join('\n')); assert.match(f[0], re); };

{ // the cells the tryout left out are absent: the run is accepted, and they are reported on their own row
  const r = fixture('complete');
  assert.strictEqual(r.status, 0, r.stderr + failedLines(r).join('\n'));
  assert.match(r.checks, /check ok: full run has the \d+ cells .* less the 3 left out after the tryout/);
  assert.match(r.checks, /left out after the tryout \(every one of 3 tries ended in the ordered replay's stall\): app mode 4v recording r2 \(class X\)/);
  assert.match(r.table, /\| app \| r2 \(X\) \| 4v, 4, 5 \| replay: GET .*learn\.json not released after 5000 ms \| 10 of 40 \|/);
  assert.match(r.table, /\| app \| 5h \| r2 \(X\) \| 100 \(0\) \|/);
  // spread over recordings: app has three recordings in mode 2's long cells, each with one outcome in every run; in mode
  // 4v two are measured and r2 is left out, which the count names and does not count; a page and mode with one measured
  // recording (every other page; app in mode 5) has no row
  assert.match(r.table, /\| app \| 2 \| 3 \| 3 of 3; 100–100 \| 3 of 3; 100–100 \| 3 of 3; 100–100 \| 3 of 3; 100–100 \| 3 of 3; 100–100 \|/);
  assert.match(r.table, /\| app \| 4v \| 2 \(1 left out, not counted\) \| 2 of 2; 100–100 \|/);
  assert.doesNotMatch(r.table, / of 1; /);
  assert.match(r.table, /\| app \| 4v \| X \| 1 \| 1 \| 0 \| 0 \|/);
  pass('a run missing only the cells left out after the tryout (4v, 4 and 5) is accepted; table.md has their row, the spread and the order series');
}
{ // the spread's range is the size of each recording's largest group, not the number of runs identical to run 0
  const r = fixture('odd-first-run', { odd: ['app|2|r1'] });
  assert.strictEqual(r.status, 0, r.stderr + failedLines(r).join('\n'));
  assert.match(r.table, /\| app \| 2 \| 3 \| 2 of 3; 99–100 \| 3 of 3; 100–100 \| 3 of 3; 100–100 \| 3 of 3; 100–100 \| 2 of 3; 99–100 \|/);
  pass('the spread over recordings ranges over the largest group of each recording, not the runs identical to run 0');
}
{ // a tryout.json with a long cell that every try failed in another way (the run would have stopped) is not accepted
  rejectedBy(fixture('stopped-tryout', { tried: tryoutOf(['app|2os|r1']) }), /^CHECK FAILED: the tryout has no long cell that is neither measured nor left out \(app\|2os\|r1: a failure of another kind than the stall; 3 tries: error 3\)$/);
  pass('a tryout with a long cell that is neither measured nor left out rejects the run');
}
{
  rejectedBy(fixture('missing', { drop: ['app|2os|r2'] }), /missing: app\|2os\|r2\)$/);
  pass('a missing cell that the tryout did not leave out rejects the run');
}
{
  rejectedBy(fixture('extra', { extra: [{ page: 'app', mode: '4v', rec: 'r2', class: 'X' }] }), /not expected: app\|4v\|r2\)$/);
  pass('a cell that is not expected (here one the tryout left out) rejects the run');
}
{
  rejectedBy(fixture('short', { short: { 'slow|2|r1': 99 } }), /^CHECK FAILED: slow mode 2 recording r1 has exactly runs 0\.\.99 \(has 99:/);
  pass('a cell short of one run rejects the run');
}
{
  rejectedBy(fixture('fifty', { N: 50 }), /^CHECK FAILED: full run asks for 100 runs per cell \(asked: 50\)$/);
  pass('a full run with another run count than 100 per cell is rejected');
}
{
  const bad = { gapSeries: controls.gapSeries.map(g => (g.build === 'shell' && g.recording === 'r1' ? { ...g, consumedInReleaseOrder: 199 } : g)) };
  rejectedBy(fixture('gap', { gaps: bad }), /shell build, r1 recording, release gap 5 ms: of 200 runs with a result, .* consumed in release order 199/);
  pass('a release-gap series that did not keep order in every run rejects the run');
}
{
  const r = fixture('flat', { flat: true });
  assert.strictEqual(r.status, 1);
  assert.ok(failedLines(r).length > 0 && failedLines(r).every(l => / mode 1s? varies in /.test(l)), failedLines(r).join('\n'));
  assert.ok(failedLines(r).some(l => l.startsWith('CHECK FAILED: app mode 1 varies in dom (1 distinct values')));
  pass('a page that did not vary where it is built to rejects the run');
}
{ // the same in a quick run (5 runs): a note per signal, which neither fails nor reads as a check
  const r = fixture('flat-quick', { flat: true, N: 5, tag: 'quick' });
  assert.strictEqual(r.status, 0, r.stderr + failedLines(r).join('\n'));
  const notes = r.checks.split('\n').filter(l => l.startsWith('note: '));
  assert.ok(notes.includes('note: app mode 1s shows 1 value in requests over 5 successful runs; a quick run is too few runs to require more than one'), notes.join('\n'));
  assert.strictEqual(notes.length, Object.values(L.PAGES).reduce((n, P) => n + 2 * P.varies.length, 0));
  assert.doesNotMatch(r.checks, / varies in /);
  pass('in a quick run, a page that did not vary where it is built to is noted, and the run is not rejected for it');
}
{ // a quick run with those notes still fails on a check of another kind
  rejectedBy(fixture('flat-quick-failure', { flat: true, N: 5, tag: 'quick', failures: { 'app|2os|r2': 2 } }), /^CHECK FAILED: app mode 2os recording r2 failed 2 of 5 runs \(limit max\(1, 5%\)\)$/);
  pass('in a quick run, the notes on variation do not hide a failed check of another kind');
}
{ // failures reach the long cell, where the failure-rate check judges them
  rejectedBy(fixture('failure-rate', { failures: { 'app|2os|r2': 6, 'app|2os|r1': 5 } }), /^CHECK FAILED: app mode 2os recording r2 failed 6 of 100 runs \(limit max\(1, 5%\)\)$/);
  pass('a cell over the failure-rate limit rejects the run; one at the limit does not');
}
console.log(`${passed} cases passed`);
