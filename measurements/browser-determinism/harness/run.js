// Usage: node harness/run.js --modes 1,2 --runs N --out DIR --har DIR --tryout-runs T --tryout-out FILE [--pages a,b] [--conc 2]
// First the tryout: every replay cell (page, mode, chosen recording; cells.js) is run T times; tryout.json records the
// tries and which cells are excluded because every try failed the same way. Then the long cells: every cell that is
// not excluded, N runs each, interleaved (run 0 of every cell, then run 1, ...). Each run is a fresh browser process
// and a fresh context. Raw artefacts go under DIR/<page>-<mode>-<rec>/<run>/ (tryout: DIR/tryout/...) and one JSON
// line per run (hashes, or the error of a failed run) to DIR/runs.jsonl. Nothing is masked or normalised.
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
  const cells = C.cellsOf(rec, pages, modes);
  const harFile = c => (c.rec === 'live' ? null : path.join(har, c.page, c.rec + '.har'));
  fs.mkdirSync(out, { recursive: true });

  const tries = {}, t0 = Date.now();
  const tryJobs = [];
  for (let r = 0; r < tryRuns; r++) for (const c of cells) if (c.rec !== 'live') tryJobs.push({ ...c, run: r, outRoot: path.join(out, 'tryout'), harFile: harFile(c) });
  await runAll(tryJobs, conc, res => (tries[C.cellId(res)] ||= []).push(res));
  const tryout = C.judgeTryout(cells, tries);
  fs.writeFileSync(arg('tryout-out'), JSON.stringify({ runs: tryRuns, cells: tryout }, null, 1) + '\n');
  const excluded = tryout.filter(t => t.excluded);
  console.log(`tryout: ${tryJobs.length} runs in ${Math.round((Date.now() - t0) / 1000)}s; excluded: ${excluded.map(t => `${t.page} ${t.mode} ${t.rec} (${t.reason})`).join('; ') || 'none'}`);

  const long = C.expectedCells(cells, tryout), jobs = [];
  for (let r = 0; r < runs; r++) for (const c of long) jobs.push({ ...c, run: r, outRoot: out, harFile: harFile(c) });
  const log = fs.createWriteStream(path.join(out, 'runs.jsonl'), { flags: 'a' });
  let done = 0; const t1 = Date.now();
  await runAll(jobs, conc, res => {
    log.write(JSON.stringify(res) + '\n');
    if (++done % 50 === 0 || done === jobs.length) console.log(`${done}/${jobs.length} ${Math.round((Date.now() - t1) / 1000)}s`);
  });
  await new Promise(r => log.end(r));
})().catch(e => { console.error(e); process.exit(1); });
