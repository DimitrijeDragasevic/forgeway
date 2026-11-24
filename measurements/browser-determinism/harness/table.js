// Outcome statistics and the results table. A failed run is an outcome of its own: it is never identical to any
// other run, so every measure is taken over all runs of a cell (page, mode, recording; cells.js), failed ones included.
const L = require('./lib');
const C = require('./cells');
const { CLASSES } = require('./recordings');
const CH = ['shot', 'dom', 'requests', 'console'];
const CH_NAME = { shot: 'screenshot', dom: 'serialised page', requests: 'request order', console: 'console', all: 'all four' };
const PAGE_ORDER = Object.keys(L.PAGES);
const MODE_ORDER = L.MODE_KEYS;
const key = (r, c) => (r.error ? null : c === 'all' ? CH.map(k => r[k]).join('|') : r[c]);

// Groups of successful runs with the same value of signal c, largest first (ties: lowest run first).
function groupsOf(runs, c) {
  const m = new Map();
  for (const r of runs) if (!r.error) { const k = key(r, c); if (!m.has(k)) m.set(k, []); m.get(k).push(r.run); }
  return [...m.values()].map(rs => ({ size: rs.length, runs: rs })).sort((a, b) => b.size - a.size || a.runs[0] - b.runs[0]);
}
// first: runs identical to run 0 (0 if run 0 failed); largest: size of the largest group of identical runs;
// distinct: number of distinct outcomes, each failed run counting as one.
function stats(runs) {
  const failed = runs.filter(r => r.error).length, r0 = runs.find(r => r.run === 0);
  const out = {};
  for (const c of [...CH, 'all']) {
    const g = groupsOf(runs, c);
    out[c] = { first: !r0 || r0.error ? 0 : runs.filter(r => !r.error && key(r, c) === key(r0, c)).length,
      largest: g.length ? g[0].size : 0, distinct: g.length + failed };
  }
  return out;
}

const baseMode = mode => (L.MODES[mode].build === 'shell' ? '1s' : '1');
// Signals of a page that took a single value over the successful runs of its build's no-control mode: a value of
// 100 in any mode of that build says nothing about the control. Returns null if that mode was not run.
function unvaried(summary, page, mode) {
  const b = summary.find(s => s.page === page && s.mode === baseMode(mode) && s.rec === 'live');
  if (!b) return null;
  return new Set([...CH, 'all'].filter(c => b.groups[c].length <= 1));
}

