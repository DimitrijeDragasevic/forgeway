// Cells: one page, one mode and one recording. A mode without replay (1, 1s) has the recording 'live'; a replay mode
// has one cell per chosen recording of the page (recordings.json). The tryout (run.js) runs each replay cell a few
// times before the long cells; a cell whose tries all failed the same way is excluded from the long cells and reported
// on its own row (table.md), and the measurement is not rejected for it. Any other pattern goes to the long cell.
const L = require('./lib');

const cellId = c => `${c.page}|${c.mode}|${c.rec}`;
// rec: recordings.json; pages, modes: the names to run
function cellsOf(rec, pages, modes) {
  const out = [];
  for (const page of pages) for (const mode of modes) {
    if (!L.MODES[mode].replay) out.push({ page, mode, rec: 'live', class: null });
    else for (const x of rec.pages[page].chosen) out.push({ page, mode, rec: x.rec, class: x.class });
  }
  return out;
}
// A failure reason with its numbers replaced, so that two tries that failed the same way at different times or counts
// read the same.
const sameWay = reason => String(reason).replace(/\d+/g, '#');
// tries: { cellId: [row, ...] } of the tryout. Returns one entry per replay cell, with excluded: true when every try
// failed and all reasons are the same apart from numbers.
function judgeTryout(cells, tries) {
  return cells.filter(c => c.rec !== 'live').map(c => {
    const rows = tries[cellId(c)] || [], failed = rows.filter(r => r.error), ways = [...new Set(failed.map(r => sameWay(r.error)))];
    const excluded = rows.length > 0 && failed.length === rows.length && ways.length === 1;
    return { ...c, tries: rows.length, failed: failed.length, reasons: [...new Set(failed.map(r => r.error))], excluded, reason: excluded ? failed[0].error : null };
  });
}
// The cells the long run must have: every cell minus the excluded ones.
const expectedCells = (cells, tryout) => cells.filter(c => !tryout.some(t => t.excluded && cellId(t) === cellId(c)));

module.exports = { cellId, cellsOf, sameWay, judgeTryout, expectedCells };
