// Cells: one page, one mode and one recording. A mode without replay (1, 1s) has the recording 'live'; a replay mode
// has one long cell per chosen recording of the page (recordings.json, chosen).
// The tryout (run.js) runs a set of T tries of every long replay cell, and of every recorded order of each page in the
// modes that hold answers in recorded order under virtual time (STALL_MODES: the order series). A cell with a try that
// failed in another way than the ordered replay's own stall (the failure kind 'stall', lib.js orderedReplay) gets a
// second set of T tries, and that set decides; tryout.json keeps what the first set showed (first). The deciding set
// is 'passed' when every try passed, 'stalled' when every try stalled, 'mixed' when it has only stalls and passes, both,
// and 'other' in any other case: a failure of another kind, or no tries at all. For a long cell: passed, the cell is
// measured; stalled in a mode of STALL_MODES, the cell is left out of the long runs and reported as a result
// (table.md); anything else (mixed, other, or stalled in another mode) stops the run after the tryout, which is then
// not accepted (run.js). A cell of the order series only is counted (table.md), never a reason to stop.
const L = require('./lib');

const cellId = c => `${c.page}|${c.mode}|${c.rec}`;
const STALL_MODES = L.MODE_KEYS.filter(m => L.MODES[m].vt && L.MODES[m].replay === 'ordered');
// rec: recordings.json; pages, modes: the names to run. The long cells.
function cellsOf(rec, pages, modes) {
  const out = [];
  for (const page of pages) for (const mode of modes) {
    if (!L.MODES[mode].replay) out.push({ page, mode, rec: 'live', class: null });
    else for (const x of rec.pages[page].chosen) out.push({ page, mode, rec: x.rec, class: x.class });
  }
  return out;
}
// The cells the tryout runs: every long replay cell (long: true), then every other recorded order of each page in
// each of STALL_MODES that is run (long: false).
function tryCells(rec, pages, modes) {
  const long = cellsOf(rec, pages, modes).filter(c => c.rec !== 'live').map(c => ({ ...c, long: true })), ids = new Set(long.map(cellId));
  const series = [];
  for (const page of pages) for (const mode of modes.filter(m => STALL_MODES.includes(m)))
    for (const o of rec.pages[page].orders) if (!ids.has(cellId({ page, mode, rec: o.rec }))) series.push({ page, mode, rec: o.rec, class: o.class, long: false });
  return [...long, ...series];
}
// One set of tries (rows of run-one.js; a failed row has error and errorKind): the count per kind ('passed' for a try
// that passed), the verdict and the distinct errors.
function judgeSet(rows) {
  const counts = {};
  for (const r of rows) { const k = r.error ? r.errorKind || 'error' : 'passed'; counts[k] = (counts[k] || 0) + 1; }
  const n = k => counts[k] || 0, len = rows.length;
  const tried = !len ? 'other' : n('passed') === len ? 'passed' : n('stall') === len ? 'stalled' : n('passed') + n('stall') === len ? 'mixed' : 'other';
  return { tries: len, counts, tried, reasons: [...new Set(rows.filter(r => r.error).map(r => r.error))] };
}
// A set with a try that failed in another way than the stall: the cell is tried a second time.
const needsRetry = rows => (rows || []).some(r => r.error && (r.errorKind || 'error') !== 'stall');
// tries: { cellId: [row, ...] } of the first set; retries: the same of the second set, for the cells needsRetry names.
// Returns one entry per cell with the deciding set's counts, verdict and errors, and, for a cell tried twice, first:
// the first set's.
function judgeTryout(cells, tries, retries = {}) {
  return cells.map(c => {
    const id = cellId(c), first = judgeSet(tries[id] || []);
    return retries[id] ? { ...c, ...judgeSet(retries[id]), first } : { ...c, ...first };
  });
}
// Why a long cell stops the run, or null when it does not.
function stopReason(t) {
  if (!t.long || t.tried === 'passed') return null;
  if (t.tried === 'stalled') return STALL_MODES.includes(t.mode) ? null : `every try stalled, in a mode outside ${STALL_MODES.join(', ')}`;
  if (t.tried === 'mixed') return 'stalls and passes mixed';
  return t.first ? 'a failure of another kind than the stall in the second set too' : t.tries ? 'a failure of another kind than the stall' : 'no tries';
}
const leftOut = tryout => tryout.filter(t => t.long && t.tried === 'stalled' && STALL_MODES.includes(t.mode));
const stops = tryout => tryout.filter(t => stopReason(t));
const triedTwice = tryout => tryout.filter(t => t.first);
const countsText = t => `${t.tries} tries` + (t.tries ? ': ' + Object.entries(t.counts).map(([k, n]) => `${k} ${n}`).join(', ') : '') +
  (t.first ? `; first set ${t.first.tries} tries: ` + Object.entries(t.first.counts).map(([k, n]) => `${k} ${n}`).join(', ') : '');
// The long cells to run: every cell minus the left-out ones.
const expectedCells = (cells, tryout) => { const out = new Set(leftOut(tryout).map(cellId)); return cells.filter(c => !out.has(cellId(c))); };
// The left-out cells of two tryouts (a repeat's and its first run's): null when they are the same set.
function leftOutDiff(first, repeat) {
  const a = leftOut(first).map(cellId), b = leftOut(repeat).map(cellId);
  const onlyFirst = a.filter(k => !b.includes(k)), onlyRepeat = b.filter(k => !a.includes(k));
  return onlyFirst.length || onlyRepeat.length ? { onlyFirst, onlyRepeat } : null;
}
// The order series per page, mode of STALL_MODES and class: recordings tried, and how many had every try stalled,
// every try passed, only stalls and passes (mixed), or a failure of another kind (other); each by the deciding set.
function stallSeries(tryout) {
  const rows = new Map();
  for (const t of tryout.filter(t => STALL_MODES.includes(t.mode))) {
    const k = [t.page, t.mode, t.class].join('|');
    if (!rows.has(k)) rows.set(k, { page: t.page, mode: t.mode, class: t.class, recordings: 0, stalled: 0, passed: 0, mixed: 0, other: 0 });
    const r = rows.get(k); r.recordings++; r[t.tried]++;
  }
  return [...rows.values()];
}

module.exports = { cellId, STALL_MODES, cellsOf, tryCells, judgeSet, needsRetry, judgeTryout, stopReason, leftOut, stops, triedTwice, countsText, expectedCells, leftOutDiff, stallSeries };
