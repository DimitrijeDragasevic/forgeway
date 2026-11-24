// Usage (on the host or in the VM; needs only node): node test/compare.js
// Proves compare.js's verdict on a made-up first run and repeat: with the first run's recordings (checked against its
// har-hash.json) and the same left-out cells, comparison.md says so, lists the cells left out in both runs and compares
// the measures (exit 0); a changed recording, different left-out cells (each run's listed, a cell left out only in the
// first run or only in the repeat), or a cell with a different run count or missing
// from one run each make it exit 1 with the reason in comparison.md. Exits 1 at the first failed case.
const assert = require('assert'), cp = require('child_process'), fs = require('fs'), os = require('os'), path = require('path');
const TMP = fs.mkdtempSync(path.join(os.tmpdir(), 'compare-'));
process.on('exit', () => fs.rmSync(TMP, { recursive: true, force: true }));
const STUB = path.join(TMP, 'stub.js');
fs.writeFileSync(STUB, `const Module = require('module'), load = Module._load;
Module._load = function (req, ...a) { return req === 'playwright' ? { chromium: {} } : load.call(this, req, ...a); };\n`);
const Module = require('module'), load = Module._load;
Module._load = function (req, ...a) { return req === 'playwright' ? { chromium: {} } : load.call(this, req, ...a); };
const { hashDir } = require('../harness/recordings');
let passed = 0;
const pass = msg => { passed++; console.log('ok:', msg); };

const st = (first, largest, distinct) => Object.fromEntries(['shot', 'dom', 'requests', 'console', 'all'].map(c => [c, { first, largest, distinct }]));
const cell = (mode, rec, cls, n, runs = 100) => ({ page: 'app', mode, rec, class: cls, runs, failed: 0, stats: st(n, n, 1) });
const summary = (n, runs) => [cell('4v', 'r1', 'none', n, runs), cell('1s', 'live', null, 100)];
const left = (...recs) => ({ runs: 3, cells: [{ page: 'app', mode: '4v', rec: 'r1', class: 'none', long: true, tried: 'passed' },
  ...recs.map(rec => ({ page: 'app', mode: '4v', rec, class: 'X', long: true, tried: 'stalled' }))] });
const HAR = { 'recordings.json': JSON.stringify({ pages: { app: { orders: [{ rec: 'r1' }, { rec: 'r2' }] } } }), 'app/r1.har': '{"log":{}}', 'app/r2.har': '{"log":{"x":2}}' };
// a first run and a repeat: the repeat's har/ is the first run's unless repeatHar is given
function run(name, { repeatHar = HAR, repeatSummary = summary(97), repeatTryout = left('r2') } = {}) {
  const d = path.join(TMP, name), w = (f, s) => { fs.mkdirSync(path.dirname(path.join(d, f)), { recursive: true }); fs.writeFileSync(path.join(d, f), s); };
  for (const [f, s] of Object.entries(HAR)) w('first/har/' + f, s);
  w('first/har-hash.json', JSON.stringify(hashDir(path.join(d, 'first/har'))));
  w('first/summary.json', JSON.stringify(summary(100))); w('first/tryout.json', JSON.stringify(left('r2')));
  for (const [f, s] of Object.entries(repeatHar)) w('repeat/har/' + f, s);
  w('repeat/summary.json', JSON.stringify(repeatSummary)); w('repeat/tryout.json', JSON.stringify(repeatTryout));
  const p = cp.spawnSync(process.execPath, ['-r', STUB, path.join(__dirname, '../harness/compare.js'), '--first', path.join(d, 'first'), '--repeat', path.join(d, 'repeat'), '--out', path.join(d, 'comparison.md')], { encoding: 'utf8' });
  return { status: p.status, stderr: p.stderr, md: fs.readFileSync(path.join(d, 'comparison.md'), 'utf8') };
}
{
  const r = run('same');
  assert.strictEqual(r.status, 0, r.stderr + r.md);
  assert.match(r.md, /^Recordings: the first run's\. Every recording named in recordings\.json is present, and each of the 3 files of the repeat's har\/ has the SHA-256 the first run recorded in har-hash\.json \(over all: [0-9a-f]{64}\)\.$/m);
  assert.match(r.md, /^Cells left out after the tryout in both runs \(every try stalled\): app 4v r2\.$/m);
  assert.match(r.md, /\| app \| 4v \| r1 \(none\) \| 0 → 0 \| 100 \/ 100 \/ 1 → 97 \/ 97 \/ 1 \|/);
  pass('the first run\'s recordings and the same left-out cells: stated, and the cells are compared');
}
{
  const r = run('changed', { repeatHar: { ...HAR, 'app/r1.har': '{"log":{"x":1}}' } });
  assert.strictEqual(r.status, 1);
  assert.match(r.md, /^RECORDINGS ARE NOT THE FIRST RUN'S: changed: app\/r1\.har; the replay cells are not comparable\.$/m);
  pass('a changed recording: stated, and compare.js exits 1');
}
{
  const r = run('left-out', { repeatTryout: left() });
  assert.strictEqual(r.status, 1);
  assert.match(r.md, /^LEFT-OUT CELLS DIFFER: first run: app 4v r2; repeat: none; only in the first run: app 4v r2; only in the repeat: none\.$/m);
  // a cell left out only in the repeat counts too, and each run's list is its own
  const m = run('left-out-repeat', { repeatTryout: left('r2', 'r3') });
  assert.strictEqual(m.status, 1);
  assert.match(m.md, /^LEFT-OUT CELLS DIFFER: first run: app 4v r2; repeat: app 4v r2, app 4v r3; only in the first run: none; only in the repeat: app 4v r3\.$/m);
  pass('different left-out cells, in either run: each run\'s list stated, and compare.js exits 1');
}
{
  const r = run('run-count', { repeatSummary: summary(97, 99) });
  assert.strictEqual(r.status, 1);
  assert.match(r.md, /^NOT COMPARED \(missing from one run, or a different number of runs\): app 4v r1$/m);
  assert.match(r.md, /^Cells compared: 1\./m);
  const m = run('missing', { repeatSummary: summary(97).slice(0, 1) });
  assert.strictEqual(m.status, 1);
  assert.match(m.md, /^NOT COMPARED .*: app 1s live$/m);
  pass('a cell with a different run count, or missing from one run, is not compared, and compare.js exits 1');
}
console.log(`${passed} cases passed`);
