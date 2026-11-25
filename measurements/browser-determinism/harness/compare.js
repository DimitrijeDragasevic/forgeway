// Usage: node harness/compare.js --first FIRST --repeat REPEAT --out comparison.md
// FIRST: the first full run's summary.json, har/, har-hash.json and tryout.json (run.sh --repeat copies them to the
// VM); REPEAT: the repeat's res/full (summary.json, har/, tryout.json).
// Compares a repeat of the full run with the first run, cell by cell (page, mode, recording; cells.js), on the table's
// three measures for each signal: runs identical to run 0, size of the largest group, number of distinct outcomes.
// The repeat replays the first run's recordings: they are stated to be the same only when the repeat's har/ passes the
// check against the first run's record of it (recordings.js, verifyRecordings: every recording named exists, every
// file has the recorded SHA-256). The cells the tryout left out in both runs are listed. A difference in the measures
// is a finding, not a failure; the script exits 1 if the recordings fail the check, the left-out cells differ, or the
// two runs do not cover the same cells and run counts.
const fs = require('fs'), path = require('path');
const { CH, CH_NAME } = require('./table');
const { verifyRecordings } = require('./recordings');
const C = require('./cells');
const L = require('./lib');
const arg = k => { const i = process.argv.indexOf('--' + k); if (i < 0) throw new Error(`--${k} is required`); return process.argv[i + 1]; };
const FIRST = arg('first'), REPEAT = arg('repeat');
const json = f => JSON.parse(fs.readFileSync(f, 'utf8'));
const load = dir => new Map(json(path.join(dir, 'summary.json')).map(s => [C.cellId(s), s]));
const first = load(FIRST), repeat = load(REPEAT);
const rec = verifyRecordings(path.join(REPEAT, 'har'), json(path.join(FIRST, 'har-hash.json')));
const tryFirst = json(path.join(FIRST, 'tryout.json')).cells, tryRepeat = json(path.join(REPEAT, 'tryout.json')).cells;
// the left-out cells of each run; when the two sets are the same (leftDiff null) one list names them for both
const leftDiff = C.leftOutDiff(tryFirst, tryRepeat), leftFirst = C.leftOut(tryFirst).map(C.cellId), leftRepeat = C.leftOut(tryRepeat).map(C.cellId);

const keys = [...new Set([...first.keys(), ...repeat.keys()])].sort((a, b) => {
  const [pa, ma, ra] = a.split('|'), [pb, mb, rb] = b.split('|'), P = Object.keys(L.PAGES);
  return P.indexOf(pa) - P.indexOf(pb) || L.MODE_KEYS.indexOf(ma) - L.MODE_KEYS.indexOf(mb) || ra.localeCompare(rb, 'en', { numeric: true });
});
const mismatch = keys.filter(k => !first.has(k) || !repeat.has(k) || first.get(k).runs !== repeat.get(k).runs);
const SIG = [...CH, 'all'];
const m3 = st => `${st.first} / ${st.largest} / ${st.distinct}`;
const same = (a, b) => a.first === b.first && a.largest === b.largest && a.distinct === b.distinct;

let cellsSame = 0, signalsSame = 0, signals = 0;
const rows = [];
for (const k of keys.filter(k => !mismatch.includes(k))) {
  const a = first.get(k), b = repeat.get(k), [page, mode, r] = k.split('|');
  const cells = SIG.map(c => { signals++; if (same(a.stats[c], b.stats[c])) { signalsSame++; return 'same'; } return `${m3(a.stats[c])} → ${m3(b.stats[c])}`; });
  if (cells.every(c => c === 'same')) cellsSame++;
  rows.push(`| ${page} | ${mode} | ${r === 'live' ? 'live' : `${r} (${a.class})`} | ${a.failed} → ${b.failed} | ${cells.join(' | ')} |`);
}
const compared = keys.length - mismatch.length;
const name = k => k.split('|').join(' ');
const md = [
  'Repeat of the full run against the first run, same sources. Each signal cell is "same" when all three measures',
  'match, otherwise first run → repeat as: runs identical to run 0 / size of the largest group / number of distinct outcomes.',
  '',
  rec.ok ? `Recordings: the first run's. Every recording named in recordings.json is present, and each of the ${rec.files} files of the repeat's har/ has the SHA-256 the first run recorded in har-hash.json (over all: ${rec.hash}).`
    : `RECORDINGS ARE NOT THE FIRST RUN'S: ${rec.problems.join('; ') || 'the SHA-256 over har/ differs'}; the replay cells are not comparable.`,
  '',
  leftDiff ? `LEFT-OUT CELLS DIFFER: first run: ${leftFirst.map(name).join(', ') || 'none'}; repeat: ${leftRepeat.map(name).join(', ') || 'none'}; only in the first run: ${leftDiff.onlyFirst.map(name).join(', ') || 'none'}; only in the repeat: ${leftDiff.onlyRepeat.map(name).join(', ') || 'none'}.`
    : `Cells left out after the tryout in both runs (every try stalled): ${leftFirst.map(name).join(', ') || 'none'}.`,
  '',
  `Cells compared: ${compared}. All three measures the same on every signal: ${cellsSame} of ${compared}. ` +
  `Signals with all three measures the same: ${signalsSame} of ${signals}.`,
  ...(mismatch.length ? ['', `NOT COMPARED (missing from one run, or a different number of runs): ${mismatch.map(name).join(', ')}`] : []),
  '',
  `| page | mode | recording | failed runs | ${SIG.map(c => CH_NAME[c]).join(' | ')} |`,
  `|---|---|---|---|${SIG.map(() => '---').join('|')}|`,
  ...rows,
].join('\n') + '\n';
fs.writeFileSync(arg('out'), md);
console.log(md);
process.exit(mismatch.length || !rec.ok || leftDiff ? 1 : 0);