const recName = s => (s.rec === 'live' ? 'live' : `${s.rec} (${s.class})`);
// tryout: tryout.json; recordings: recordings.json (both of the same run)
function renderTable(summary, { tryout, recordings }) {
  const md = [
    'The recording column names the recording a replay mode answered from (results/har/recordings.md) and its class: none, R (a',
    'renderer-made answer before a page-made answer), X (a fetch or XHR answer before a script answer) or R+X; live is a',
    'mode without replay.',
    'Each signal cell is: runs identical to run 0 / size of the largest group of identical runs / number of distinct outcomes.',
    'Every measure is over all runs; a failed run counts as an outcome of its own. ° marks a signal that took one value',
    'in every successful run of the same build with no controls (mode 1 or 1s), so that cell cannot show an effect of a control.',
    'The tolerant column counts runs whose screenshot differs in at most 0.1% of its pixels from the largest screenshot group.',
    '',
    '| page | mode | recording | runs (failed) | screenshot | serialised page | request order | console | all four | screenshot, tolerant |',
    '|---|---|---|---|---|---|---|---|---|---|'];
  const sorted = [...summary].sort((a, b) => PAGE_ORDER.indexOf(a.page) - PAGE_ORDER.indexOf(b.page) || MODE_ORDER.indexOf(a.mode) - MODE_ORDER.indexOf(b.mode) || a.rec.localeCompare(b.rec, 'en', { numeric: true }));
  for (const s of sorted) {
    const u = unvaried(summary, s.page, s.mode) || new Set();
    const cell = c => `${s.stats[c].first} / ${s.stats[c].largest} / ${s.stats[c].distinct}${u.has(c) ? ' °' : ''}`;
    md.push(`| ${s.page} | ${s.mode} | ${recName(s)} | ${s.runs} (${s.failed}) | ${CH.map(cell).join(' | ')} | ${cell('all')} | ${s.tolerant.matching}${u.has('shot') ? ' °' : ''} |`);
  }
  // spread over recordings: the figures above belong to a recording; per page with more than one recording in the long
  // cells, per replay mode and signal, how many recordings gave one outcome in every run, and the range of the largest group
  const spread = [];
  for (const page of PAGE_ORDER) for (const m of MODE_ORDER) {
    const ss = sorted.filter(s => s.page === page && s.mode === m && s.rec !== 'live');
    if (ss.length < 2) continue;
    const lo = C.leftOut(tryout.cells).filter(t => t.page === page && t.mode === m).length;
    const one = c => ss.filter(s => s.stats[c].distinct === 1).length, lg = c => ss.map(s => s.stats[c].largest);
    spread.push(`| ${page} | ${m} | ${ss.length}${lo ? ` (${lo} left out, not counted)` : ''} | ` + [...CH, 'all'].map(c => `${one(c)} of ${ss.length}; ${Math.min(...lg(c))}–${Math.max(...lg(c))}`).join(' | ') + ' |');
  }
  md.push('', 'Spread over recordings: per page and replay mode with more than one recording in the long cells, for each signal: how many of the',
    'recordings gave one outcome in every run; and the smallest and largest size of the largest group over those recordings. Only measured',
    'recordings are counted: the recordings whose cell was left out after the tryout are not in the figures, and their number is given in brackets.', '',
    '| page | mode | recordings | screenshot | serialised page | request order | console | all four |', '|---|---|---|---|---|---|---|---|', ...(spread.length ? spread : ['| — | — | — | — | — | — | — | — |']));
  // the left-out cells: every try of the deciding set ended in the ordered replay's own stall (cells.js)
  const byPair = new Map();
  for (const t of C.leftOut(tryout.cells)) { const k = [t.page, t.rec].join('|'); if (!byPair.has(k)) byPair.set(k, { ...t, modes: [] }); byPair.get(k).modes.push(t.mode); }
  const twice = C.triedTwice(tryout.cells);
  md.push('', `Cells left out of the long runs: every one of the ${tryout.runs} tryout runs of the cell ended in the ordered replay's own stall (its bounded wait for the next recorded answer); only cells of modes ${C.STALL_MODES.join(', ')} are left out, a stall in another mode stops the run. A cell with a try that failed in another way than the stall was tried ${tryout.runs} times more and judged on the stalls and passes of both sets: it is left out when every try of the second set, and every try of the first that did not fail in another way, stalled; stalls and passes over the two sets, or a failure of another kind in the second set, stop the run. ${twice.length} of the ${tryout.cells.length} tried cells were tried twice (tryout.json, first)${twice.length ? ': ' + twice.map(C.cellId).join(', ') : ''}. The last column counts the visits of the recorded live series (${recordings.visits} per page) whose recorded order is of the same class.`, '',
    '| page | recording | modes | first reason | visits of this class |', '|---|---|---|---|---|');
  if (!byPair.size) md.push('| — | — | — | none | — |');
  for (const x of byPair.values()) md.push(`| ${x.page} | ${x.rec} (${x.class}) | ${x.modes.join(', ')} | ${x.reasons[0].replace(/\|/g, '\\|')} | ${recordings.pages[x.page].classes[x.class]} of ${recordings.visits} |`);
  // the order series: every recorded order tried in the modes that can stall (cells.js, STALL_MODES)
  md.push('', `Order series: every distinct recorded order of each page tried ${tryout.runs} times in modes ${C.STALL_MODES.join(', ')} (a second time after a failure of another kind), counted per class: the recordings whose every try stalled, whose every try passed, whose tries only stalled and passed, both, and whose tries had a failure of another kind.`, '',
    '| page | mode | class | recordings | every try stalled | every try passed | stalls and passes | failure of another kind |', '|---|---|---|---|---|---|---|---|');
  const series = C.stallSeries(tryout.cells).sort((a, b) => PAGE_ORDER.indexOf(a.page) - PAGE_ORDER.indexOf(b.page) || MODE_ORDER.indexOf(a.mode) - MODE_ORDER.indexOf(b.mode) || CLASSES.indexOf(a.class) - CLASSES.indexOf(b.class));
  if (!series.length) md.push('| — | — | — | 0 | — | — | — | — |');
  for (const r of series) md.push(`| ${r.page} | ${r.mode} | ${r.class} | ${r.recordings} | ${r.stalled} | ${r.passed} | ${r.mixed} | ${r.other} |`);
  md.push('', '| mode | base | what it adds to its base | what else changes in how the page is driven |', '|---|---|---|---|');
  for (const m of MODE_ORDER) if (summary.some(s => s.mode === m)) md.push(`| ${m} | ${L.MODES[m].base || '—'} | ${L.MODES[m].adds} | ${L.alsoChanges(L.MODES[m])} |`);
  return md.join('\n') + '\n';
}
module.exports = { CH, CH_NAME, groupsOf, stats, unvaried, renderTable };
