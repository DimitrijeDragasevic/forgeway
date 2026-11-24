// Cells: one page, one mode and one recording. A mode without replay (1, 1s) has the recording 'live'; a replay mode
// has one long cell per chosen recording of the page (recordings.json, chosen).
// The tryout (run.js) runs a few tries of every long replay cell, and of every recorded order of each page in the
// modes that hold answers in recorded order under virtual time (STALL_MODES: the order series). A tried cell is
// 'passed' when every try passed, 'stalled' when every try ended in the ordered replay's own stall (the failure kind
// 'stall', lib.js orderedReplay), and 'other' in any other case: another failure, mixed kinds, some tries failed, or
// no tries at all. For a long cell these are the three outcomes: passed, the cell is measured; stalled, the cell is
// left out of the long runs and reported as a result (table.md); other, the run stops after the tryout and is not
// accepted (run.js). A cell of the order series only is counted (table.md), never a reason to stop.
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
// tries: { cellId: [row, ...] } of the tryout; a failed row has error and errorKind (run-one.js). Returns one entry per
// cell with the count of tries per kind ('passed' for a try that passed) and the verdict 'passed', 'stalled' or 'other'.
function judgeTryout(cells, tries) {
  return cells.map(c => {
    const rows = tries[cellId(c)] || [], counts = {};
    for (const r of rows) { const k = r.error ? r.errorKind || 'error' : 'passed'; counts[k] = (counts[k] || 0) + 1; }
    const all = k => rows.length > 0 && counts[k] === rows.length;
    const tried = all('passed') ? 'passed' : all('stall') ? 'stalled' : 'other';
    return { ...c, tries: rows.length, counts, tried, reasons: [...new Set(rows.filter(r => r.error).map(r => r.error))] };
  });
}
const leftOut = tryout => tryout.filter(t => t.long && t.tried === 'stalled');
const stops = tryout => tryout.filter(t => t.long && t.tried === 'other');
const countsText = t => `${t.tries} tries` + (t.tries ? ': ' + Object.entries(t.counts).map(([k, n]) => `${k} ${n}`).join(', ') : '');
// The long cells to run: every cell minus the left-out ones.
const expectedCells = (cells, tryout) => { const out = new Set(leftOut(tryout).map(cellId)); return cells.filter(c => !out.has(cellId(c))); };
// The left-out cells of two tryouts (a repeat's and its first run's): null when they are the same set.
function leftOutDiff(first, repeat) {
  const a = leftOut(first).map(cellId), b = leftOut(repeat).map(cellId);
  const onlyFirst = a.filter(k => !b.includes(k)), onlyRepeat = b.filter(k => !a.includes(k));
  return onlyFirst.length || onlyRepeat.length ? { onlyFirst, onlyRepeat } : null;
}
// The order series per page, mode of STALL_MODES and class: recordings tried, and how many had every try stalled,
// every try passed, or anything else.
function stallSeries(tryout) {
  const rows = new Map();
  for (const t of tryout.filter(t => STALL_MODES.includes(t.mode))) {
    const k = [t.page, t.mode, t.class].join('|');
    if (!rows.has(k)) rows.set(k, { page: t.page, mode: t.mode, class: t.class, recordings: 0, stalled: 0, passed: 0, other: 0 });
    const r = rows.get(k); r.recordings++; r[t.tried]++;
  }
  return [...rows.values()];
}

module.exports = { cellId, STALL_MODES, cellsOf, tryCells, judgeTryout, leftOut, stops, countsText, expectedCells, leftOutDiff, stallSeries };
