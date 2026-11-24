// Usage: node harness/controls-check.js --controls controls.json --out checks.txt
// The checks on the controls that the runs depend on, judged as soon as controls.json is complete (vm/measure.sh runs
// this right after controls.js, before the runs) and again by analyze.js. Exits 1 if one fails.
// Release gap: at RELEASE_GAP_MS, on both builds and both recordings of slow (the run's own r1 and the made-up one of
// made-up.js), the replay must keep order in every run that gave a result: released in recorded order and consumed by
// the page in release order. A run that gave no result (the browser did not start, the page did not load) is allowed
// as the modes allow failed runs, max(1, 5%); a run with a result whose order was not kept is not allowed at all.
const fs = require('fs');
const L = require('./lib');

function gapChecks(controls) {
  const out = [], check = (ok, msg) => out.push({ ok, msg });
  const rows = controls.gapSeries.filter(g => g.gapMs === L.RELEASE_GAP_MS);
  const want = ['full', 'shell'].flatMap(b => ['r1', 'made-up'].map(r => b + ' ' + r)), have = rows.map(g => g.build + ' ' + g.recording);
  check(want.every(w => have.includes(w)), `controls series has the release gap ${L.RELEASE_GAP_MS} ms on both builds and both recordings of slow (has: ${have.join(', ') || 'none'})`);
  for (const g of rows) {
    const results = g.runs - g.failed;
    check(g.failed <= Math.max(1, 0.05 * g.runs), `${g.build} build, ${g.recording} recording, release gap ${g.gapMs} ms: ${g.failed} of ${g.runs} runs gave no result (limit max(1, 5%))` + (g.failures.length ? ': ' + g.failures.join('; ') : ''));
    check(g.consumedInReleaseOrder === results && g.releasedInRecordedOrder === results,
      `${g.build} build, ${g.recording} recording, release gap ${g.gapMs} ms: of ${results} runs with a result, released in recorded order ${g.releasedInRecordedOrder}, consumed in release order ${g.consumedInReleaseOrder} (all required)`);
  }
  return out;
}
const line = c => (c.ok ? 'check ok: ' : 'CHECK FAILED: ') + c.msg;

if (require.main === module) {
  const arg = k => { const i = process.argv.indexOf('--' + k); if (i < 0) throw new Error(`--${k} is required`); return process.argv[i + 1]; };
  const cs = gapChecks(JSON.parse(fs.readFileSync(arg('controls'), 'utf8')));
  fs.writeFileSync(arg('out'), cs.map(line).join('\n') + '\n');
  console.log(cs.map(line).join('\n'));
  process.exit(cs.every(c => c.ok) ? 0 : 1);
}
module.exports = { gapChecks, line };
