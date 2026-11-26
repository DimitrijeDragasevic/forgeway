// Usage: node harness/analyze.js --in RUNDIR --out RESULTSDIR --runs N --tag quick|full
//          --sources HASH --node V --playwright V
// Groups the runs of each cell (page, variant) by the exact SHA-256 of the screenshot, of the serialised page and of
// both (nothing masked; a failed run is an outcome of its own), and writes to RESULTSDIR:
//   summary.json  per cell: the measures and every group's digests, runs and sessions (checks.js summarize); per page
//                 and signal, each stepped variant's largest group against the control's (same, differs, tie or n/a:
//                 checks.js compareLargest); every session key; the build (the sources hash run.sh records, the Node
//                 and Playwright versions, and the browser version the runs report from the browser each launched;
//                 null unless every successful run reports one and the same), which compare.js requires to be the
//                 same in both series
//   table.md      the measures as a table
//   checks.txt    every check (checks.js checkSeries)
//   runs.jsonl    the records of the series
//   examples/     per cell, the screenshot and serialised page of the run that opened each of its 3 largest groups
// Exits 1 if any check failed.
const fs = require('fs'), path = require('path');
const L = require('./lib');
const K = require('./checks');
const arg = k => { const i = process.argv.indexOf('--' + k); if (i < 0) throw new Error(`--${k} is required`); return process.argv[i + 1]; };
const IN = path.resolve(arg('in')), OUT = path.resolve(arg('out')), RUNS = +arg('runs'), TAG = arg('tag');
if (!Number.isInteger(RUNS) || RUNS < 1) throw new Error('--runs N: a whole number of at least 1');
if (!['quick', 'full'].includes(TAG)) throw new Error('--tag quick|full');
const GIVEN = { sources: arg('sources'), node: arg('node'), playwright: arg('playwright') };
for (const [k, v] of Object.entries(GIVEN)) if (!v || v.startsWith('--')) throw new Error(`--${k} needs a value`);
if (!/^[0-9a-f]{64}$/.test(GIVEN.sources)) throw new Error('--sources HASH: the sources hash run.sh records, 64 hex digits');
const EXAMPLE_GROUPS = 3;
const pad = n => String(n).padStart(3, '0');

const text = fs.readFileSync(path.join(IN, 'runs.jsonl'), 'utf8').trim();
const records = text ? text.split('\n').map(l => JSON.parse(l)) : [];
const BUILD = { ...GIVEN, browser: K.browserVersion(records) };
const checks = K.checkSeries(records, { runs: RUNS, tag: TAG });
const summary = { ...K.summarize(records, { runs: RUNS, tag: TAG }), build: BUILD };

// the stepped variants against the control: whether the largest groups have the same digest, per page and signal
const cell = (p, v) => summary.cells.find(c => c.page === p && c.variant === v);
summary.againstControl = L.PAGE_KEYS.flatMap(p => L.VARIANT_KEYS.filter(v => v !== 'unstepped').map(v => ({
  page: p, variant: v,
  ...Object.fromEntries([...K.SIGNALS, 'all'].map(s => {
    const x = cell(p, v), y = cell(p, 'unstepped');
    return [s, x && y ? K.compareLargest(x.stats[s], y.stats[s], s) : 'n/a'];
  })),
})));

const m3 = st => `${st.first} / ${st.largest} / ${st.distinct}`;
const table = [
  `Series: ${TAG}, ${RUNS} runs per cell, ${summary.sessions.length} browser sessions. Each signal: runs identical to run 0 / size of the largest group / number of distinct outcomes (a failed run is an outcome of its own).`,
  `Build: sources ${BUILD.sources}, Node ${BUILD.node}, Playwright ${BUILD.playwright}, browser ${BUILD.browser || 'not one version (checks.txt)'}.`,
  '',
  '| page | variant | failed | sessions | screenshot | serialised page | both | commit − base (ms) |',
  '|---|---|---|---|---|---|---|---|',
  ...summary.cells.map(c => `| ${c.page} | ${c.variant} | ${c.failed} | ${c.sessions} | ${m3(c.stats.shot)} | ${m3(c.stats.dom)} | ${m3(c.stats.all)} | ${c.commitOffsetMs.map(o => `${o.value} (${o.runs})`).join(', ')} |`),
  '',
  'The largest group of each stepped variant against the largest group of the unstepped control (tie: a side has two or more groups of the largest size, and so no largest group; n/a: a side has no successful run):',
  '',
  '| page | variant | screenshot | serialised page | both |',
  '|---|---|---|---|---|',
  ...summary.againstControl.map(a => `| ${a.page} | ${a.variant} | ${a.shot} | ${a.dom} | ${a.all} |`),
].join('\n') + '\n';

fs.mkdirSync(OUT, { recursive: true });
for (const c of summary.cells) {
  const dir = path.join(OUT, 'examples', `${c.page}-${c.variant}`);
  const groups = c.stats.all.groups.filter(g => !g.failed).slice(0, EXAMPLE_GROUPS);
  if (groups.length) fs.mkdirSync(dir, { recursive: true });
  groups.forEach((g, i) => {
    const src = path.join(IN, `${c.page}-${c.variant}`, pad(g.firstRun)), name = `g${i + 1}-size${g.runs}-run${pad(g.firstRun)}`;
    fs.copyFileSync(path.join(src, 'shot.png'), path.join(dir, name + '.png'));
    fs.copyFileSync(path.join(src, 'dom.html'), path.join(dir, name + '.html'));
  });
}
fs.writeFileSync(path.join(OUT, 'summary.json'), JSON.stringify(summary, null, 1) + '\n');
fs.writeFileSync(path.join(OUT, 'table.md'), table);
fs.writeFileSync(path.join(OUT, 'checks.txt'), checks.join('\n') + '\n');
fs.copyFileSync(path.join(IN, 'runs.jsonl'), path.join(OUT, 'runs.jsonl'));
console.log(table); console.log(checks.join('\n'));
process.exit(checks.some(l => l.startsWith('CHECK FAILED')) ? 1 : 0);
