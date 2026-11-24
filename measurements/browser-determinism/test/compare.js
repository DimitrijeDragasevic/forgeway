// Usage (on the host or in the VM; needs only node): node test/compare.js
// Proves that compare.js states whether the first run and the repeat replayed the same recordings: with the same har/
// files comparison.md says so and the measures are compared (exit 0); with a recording that differs it says the
// recordings differ and exits 1, so a repeat that did not replay the first run's recordings is not accepted. Exits 1
// at the first failed case.
const assert = require('assert'), cp = require('child_process'), fs = require('fs'), os = require('os'), path = require('path');
const TMP = fs.mkdtempSync(path.join(os.tmpdir(), 'compare-'));
process.on('exit', () => fs.rmSync(TMP, { recursive: true, force: true }));
const STUB = path.join(TMP, 'stub.js');
fs.writeFileSync(STUB, `const Module = require('module'), load = Module._load;
Module._load = function (req, ...a) { return req === 'playwright' ? { chromium: {} } : load.call(this, req, ...a); };\n`);
let passed = 0;
const pass = msg => { passed++; console.log('ok:', msg); };

const st = (first, largest, distinct) => Object.fromEntries(['shot', 'dom', 'requests', 'console', 'all'].map(c => [c, { first, largest, distinct }]));
const summary = (n) => [{ page: 'app', mode: '4v', rec: 'r1', class: 'none', runs: 100, failed: 0, stats: st(n, n, 1) }, { page: 'app', mode: '1s', rec: 'live', class: null, runs: 100, failed: 0, stats: st(100, 100, 1) }];
function run(name, firstHar, repeatHar) {
  const d = path.join(TMP, name), w = (f, s) => { fs.mkdirSync(path.dirname(path.join(d, f)), { recursive: true }); fs.writeFileSync(path.join(d, f), s); };
  w('first/summary.json', JSON.stringify(summary(100))); w('repeat/summary.json', JSON.stringify(summary(97)));
  for (const [f, s] of Object.entries(firstHar)) w('first/har/' + f, s);
  for (const [f, s] of Object.entries(repeatHar)) w('repeat/har/' + f, s);
  const p = cp.spawnSync(process.execPath, ['-r', STUB, path.join(__dirname, '../harness/compare.js'), '--first', path.join(d, 'first/summary.json'), '--repeat', path.join(d, 'repeat/summary.json'),
    '--first-har', path.join(d, 'first/har'), '--repeat-har', path.join(d, 'repeat/har'), '--out', path.join(d, 'comparison.md')], { encoding: 'utf8' });
  return { status: p.status, md: fs.readFileSync(path.join(d, 'comparison.md'), 'utf8') };
}
const HAR = { 'recordings.json': '{"visits":40}', 'app/r1.har': '{"log":{}}' };
{
  const r = run('same', HAR, HAR);
  assert.strictEqual(r.status, 0, r.md);
  assert.match(r.md, /^Recordings: the same in both runs \(SHA-256 over the 2 files of har\/: [0-9a-f]{64}\)/m);
  assert.match(r.md, /\| app \| 4v \| r1 \(none\) \| 0 → 0 \| 100 \/ 100 \/ 1 → 97 \/ 97 \/ 1 \|/);
  pass('the same recordings: stated with their hash, and the cells are compared');
}
{
  const r = run('differ', HAR, { ...HAR, 'app/r1.har': '{"log":{"x":1}}' });
  assert.strictEqual(r.status, 1);
  assert.match(r.md, /^RECORDINGS DIFFER \(SHA-256 over the files of har\/: first run [0-9a-f]{64} over 2 files, repeat [0-9a-f]{64} over 2\)/m);
  const moved = run('renamed', HAR, { 'recordings.json': HAR['recordings.json'], 'app/r2.har': HAR['app/r1.har'] });
  assert.strictEqual(moved.status, 1);
  pass('a recording that differs in content or name: stated, and compare.js exits 1');
}
console.log(`${passed} cases passed`);
