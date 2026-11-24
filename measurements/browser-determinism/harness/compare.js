// Usage: node harness/compare.js --first FIRST/summary.json --repeat REPEAT/summary.json --out comparison.md
// Compares a repeat of the full run with the first run, page by page and mode by mode, on the table's three measures
// for each signal: runs identical to run 0, size of the largest group, number of distinct outcomes. A difference is a
// finding, not a failure; the script exits 1 only if the two runs do not cover the same pages, modes and run counts.
const fs = require('fs');
const { CH, CH_NAME } = require('./table');
const L = require('./lib');
const arg = k => { const i = process.argv.indexOf('--' + k); if (i < 0) throw new Error(`--${k} is required`); return process.argv[i + 1]; };
const load = f => new Map(JSON.parse(fs.readFileSync(f, 'utf8')).map(s => [s.page + '|' + s.mode, s]));
const first = load(arg('first')), repeat = load(arg('repeat'));

const keys = [...new Set([...first.keys(), ...repeat.keys()])].sort((a, b) => {
  const [pa, ma] = a.split('|'), [pb, mb] = b.split('|'), P = Object.keys(L.PAGES);
  return P.indexOf(pa) - P.indexOf(pb) || L.MODE_KEYS.indexOf(ma) - L.MODE_KEYS.indexOf(mb);
});
const mismatch = keys.filter(k => !first.has(k) || !repeat.has(k) || first.get(k).runs !== repeat.get(k).runs);
const SIG = [...CH, 'all'];
const m3 = st => `${st.first} / ${st.largest} / ${st.distinct}`;
const same = (a, b) => a.first === b.first && a.largest === b.largest && a.distinct === b.distinct;

let cellsSame = 0, signalsSame = 0, signals = 0;
const rows = [];
for (const k of keys.filter(k => !mismatch.includes(k))) {
  const a = first.get(k), b = repeat.get(k), [page, mode] = k.split('|');
  const cells = SIG.map(c => { signals++; if (same(a.stats[c], b.stats[c])) { signalsSame++; return 'same'; } return `${m3(a.stats[c])} → ${m3(b.stats[c])}`; });
  if (cells.every(c => c === 'same')) cellsSame++;
  rows.push(`| ${page} | ${mode} | ${a.failed} → ${b.failed} | ${cells.join(' | ')} |`);
}
const compared = keys.length - mismatch.length;
const md = [
  'Repeat of the full run against the first run, same sources. Each signal cell is "same" when all three measures',
  'match, otherwise first run → repeat as: runs identical to run 0 / size of the largest group / number of distinct outcomes.',
  '',
  `Pages and modes compared: ${compared}. All three measures the same on every signal: ${cellsSame} of ${compared}. ` +
  `Signals with all three measures the same: ${signalsSame} of ${signals}.`,
  ...(mismatch.length ? ['', `NOT COMPARED (missing from one run, or a different number of runs): ${mismatch.map(k => k.replace('|', ' mode ')).join(', ')}`] : []),
  '',
  `| page | mode | failed runs | ${SIG.map(c => CH_NAME[c]).join(' | ')} |`,
  `|---|---|---|${SIG.map(() => '---').join('|')}|`,
  ...rows,
].join('\n') + '\n';
fs.writeFileSync(arg('out'), md);
console.log(md);
process.exit(mismatch.length ? 1 : 0);
