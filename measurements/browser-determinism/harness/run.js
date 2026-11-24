// Usage: node harness/run.js --modes 1,2 --runs N --out DIR --har DIR --tryout-runs T --tryout-out FILE [--first-tryout FILE] [--pages a,b] [--conc 2]
// First the tryout (cells.js): every long replay cell and every cell of the order series is run T times, and
// tryout.json records each cell's tries per kind and its verdict. The run stops here, exit 1, when a long cell neither
// passed nor stalled in every try, naming each such cell with its counts per kind; and, with --first-tryout (a repeat:
// the first run's tryout.json), when the left-out cells are not the first run's. Then the long cells: every cell that
// is not left out, N runs each, interleaved (run 0 of every cell, then run 1, ...). Each run is a fresh browser
// process and a fresh context. Raw artefacts go under DIR/<page>-<mode>-<rec>/<run>/ (tryout: DIR/tryout/...) and one
// JSON line per run (hashes, or the error of a failed run) to DIR/runs.jsonl. Nothing is masked or normalised.
const fs = require('fs'), path = require('path');
const L = require('./lib');
const C = require('./cells');
const { runOne } = require('./run-one');

const arg = (k, d) => { const i = process.argv.indexOf('--' + k); if (i > 0) return process.argv[i + 1]; if (d === undefined) throw new Error(`--${k} is required`); return d; };

async function runAll(jobs, conc, onDone) {
  let next = 0;
  await Promise.all(Array.from({ length: conc }, async () => { while (next < jobs.length) { const j = jobs[next++]; onDone(await runOne(j)); } }));
}

(async () => {
  const pages = arg('pages', Object.keys(L.PAGES).join(',')).split(',');
  const modes = arg('modes', L.MODE_KEYS.join(',')).split(',');
  for (const m of modes) if (!L.MODES[m]) throw new Error('unknown mode ' + m);
  const runs = +arg('runs'), conc = +arg('conc', 2), tryRuns = +arg('tryout-runs');
  const out = path.resolve(arg('out')), har = path.resolve(arg('har'));
  const rec = JSON.parse(fs.readFileSync(path.join(har, 'recordings.json'), 'utf8'));
  const harFile = c => (c.rec === 'live' ? null : path.join(har, c.page, c.rec + '.har'));
  fs.mkdirSync(out, { recursive: true });

  const tried = C.tryCells(rec, pages, modes), tries = {}, t0 = Date.now();
  const tryJobs = [];
  for (let r = 0; r < tryRuns; r++) for (const c of tried) tryJobs.push({ ...c, run: r, outRoot: path.join(out, 'tryout'), harFile: harFile(c) });
  await runAll(tryJobs, conc, res => (tries[C.cellId(res)] ||= []).push(res));
  const tryout = C.judgeTryout(tried, tries);
  fs.writeFileSync(arg('tryout-out'), JSON.stringify({ runs: tryRuns, cells: tryout }, null, 1) + '\n');
  const left = C.leftOut(tryout), stop = C.stops(tryout);
  console.log(`tryout: ${tryJobs.length} runs of ${tried.length} cells in ${Math.round((Date.now() - t0) / 1000)}s; left out: ${left.map(t => `${C.cellId(t)} (${t.reasons[0]})`).join('; ') || 'none'}`);
  if (stop.length) {
    console.error(`tryout: the run stops: ${stop.length} long cell(s) where neither every try passed nor every try stalled: ` +
      stop.map(t => `${C.cellId(t)} (${C.countsText(t)}${t.reasons.length ? '; first reason: ' + t.reasons[0] : ''})`).join('; '));
    process.exit(1);
  }
  const firstTryout = arg('first-tryout', '');
  if (firstTryout) {
    const d = C.leftOutDiff(JSON.parse(fs.readFileSync(firstTryout, 'utf8')).cells, tryout);
    if (d) {
      console.error(`tryout: the run stops: the left-out cells differ from the first run's (${firstTryout}): only in the first run: ${d.onlyFirst.join(', ') || 'none'}; only in this run: ${d.onlyRepeat.join(', ') || 'none'}`);
      process.exit(1);
    }
    console.log(`tryout: the same left-out cells as the first run (${left.length})`);
  }

  const long = C.expectedCells(C.cellsOf(rec, pages, modes), tryout), jobs = [];
  for (let r = 0; r < runs; r++) for (const c of long) jobs.push({ ...c, run: r, outRoot: out, harFile: harFile(c) });
  const log = fs.createWriteStream(path.join(out, 'runs.jsonl'), { flags: 'a' });
  let done = 0; const t1 = Date.now();
  await runAll(jobs, conc, res => {
    log.write(JSON.stringify(res) + '\n');
    if (++done % 50 === 0 || done === jobs.length) console.log(`${done}/${jobs.length} ${Math.round((Date.now() - t1) / 1000)}s`);
  });
  await new Promise(r => log.end(r));
})().catch(e => { console.error(e); process.exit(1); });
