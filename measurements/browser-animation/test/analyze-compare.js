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
// the build analyze.js is given; the browser version it takes from the records (made-up.js BROWSER)
const BUILD = { sources: 'a'.repeat(64), node: 'v22.11.0', playwright: '1.65.1', browser: M.BROWSER };
const BUILD_ARGS = Object.entries(BUILD).filter(([k]) => k !== 'browser').flatMap(([k, v]) => ['--' + k, v]);
const analyze = (IN, OUT, extra = BUILD_ARGS) => node('analyze.js', ['--in', IN, '--out', OUT, '--runs', '5', '--tag', 'quick', ...extra]);

// a series on disk as harness/run.js leaves it: runs.jsonl, and each run's files with the content its hashes name. A
// record's screenshot is its shotText when set, else the made-up one when its hash is that one's, else "other <run>".
function writeSeries(name, recs) {
  const dir = path.join(TMP, name);
  for (const r of recs) {
    const shot = r.shotText !== undefined ? r.shotText : r.shot === M.sha(M.shotText(r.page, r.variant)) ? M.shotText(r.page, r.variant) : `other ${r.run}`;
    delete r.shotText;
    if (r.error) continue;
    const d = path.join(dir, `${r.page}-${r.variant}`, String(r.run).padStart(3, '0'));
    fs.mkdirSync(d, { recursive: true });
    r.shot = M.sha(shot);
    fs.writeFileSync(path.join(d, 'shot.png'), shot); fs.writeFileSync(path.join(d, 'dom.html'), M.domText(r.page));
  }
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(path.join(dir, 'runs.jsonl'), recs.map(r => JSON.stringify(r)).join('\n') + '\n');
  return dir;
}

// --- analyze: a correct series
{ const recs = M.series(5); const c = recs.filter(r => r.page === 'keyframes' && r.variant === 'unstepped'); c[2].shot = 'changed';
  const IN = writeSeries('good', recs), OUT = path.join(TMP, 'good-res');
  const r = analyze(IN, OUT);
  assert.strictEqual(r.status, 0, r.stdout + r.stderr);
  assert.ok(!/CHECK FAILED/.test(read(path.join(OUT, 'checks.txt'))));
  const s = JSON.parse(read(path.join(OUT, 'summary.json')));
  const cell = s.cells.find(x => x.page === 'keyframes' && x.variant === 'unstepped');
  assert.deepStrictEqual(cell.stats.shot.groups.map(g => [g.sha256, g.runs, g.sessions]), [[M.sha(M.shotText('keyframes', 'unstepped')), 4, 4], [M.sha('other 2'), 1, 1]]);
  assert.strictEqual(cell.stats.dom.groups[0].sha256, M.sha(M.domText('keyframes')));
  assert.strictEqual(s.sessions.length, 30);
  assert.deepStrictEqual(s.build, BUILD);
  assert.match(read(path.join(OUT, 'table.md')), new RegExp(`Build: sources ${BUILD.sources}, Node v22\\.11\\.0, Playwright 1\\.65\\.1, browser Chromium 159`));
  // the made-up keyframes screenshots differ per variant, the still ones do not
  assert.deepStrictEqual(s.againstControl.map(a => [a.page, a.variant, a.shot, a.dom, a.all]),
    [['keyframes', 'commit', 'differs', 'same', 'differs'], ['keyframes', 'base', 'differs', 'same', 'differs'], ['still', 'commit', 'same', 'same', 'same'], ['still', 'base', 'same', 'same', 'same']]);
  assert.match(read(path.join(OUT, 'table.md')), /\| keyframes \| unstepped \| 0 \| 5 \| 4 \/ 4 \/ 2 \| 5 \/ 5 \/ 1 \| 4 \/ 4 \/ 2 \| 2\.500 \(5\) \|/);
  assert.strictEqual(read(path.join(OUT, 'examples', 'keyframes-unstepped', 'g2-size1-run002.png')), 'other 2');
  assert.ok(fs.existsSync(path.join(OUT, 'examples', 'still-base', 'g1-size5-run000.html')));
  assert.strictEqual(read(path.join(OUT, 'runs.jsonl')), read(path.join(IN, 'runs.jsonl')));
  pass('analyze: a correct series exits 0 and writes the digests of every group, the table, the checks and the examples'); }

// --- analyze: a cell run in one browser process
{ const recs = M.series(5); const c = recs.filter(r => r.page === 'still' && r.variant === 'commit'); for (const r of c) r.session = { ...c[0].session };
  const IN = writeSeries('one-session', recs), OUT = path.join(TMP, 'one-session-res');
  const r = analyze(IN, OUT);
  assert.strictEqual(r.status, 1);
  assert.match(read(path.join(OUT, 'checks.txt')), /CHECK FAILED: still\|commit: successful runs from 1 browser session\(s\)/);
  pass('analyze: a cell whose runs all came from one browser process exits 1 with the failed check'); }

