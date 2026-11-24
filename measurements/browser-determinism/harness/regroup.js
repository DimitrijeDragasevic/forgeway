// Usage: node harness/regroup.js RESULTSDIR
// Recomputes the group statistics and table.md of an existing results folder from its runs.jsonl alone
// (no browser, no screenshots needed). Leaves every other field of summary.json as it is.
const fs = require('fs'), path = require('path');
const { groupStats, renderTable } = require('./table');
const dir = path.resolve(process.argv[2]);
const rows = fs.readFileSync(path.join(dir, 'runs.jsonl'), 'utf8').trim().split('\n').map(JSON.parse);
const summary = JSON.parse(fs.readFileSync(path.join(dir, 'summary.json'), 'utf8'));
for (const s of summary) {
  const ok = rows.filter(r => r.page === s.page && r.mode === s.mode && !r.error).sort((a, b) => a.run - b.run);
  if (ok.length) s.groups = groupStats(ok);
}
fs.writeFileSync(path.join(dir, 'summary.json'), JSON.stringify(summary, null, 1) + '\n');
fs.writeFileSync(path.join(dir, 'table.md'), renderTable(summary));
