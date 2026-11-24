// Outcome statistics and the results table. A failed run is an outcome of its own: it is never identical to any
// other run, so every measure is taken over all runs of a cell (page, mode, recording; cells.js), failed ones included.
const L = require('./lib');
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
    'The recording column names the recording a replay mode answered from (har/recordings.md) and its class: none, R (a',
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
  const excluded = tryout.cells.filter(t => t.excluded), byPair = new Map();
  for (const t of excluded) { const k = [t.page, t.rec, t.reason].join('|'); if (!byPair.has(k)) byPair.set(k, { ...t, modes: [] }); byPair.get(k).modes.push(t.mode); }
  md.push('', `Recordings that cannot be replayed in a mode: every one of the ${tryout.runs} tryout runs of the cell failed the same way, so the cell was left out of the long runs. The last column counts the visits of the run's live series (${recordings.visits} per page) whose recorded order is of the same class.`, '',
    '| page | recording | modes | reason | visits of this class |', '|---|---|---|---|---|');
  if (!byPair.size) md.push('| — | — | — | none | — |');
  for (const x of byPair.values()) md.push(`| ${x.page} | ${x.rec} (${x.class}) | ${x.modes.join(', ')} | ${x.reason.replace(/\|/g, '\\|')} | ${recordings.pages[x.page].classes[x.class]} of ${recordings.visits} |`);
  md.push('', '| mode | base | what it adds to its base | what else changes in how the page is driven |', '|---|---|---|---|');
  for (const m of MODE_ORDER) if (summary.some(s => s.mode === m)) md.push(`| ${m} | ${L.MODES[m].base || '—'} | ${L.MODES[m].adds} | ${L.alsoChanges(L.MODES[m])} |`);
  return md.join('\n') + '\n';
}
module.exports = { CH, CH_NAME, groupsOf, stats, unvaried, renderTable };
