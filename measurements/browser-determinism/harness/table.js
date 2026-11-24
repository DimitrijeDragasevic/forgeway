// Per page and mode, per signal: share identical to the first run, size of the largest group of identical runs,
// and number of distinct outcomes. The "largest group" does not depend on which run happened to come first.
const CH = ['shot', 'dom', 'requests', 'console'];
const PAGE_ORDER = ['static', 'timers', 'random', 'slow', 'app'];

function groupStats(ok) {
  const out = {};
  for (const c of [...CH, 'all']) {
    const key = r => (c === 'all' ? CH.map(k => r[k]).join('|') : r[c]);
    const counts = new Map();
    for (const r of ok) counts.set(key(r), (counts.get(key(r)) || 0) + 1);
    out[c] = { first: counts.get(key(ok[0])), largest: Math.max(...counts.values()), distinct: counts.size };
  }
  return out;
}

function renderTable(summary) {
  const cell = (s, c) => { const g = s.groups[c]; return `${g.first} / ${g.largest} / ${g.distinct}`; };
  const md = ['Each signal cell is: runs identical to the first / size of the largest group of identical runs / number of distinct outcomes, out of the successful runs.', '',
    '| page | mode | runs (errors) | screenshot | serialised page | request order | console | all four | screenshot identical to first, tolerant (<=0.1% px) |', '|---|---|---|---|---|---|---|---|---|'];
  const sorted = [...summary].sort((a, b) => PAGE_ORDER.indexOf(a.page) - PAGE_ORDER.indexOf(b.page) || a.mode.localeCompare(b.mode, 'en', { numeric: true }));
  for (const s of sorted) {
    if (!s.groups) { md.push(`| ${s.page} | ${s.mode} | ${s.runs} (${s.errors}) | no successful run | | | | | |`); continue; }
    const n = s.runs - s.errors;
    md.push(`| ${s.page} | ${s.mode} | ${s.runs} (${s.errors}) | ${cell(s, 'shot')} | ${cell(s, 'dom')} | ${cell(s, 'requests')} | ${cell(s, 'console')} | ${cell(s, 'all')} | ${s.shot_tolerant_identical}/${n} |`);
  }
  return md.join('\n') + '\n';
}
module.exports = { CH, groupStats, renderTable };
