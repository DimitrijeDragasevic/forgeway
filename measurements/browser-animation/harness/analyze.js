// Usage: node harness/analyze.js --in RUNDIR --out RESULTSDIR --runs N --tag quick|full
// Groups the runs of each cell (page, variant) by the exact SHA-256 of the screenshot, of the serialised page and of
// both (nothing masked; a failed run is an outcome of its own), and writes to RESULTSDIR:
//   summary.json  per cell: the measures and every group's digests, runs and sessions (checks.js summarize); per page
//                 and signal, whether each stepped variant's largest group has the control's digest; every session key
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
const EXAMPLE_GROUPS = 3;
const pad = n => String(n).padStart(3, '0');

const text = fs.readFileSync(path.join(IN, 'runs.jsonl'), 'utf8').trim();
const records = text ? text.split('\n').map(l => JSON.parse(l)) : [];
const checks = K.checkSeries(records, { runs: RUNS, tag: TAG });
const summary = K.summarize(records, { runs: RUNS, tag: TAG });

// the stepped variants against the control: the same digest in the largest group, per page and signal
const cell = (p, v) => summary.cells.find(c => c.page === p && c.variant === v);
const top = (c, s) => { const g = c && c.stats[s].groups.find(x => !x.failed); return g ? (s === 'all' ? `${g.shot}+${g.dom}` : g.sha256) : null; };
summary.againstControl = L.PAGE_KEYS.flatMap(p => L.VARIANT_KEYS.filter(v => v !== 'unstepped').map(v => ({
  page: p, variant: v,
  ...Object.fromEntries([...K.SIGNALS, 'all'].map(s => { const a = top(cell(p, v), s), b = top(cell(p, 'unstepped'), s); return [s, a && b ? a === b : null]; })),
})));

const m3 = st => `${st.first} / ${st.largest} / ${st.distinct}`;
const yn = x => (x === null ? 'n/a' : x ? 'same' : 'differs');
const table = [
  `Series: ${TAG}, ${RUNS} runs per cell, ${summary.sessions.length} browser sessions. Each signal: runs identical to run 0 / size of the largest group / number of distinct outcomes (a failed run is an outcome of its own).`,
  '',
  '| page | variant | failed | sessions | screenshot | serialised page | both | commit − base (ms) |',
  '|---|---|---|---|---|---|---|---|',
  ...summary.cells.map(c => `| ${c.page} | ${c.variant} | ${c.failed} | ${c.sessions} | ${m3(c.stats.shot)} | ${m3(c.stats.dom)} | ${m3(c.stats.all)} | ${c.commitOffsetMs.map(o => `${o.value} (${o.runs})`).join(', ')} |`),
  '',
  'The largest group of each stepped variant against the largest group of the unstepped control:',
  '',
  '| page | variant | screenshot | serialised page | both |',
  '|---|---|---|---|---|',
  ...summary.againstControl.map(a => `| ${a.page} | ${a.variant} | ${yn(a.shot)} | ${yn(a.dom)} | ${yn(a.all)} |`),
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