// --- analyze: a tie for the largest group names no largest group
{ // the control: every run distinct (five groups of one), its run 0 the screenshot of every base run; a largest group
  // picked by first run would make base "same"
  const recs = M.series(5); const ofCell = v => recs.filter(r => r.page === 'keyframes' && r.variant === v);
  ofCell('unstepped').forEach(r => { r.shotText = `u ${r.run}`; });
  ofCell('base').forEach(r => { r.shotText = 'u 0'; });
  const IN = writeSeries('ties', recs), OUT = path.join(TMP, 'ties-res');
  assert.strictEqual(analyze(IN, OUT).status, 0);
  const s = JSON.parse(read(path.join(OUT, 'summary.json')));
  assert.deepStrictEqual(s.againstControl.filter(a => a.page === 'keyframes').map(a => [a.variant, a.shot, a.dom, a.all]),
    [['commit', 'tie', 'same', 'tie'], ['base', 'tie', 'same', 'tie']]);
  assert.match(read(path.join(OUT, 'table.md')), /\| keyframes \| base \| tie \| same \| tie \|/);
  pass('analyze: a control whose every run is distinct is a tie against each stepped variant, not a match or a difference'); }
{ // the control untied; base in groups of 2, 2 and 1, its first group the control's screenshot
  const recs = M.series(5);
  recs.filter(r => r.page === 'keyframes' && r.variant === 'base').forEach(r => { r.shotText = r.run < 2 ? M.shotText('keyframes', 'unstepped') : `b ${Math.floor(r.run / 2)}`; });
  const IN = writeSeries('ties-base', recs), OUT = path.join(TMP, 'ties-base-res');
  assert.strictEqual(analyze(IN, OUT).status, 0);
  const s = JSON.parse(read(path.join(OUT, 'summary.json')));
  assert.deepStrictEqual(s.againstControl.filter(a => a.page === 'keyframes').map(a => [a.variant, a.shot]), [['commit', 'differs'], ['base', 'tie']]);
  pass('analyze: a stepped variant with two groups of the largest size is a tie against the control'); }

// --- analyze: the browser version is the one the runs recorded from the browser each launched
{ const recs = M.series(5); recs.find(r => r.page === 'still' && r.variant === 'commit' && r.run === 3).browser = 'Chromium 160.0.1.0';
  const IN = writeSeries('two-browsers', recs), OUT = path.join(TMP, 'two-browsers-res');
  assert.strictEqual(analyze(IN, OUT, [...BUILD_ARGS, '--browser', M.BROWSER]).status, 1);
  const s = JSON.parse(read(path.join(OUT, 'summary.json')));
  assert.strictEqual(s.build.browser, null);
  assert.match(read(path.join(OUT, 'checks.txt')), /CHECK FAILED: the runs launched 2 browser versions, not one/);
  assert.match(read(path.join(OUT, 'table.md')), /browser not one version \(checks\.txt\)\./);
  const r = node('compare.js', ['--a', OUT, '--b', OUT, '--out', path.join(TMP, 'two-browsers.md')]);
  assert.strictEqual(r.status, 1); assert.match(r.stderr, /a series does not record its build/);
  pass('analyze: runs of two browser versions record no browser version (a --browser argument is ignored), fail the check, and compare refuses the series'); }

// --- analyze: the build must be given
{ const IN = writeSeries('no-build', M.series(5)), OUT = path.join(TMP, 'no-build-res');
  assert.notStrictEqual(analyze(IN, OUT, BUILD_ARGS.slice(2)).status, 0);
  assert.notStrictEqual(analyze(IN, OUT, ['--sources', 'abc', ...BUILD_ARGS.slice(2)]).status, 0);
  assert.ok(!fs.existsSync(path.join(OUT, 'summary.json')));
  pass('analyze: a series without its sources hash, or with one that is not a SHA-256, is not summarised'); }

// --- compare
const summaryDir = (name, recs, build = BUILD) => { const d = path.join(TMP, name); fs.mkdirSync(d, { recursive: true });
  const s = { ...K.summarize(recs, { runs: 5, tag: 'full' }), ...(build ? { build } : {}) };
  fs.writeFileSync(path.join(d, 'summary.json'), JSON.stringify(s)); return d; };
