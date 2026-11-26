// Usage (on the host or in the VM; needs only node): node test/analyze-compare.js
// Proves harness/analyze.js end to end on a made-up series written to disk (test/made-up.js): a correct series exits 0
// and writes summary.json with every group's digests, table.md, checks.txt, runs.jsonl and the example files; a series
// whose cell came from one browser session exits 1 with the check in checks.txt. Proves harness/compare.js on two
// summaries: separate series with the same digests say so (exit 0); a different digest is reported as a finding
// (exit 0); two series that share a browser session, or that do not cover the same cells and run counts, are refused
// (exit 1, nothing written). Exits 1 at the first failed case.
const assert = require('assert'), cp = require('child_process'), fs = require('fs'), os = require('os'), path = require('path');
const K = require('../harness/checks');
const M = require('./made-up');
const TMP = fs.mkdtempSync(path.join(os.tmpdir(), 'ba-analyze-'));
process.on('exit', () => fs.rmSync(TMP, { recursive: true, force: true }));
const HARNESS = path.join(__dirname, '..', 'harness');
let passed = 0;
const pass = msg => { passed++; console.log('ok:', msg); };
const node = (script, args) => cp.spawnSync(process.execPath, [path.join(HARNESS, script), ...args], { encoding: 'utf8' });
const read = f => fs.readFileSync(f, 'utf8');

// a series on disk as harness/run.js leaves it: runs.jsonl, and each run's files with the content its hashes name
function writeSeries(name, recs) {
  const dir = path.join(TMP, name);
  for (const r of recs) {
    if (r.error) continue;
    const d = path.join(dir, `${r.page}-${r.variant}`, String(r.run).padStart(3, '0'));
    fs.mkdirSync(d, { recursive: true });
    const shot = r.shot === M.sha(M.shotText(r.page, r.variant)) ? M.shotText(r.page, r.variant) : `other ${r.run}`;
    if (r.shot !== M.sha(shot)) r.shot = M.sha(shot);
    fs.writeFileSync(path.join(d, 'shot.png'), shot); fs.writeFileSync(path.join(d, 'dom.html'), M.domText(r.page));
  }
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(path.join(dir, 'runs.jsonl'), recs.map(r => JSON.stringify(r)).join('\n') + '\n');
  return dir;
}

// --- analyze: a correct series
{ const recs = M.series(5); const c = recs.filter(r => r.page === 'keyframes' && r.variant === 'unstepped'); c[2].shot = 'changed';
  const IN = writeSeries('good', recs), OUT = path.join(TMP, 'good-res');
  const r = node('analyze.js', ['--in', IN, '--out', OUT, '--runs', '5', '--tag', 'quick']);
  assert.strictEqual(r.status, 0, r.stdout + r.stderr);
  assert.ok(!/CHECK FAILED/.test(read(path.join(OUT, 'checks.txt'))));
  const s = JSON.parse(read(path.join(OUT, 'summary.json')));
  const cell = s.cells.find(x => x.page === 'keyframes' && x.variant === 'unstepped');
  assert.deepStrictEqual(cell.stats.shot.groups.map(g => [g.sha256, g.runs, g.sessions]), [[M.sha(M.shotText('keyframes', 'unstepped')), 4, 4], [M.sha('other 2'), 1, 1]]);
  assert.strictEqual(cell.stats.dom.groups[0].sha256, M.sha(M.domText('keyframes')));
  assert.strictEqual(s.sessions.length, 30);
  // the made-up keyframes screenshots differ per variant, the still ones do not
  assert.deepStrictEqual(s.againstControl.map(a => [a.page, a.variant, a.shot, a.dom]),
    [['keyframes', 'commit', false, true], ['keyframes', 'base', false, true], ['still', 'commit', true, true], ['still', 'base', true, true]]);
  assert.match(read(path.join(OUT, 'table.md')), /\| keyframes \| unstepped \| 0 \| 5 \| 4 \/ 4 \/ 2 \| 5 \/ 5 \/ 1 \| 4 \/ 4 \/ 2 \| 2\.500 \(5\) \|/);
  assert.strictEqual(read(path.join(OUT, 'examples', 'keyframes-unstepped', 'g2-size1-run002.png')), 'other 2');
  assert.ok(fs.existsSync(path.join(OUT, 'examples', 'still-base', 'g1-size5-run000.html')));
  assert.strictEqual(read(path.join(OUT, 'runs.jsonl')), read(path.join(IN, 'runs.jsonl')));
  pass('analyze: a correct series exits 0 and writes the digests of every group, the table, the checks and the examples'); }

