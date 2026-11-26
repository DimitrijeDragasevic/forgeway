// Usage: node harness/compare.js --a DIR --b DIR --out comparison.md
// Compares two series by their summary.json (A: the accepted run in results/; B: a later run of the same sources),
// cell by cell (page, variant) and signal by signal (screenshot, serialised page, both): whether the largest groups have
// the same digest (same, differs, tie or n/a: checks.js compareLargest), and whether the two sets of digests are the
// same. A difference is a finding, not a failure. comparison.md also states whether the two series ran in different
// boots of the VM, which is what makes the comparison one across boots.
// The script refuses (exit 1, nothing written) when the two series were not made from the same build (sources hash,
// Node, Playwright and browser versions, as summary.json records them), share a browser session (the same boot, pid and
// start time: they are then not separate series), or do not cover the same cells with the same run counts.
const fs = require('fs'), path = require('path');
const K = require('./checks');
const arg = k => { const i = process.argv.indexOf('--' + k); if (i < 0) throw new Error(`--${k} is required`); return process.argv[i + 1]; };
const load = dir => JSON.parse(fs.readFileSync(path.join(dir, 'summary.json'), 'utf8'));
const A = load(arg('a')), B = load(arg('b'));
const refuse = m => { console.error('not compared: ' + m); process.exit(1); };

const BUILD_KEYS = ['sources', 'node', 'playwright', 'browser'];
if (!A.build || !B.build || BUILD_KEYS.some(k => !A.build[k] || !B.build[k])) refuse(`a series does not record its build (${BUILD_KEYS.join(', ')})`);
const builds = BUILD_KEYS.filter(k => A.build[k] !== B.build[k]);
if (builds.length) refuse(`the two series were not made from the same build: ${builds.map(k => `${k} ${A.build[k]} against ${B.build[k]}`).join('; ')}`);
const shared = A.sessions.filter(k => B.sessions.includes(k));
if (shared.length) refuse(`the two series share ${shared.length} browser session(s), so they are not separate series: ${shared.slice(0, 3).join(', ')}`);
if (!A.sessions.length || !B.sessions.length) refuse('a series names no browser session');
const id = c => `${c.page}|${c.variant}`;
const a = new Map(A.cells.map(c => [id(c), c])), b = new Map(B.cells.map(c => [id(c), c]));
const keys = [...new Set([...a.keys(), ...b.keys()])];
const unmatched = keys.filter(k => !a.has(k) || !b.has(k) || a.get(k).runs !== b.get(k).runs);
if (unmatched.length) refuse(`the series do not cover the same cells with the same run counts: ${unmatched.map(k => `${k} (${a.has(k) ? a.get(k).runs : 'absent'} against ${b.has(k) ? b.get(k).runs : 'absent'})`).join(', ')}`);

// the boot is the first part of a session key (boot:pid:start)
const boots = s => [...new Set(s.sessions.map(k => k.split(':')[0]))].sort();
const bootsA = boots(A), bootsB = boots(B), bootsShared = bootsA.filter(x => bootsB.includes(x));
const bootLine = bootsShared.length === 0
  ? `Boots: different. A ran in boot ${bootsA.join(', ')} and B in boot ${bootsB.join(', ')} of the VM, so this is a comparison across boots.`
  : `Boots: not different. The two series share boot ${bootsShared.join(', ')} of the VM, so this is not a comparison across boots (A: ${bootsA.join(', ')}; B: ${bootsB.join(', ')}).`;

const SIG = [...K.SIGNALS, 'all'];
const digest = (g, s) => (s === 'all' ? `${g.shot}+${g.dom}` : g.sha256);
const digests = (c, s) => c.stats[s].groups.filter(g => !g.failed).map(g => digest(g, s));
let same = 0, ties = 0, total = 0;
const rows = keys.map(k => {
  const x = a.get(k), y = b.get(k);
  const cells = SIG.map(s => {
    total++;
    const dx = digests(x, s), dy = digests(y, s);
    const top = K.compareLargest(x.stats[s], y.stats[s], s), set = dx.length === dy.length && dx.every(d => dy.includes(d));
    if (top === 'same' && set) same++;
    if (top === 'tie') ties++;
    return `${top} / ${set ? 'same' : `${dx.length} against ${dy.length}, ${dx.filter(d => dy.includes(d)).length} shared`}`;
  });
  return `| ${x.page} | ${x.variant} | ${x.failed} → ${y.failed} | ${cells.join(' | ')} |`;
});
const md = [
  `Series A (${A.tag}, ${A.sessions.length} sessions) against series B (${B.tag}, ${B.sessions.length} sessions); no session in both.`,
  `Build of both: sources ${A.build.sources}, Node ${A.build.node}, Playwright ${A.build.playwright}, browser ${A.build.browser}.`,
  bootLine,
  'Each signal: the largest groups (same, differs; tie: a series has two or more groups of the largest size; n/a: a series has no successful run) / the set of digests (failed runs left out).',
  '',
  `Signals with the same largest-group digest and the same digests: ${same} of ${total}. Signals with a tie for the largest group: ${ties}.`,
  '',
  `| page | variant | failed runs | ${SIG.map(s => ({ shot: 'screenshot', dom: 'serialised page', all: 'both' })[s]).join(' | ')} |`,
  `|---|---|---|${SIG.map(() => '---').join('|')}|`,
  ...rows,
].join('\n') + '\n';
fs.writeFileSync(arg('out'), md);
console.log(md);
