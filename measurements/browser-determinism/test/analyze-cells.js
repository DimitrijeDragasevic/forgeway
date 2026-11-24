// Usage (on the host or in the VM; needs node and diff): node test/analyze-cells.js
// Proves analyze.js's verdict on a made-up full run, no browser: a run whose only gap is a cell the tryout left out
// (every try failed the same way) is accepted and reports that cell on its own row; a missing cell the tryout did not
// leave out rejects the run; a cell whose failures are not uniform goes to its long cell and is judged by the
// failure-rate check. Exits 1 at the first failed case.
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

const pages = Object.keys(L.PAGES), N = L.FULL_RUNS;
const recordings = { visits: 40, pages: Object.fromEntries(pages.map(p => [p, p === 'app'
  ? { classes: { none: 30, R: 0, X: 10, 'R+X': 0 }, chosen: [{ rec: 'r1', class: 'none' }, { rec: 'r2', class: 'X' }] }
  : { classes: { none: 40, R: 0, X: 0, 'R+X': 0 }, chosen: [{ rec: 'r1', class: 'none' }] }])) };
const gap = (build, recording) => ({ build, recording, gapMs: L.RELEASE_GAP_MS, runs: 200, failed: 0, failures: [], consumedInReleaseOrder: 200, releasedInRecordedOrder: 200 });
const controls = { gapSeries: ['full', 'shell'].flatMap(b => ['r1', 'made-up'].map(r => gap(b, r))) };
const cells = C.cellsOf(recordings, pages, L.MODE_KEYS);
const STALL = 'replay: GET http://127.0.0.1:8080/app/learn.json not released after 5000 ms';
const isExcluded = c => c.page === 'app' && c.rec === 'r2' && L.MODES[c.mode].vt;   // the cells the tryout leaves out
const tryout = { runs: 3, cells: C.judgeTryout(cells, Object.fromEntries(cells.filter(c => c.rec !== 'live').map(c =>
  [C.cellId(c), [0, 1, 2].map(run => ({ ...c, run, ...(isExcluded(c) ? { error: STALL } : { shot: 'h' }) }))]))) };

// one made-up full run: every cell the tryout did not leave out, N runs each; mode 1 and 1s vary as each page is built to
function fixture(name, { drop = [], failures = {} } = {}) {
  const dir = path.join(TMP, name), IN = path.join(dir, 'out'), OUT = path.join(dir, 'res');
  fs.mkdirSync(path.join(OUT, 'har'), { recursive: true }); fs.mkdirSync(IN, { recursive: true });
  fs.writeFileSync(path.join(OUT, 'har', 'recordings.json'), JSON.stringify(recordings));
  fs.writeFileSync(path.join(OUT, 'tryout.json'), JSON.stringify(tryout));
  fs.writeFileSync(path.join(OUT, 'controls.json'), JSON.stringify(controls));
  const rows = [];
  for (const c of C.expectedCells(cells, tryout.cells)) {
    if (drop.includes(C.cellId(c))) continue;
    const base = c.rec === 'live';
    for (let run = 0; run < N; run++) {
      if (run < (failures[C.cellId(c)] || 0)) { rows.push({ ...c, run, error: 'page did not load: empty body' }); continue; }
      const v = sig => (base && L.PAGES[c.page].varies.includes(sig) ? `${sig}-${run % 2}` : sig);
      const r = { ...c, run, shot: v('shot'), dom: v('dom'), requests: v('requests'), console: v('console') };
      if (base) { // the files analyze reads for a signal that varies: examples and the tolerant screenshot column
        const d = path.join(IN, `${c.page}-${c.mode}-${c.rec}`, String(run).padStart(3, '0')); fs.mkdirSync(d, { recursive: true });
        for (const [f, s] of [['shot.png', 'shot'], ['dom.html', 'dom'], ['requests.txt', 'requests'], ['console.txt', 'console']]) fs.writeFileSync(path.join(d, f), r[s] + '\n');
      }
      rows.push(r);
    }
  }
  fs.writeFileSync(path.join(IN, 'runs.jsonl'), rows.map(r => JSON.stringify(r)).join('\n') + '\n');
  const p = cp.spawnSync(process.execPath, ['-r', STUB, path.join(__dirname, '../harness/analyze.js'), '--in', IN, '--out', OUT, '--runs', String(N), '--tag', 'full'], { encoding: 'utf8' });
  const read = f => fs.readFileSync(path.join(OUT, f), 'utf8');
  return { status: p.status, stderr: p.stderr, checks: p.status === null || !fs.existsSync(path.join(OUT, 'checks.txt')) ? '' : read('checks.txt'), table: fs.existsSync(path.join(OUT, 'table.md')) ? read('table.md') : '' };
}
const failedLines = r => r.checks.split('\n').filter(l => l.startsWith('CHECK FAILED'));

{ // the cells the tryout left out are absent: the run is accepted, and they are reported on their own row
  const r = fixture('complete');
  assert.strictEqual(r.status, 0, r.stderr + failedLines(r).join('\n'));
  assert.match(r.checks, /check ok: full run has the \d+ cells .* less the 4 excluded after the tryout/);
  assert.match(r.checks, /excluded after the tryout \(all 3 tries failed the same way\): app mode 4v recording r2 \(class X\)/);
  assert.match(r.table, /\| app \| r2 \(X\) \| 4v, 4, 5, 5h \| replay: GET .*learn\.json not released after 5000 ms \| 10 of 40 \|/);
  assert.match(r.table, /\| app \| 4v \| r1 \(none\) \| 100 \(0\) \|/);
  pass('a run missing only the cells the tryout left out is accepted, and the left-out pair has its own row');
}
{ // a cell missing that the tryout did not leave out rejects the run
  const r = fixture('missing', { drop: ['app|2os|r2'] });
  assert.strictEqual(r.status, 1);
  assert.deepStrictEqual(failedLines(r).map(l => /missing: (.*)\)$/.exec(l)?.[1]), ['app|2os|r2']);
  pass('a missing cell that the tryout did not leave out rejects the run');
}
{ // failures that were not uniform in the tryout reach the long cell, where the failure-rate check judges them
  const r = fixture('failure-rate', { failures: { 'app|2os|r2': 6, 'app|2os|r1': 5 } });
  assert.strictEqual(r.status, 1);
  assert.deepStrictEqual(failedLines(r), ['CHECK FAILED: app mode 2os recording r2 failed 6 of 100 runs (limit max(1, 5%))']);
  pass('a cell over the failure-rate limit rejects the run; one at the limit does not');
}
console.log(`${passed} cases passed`);