// --- analyze: a cell run in one browser process
{ const recs = M.series(5); const c = recs.filter(r => r.page === 'still' && r.variant === 'commit'); for (const r of c) r.session = { ...c[0].session };
  const IN = writeSeries('one-session', recs), OUT = path.join(TMP, 'one-session-res');
  const r = node('analyze.js', ['--in', IN, '--out', OUT, '--runs', '5', '--tag', 'quick']);
  assert.strictEqual(r.status, 1);
  assert.match(read(path.join(OUT, 'checks.txt')), /CHECK FAILED: still\|commit: successful runs from 1 browser session\(s\)/);
  pass('analyze: a cell whose runs all came from one browser process exits 1 with the failed check'); }

// --- compare
const summaryDir = (name, recs) => { const d = path.join(TMP, name); fs.mkdirSync(d, { recursive: true });
  fs.writeFileSync(path.join(d, 'summary.json'), JSON.stringify(K.summarize(recs, { runs: 5, tag: 'full' }))); return d; };
const A = summaryDir('a', M.series(5, { boot: 'boot-a' }));
{ const B = summaryDir('b-same', M.series(5, { boot: 'boot-b' })), out = path.join(TMP, 'same.md');
  const r = node('compare.js', ['--a', A, '--b', B, '--out', out]);
  assert.strictEqual(r.status, 0, r.stderr);
  assert.match(read(out), /Signals with the same largest-group digest and the same digests: 18 of 18\./);
  pass('compare: two separate series with the same digests say so'); }
{ const B = summaryDir('b-same-boot', M.series(5, { boot: 'boot-a', offset: 1000 })), out = path.join(TMP, 'same-boot.md');
  assert.strictEqual(node('compare.js', ['--a', A, '--b', B, '--out', out]).status, 0);
  pass('compare: two series in one boot of the VM, in different processes, are separate series'); }
{ const recs = M.series(5, { boot: 'boot-b' }); for (const r of recs) if (r.page === 'keyframes' && r.variant === 'commit') r.shot = M.sha('another frame');
  const B = summaryDir('b-diff', recs), out = path.join(TMP, 'diff.md');
  const r = node('compare.js', ['--a', A, '--b', B, '--out', out]);
  assert.strictEqual(r.status, 0, r.stderr);
  const md = read(out);
  assert.match(md, /: 16 of 18\./);
  assert.match(md, /\| keyframes \| commit \| 0 → 0 \| differs \/ 1 against 1, 0 shared \| same \/ same \| differs \/ 1 against 1, 0 shared \|/);
  pass('compare: a different digest is reported per cell and signal, as a finding'); }
{ const recs = M.series(5, { boot: 'boot-b' }); recs[3].session = { ...M.series(5, { boot: 'boot-a' })[3].session };
  const B = summaryDir('b-shared', recs), out = path.join(TMP, 'shared.md');
  const r = node('compare.js', ['--a', A, '--b', B, '--out', out]);
  assert.strictEqual(r.status, 1);
  assert.match(r.stderr, /the two series share 1 browser session\(s\), so they are not separate series: boot-a:1003:50003/);
  assert.ok(!fs.existsSync(out));
  pass('compare: two series that share a browser session are refused, nothing written'); }
{ const B = summaryDir('b-short', M.series(5, { boot: 'boot-b' }).filter(r => !(r.page === 'still' && r.variant === 'base' && r.run === 4))), out = path.join(TMP, 'short.md');
  const r = node('compare.js', ['--a', A, '--b', B, '--out', out]);
  assert.strictEqual(r.status, 1);
  assert.match(r.stderr, /do not cover the same cells with the same run counts: still\|base \(5 against 4\)/);
  assert.ok(!fs.existsSync(out));
  pass('compare: two series with different run counts are refused, nothing written'); }

console.log(`analyze and compare tests: ${passed} passed`);
