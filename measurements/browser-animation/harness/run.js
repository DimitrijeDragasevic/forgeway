// Usage: node harness/run.js --runs N --out RUNDIR
// The series: for run i = 0..N-1, every page in every variant, one at a time, each in a fresh browser process
// (lib.js runOne). Interleaving the cells spreads anything that drifts over the series (the VM's load, its clock) over
// every cell alike. One record per run is appended to RUNDIR/runs.jsonl as it ends; the files of each run are in
// RUNDIR/<page>-<variant>/<run>/.
const fs = require('fs'), path = require('path');
const L = require('./lib');
const arg = k => { const i = process.argv.indexOf('--' + k); if (i < 0) throw new Error(`--${k} is required`); return process.argv[i + 1]; };
const RUNS = +arg('runs'), OUT = path.resolve(arg('out'));
if (!Number.isInteger(RUNS) || RUNS < 1) throw new Error('--runs N: a whole number of at least 1');

(async () => {
  fs.mkdirSync(OUT, { recursive: true });
  const log = path.join(OUT, 'runs.jsonl');
  fs.writeFileSync(log, '');
  const t0 = Date.now();
  for (let run = 0; run < RUNS; run++) {
    for (const page of L.PAGE_KEYS) for (const variant of L.VARIANT_KEYS) {
      const rec = await L.runOne({ page, variant, run, outRoot: OUT });
      fs.appendFileSync(log, JSON.stringify(rec) + '\n');
      if (rec.error) console.log(`run ${run} ${page} ${variant}: failed: ${rec.error}`);
    }
    console.log(`run ${run + 1} of ${RUNS} done (${Math.round((Date.now() - t0) / 1000)} s)`);
  }
})().catch(e => { console.error(e); process.exit(1); });