const compare = (B, name) => { const out = path.join(TMP, name + '.md'); return { out, ...node('compare.js', ['--a', A, '--b', B, '--out', out]) }; };
const refused = (r, re, msg) => { assert.strictEqual(r.status, 1, r.stdout); assert.match(r.stderr, re); assert.ok(!fs.existsSync(r.out)); pass(msg); };
const A = summaryDir('a', M.series(5, { boot: 'boot-a' }));
{ const r = compare(summaryDir('b-same', M.series(5, { boot: 'boot-b' })), 'same');
  assert.strictEqual(r.status, 0, r.stderr);
  const md = read(r.out);
  assert.match(md, /Signals with the same largest-group digest and the same digests: 18 of 18\. Signals with a tie for the largest group: 0\./);
  assert.match(md, /Boots: different\. A ran in boot boot-a and B in boot boot-b of the VM, so this is a comparison across boots\./);
  assert.match(md, new RegExp(`Build of both: sources ${BUILD.sources}, Node v22\\.11\\.0, Playwright 1\\.65\\.1, browser Chromium 159`));
  pass('compare: two series of different boots with the same digests say so, and that the comparison is across boots'); }
{ const r = compare(summaryDir('b-same-boot', M.series(5, { boot: 'boot-a', offset: 1000 })), 'same-boot');
  assert.strictEqual(r.status, 0, r.stderr);
  assert.match(read(r.out), /Boots: not different\. The two series share boot boot-a of the VM, so this is not a comparison across boots/);
  pass('compare: two series in one boot of the VM, in different processes, are compared and said not to be across boots'); }
{ const recs = M.series(5, { boot: 'boot-b' }); for (const r of recs) if (r.page === 'keyframes' && r.variant === 'commit') r.shot = M.sha('another frame');
  const r = compare(summaryDir('b-diff', recs), 'diff');
  assert.strictEqual(r.status, 0, r.stderr);
  const md = read(r.out);
  assert.match(md, /: 16 of 18\./);
  assert.match(md, /\| keyframes \| commit \| 0 → 0 \| differs \/ 1 against 1, 0 shared \| same \/ same \| differs \/ 1 against 1, 0 shared \|/);
  pass('compare: a different digest is reported per cell and signal, as a finding'); }
{ // B's keyframes|commit in groups of 2, 2 and 1, the first of them A's screenshot: a tie, not "same"
  const recs = M.series(5, { boot: 'boot-b' });
  for (const r of recs) if (r.page === 'keyframes' && r.variant === 'commit' && r.run >= 2) r.shot = M.sha(`b ${Math.floor(r.run / 2)}`);
  const r = compare(summaryDir('b-tie', recs), 'tie');
  assert.strictEqual(r.status, 0, r.stderr);
  const md = read(r.out);
  assert.match(md, /: 16 of 18\. Signals with a tie for the largest group: 2\./);
  assert.match(md, /\| keyframes \| commit \| 0 → 0 \| tie \/ 1 against 3, 1 shared \| same \/ same \| tie \/ 1 against 3, 1 shared \|/);
  pass('compare: a tie for the largest group is reported as a tie, not as the same or a different digest'); }
refused(compare(summaryDir('b-sources', M.series(5, { boot: 'boot-b' }), { ...BUILD, sources: 'b'.repeat(64) }), 'sources'),
  new RegExp(`not made from the same build: sources ${'a'.repeat(64)} against ${'b'.repeat(64)}`),
  'compare: two series of different sources (as a changed constant would make them) are refused, nothing written');
refused(compare(summaryDir('b-browser', M.series(5, { boot: 'boot-b' }), { ...BUILD, browser: 'Chromium 160.0.1.0', playwright: '1.66.0' }), 'browser'),
  /not made from the same build: playwright 1\.65\.1 against 1\.66\.0; browser Chromium 159\.0\.8154\.6 against Chromium 160\.0\.1\.0/,
  'compare: two series of different Playwright and browser builds are refused, nothing written');
refused(compare(summaryDir('b-no-build', M.series(5, { boot: 'boot-b' }), null), 'no-build'), /a series does not record its build/,
  'compare: a series that does not record its build is refused, nothing written');
{ const recs = M.series(5, { boot: 'boot-b' }); recs[3].session = { ...M.series(5, { boot: 'boot-a' })[3].session };
  refused(compare(summaryDir('b-shared', recs), 'shared'), /the two series share 1 browser session\(s\), so they are not separate series: boot-a:1003:50003/,
    'compare: two series that share a browser session are refused, nothing written'); }
refused(compare(summaryDir('b-short', M.series(5, { boot: 'boot-b' }).filter(r => !(r.page === 'still' && r.variant === 'base' && r.run === 4))), 'short'),
  /do not cover the same cells with the same run counts: still\|base \(5 against 4\)/,
  'compare: two series with different run counts are refused, nothing written');

console.log(`analyze and compare tests: ${passed} passed`);
