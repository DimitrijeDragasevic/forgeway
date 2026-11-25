// Usage: node harness/run.js tryout --modes 1,2 --out DIR --har DIR --tryout-runs T --tryout-out FILE --stop-out FILE [--first-tryout FILE] [--pages a,b] [--conc 2]
//        node harness/run.js long --modes 1,2 --runs N --out DIR --har DIR --tryout FILE [--pages a,b] [--conc 2]
// tryout (cells.js): every long replay cell and every cell of the order series is run T times; a cell with a try that
// failed in another way than the stall is run T times more and judged on the stalls and passes of both sets (cells.js
// judgeTryout). tryout.json records each
// cell's tries per kind, its verdict and, for a cell tried twice, its first set. The tryout stops the run, exit 1 with
// the reason in --stop-out (vm/measure.sh, run.sh: tryout-stopped), when a long cell is neither passed nor left out
// (cells.js stopReason), naming each such cell with its counts per kind; and, with --first-tryout (a repeat: the first
// run's tryout.json), when the left-out cells are not the first run's. long: every cell that the tryout in --tryout did
// not leave out, N runs each, interleaved (run 0 of every cell, then run 1, ...). Each run is a fresh browser process
// and a fresh context. Raw artefacts go under DIR/<page>-<mode>-<rec>/<run>/ (tryout: DIR/tryout/..., its second set
// DIR/tryout-2/...) and one JSON line per long run (hashes, or the error of a failed run) to DIR/runs.jsonl. Nothing is
// masked or normalised.
const fs = require('fs'), path = require('path');
const L = require('./lib');
const C = require('./cells');
const { runOne } = require('./run-one');

const arg = (k, d) => { const i = process.argv.indexOf('--' + k); if (i > 0) return process.argv[i + 1]; if (d === undefined) throw new Error(`--${k} is required`); return d; };

async function runAll(jobs, conc, onDone) {
  let next = 0;
  await Promise.all(Array.from({ length: conc }, async () => { while (next < jobs.length) { const j = jobs[next++]; onDone(await runOne(j)); } }));
}

const stopRun = text => { console.error(text); fs.writeFileSync(arg('stop-out'), text + '\n'); process.exit(1); };

(async () => {
  const phase = process.argv[2];
  if (phase !== 'tryout' && phase !== 'long') throw new Error('the first argument is tryout or long');
  const pages = arg('pages', Object.keys(L.PAGES).join(',')).split(',');
  const modes = arg('modes', L.MODE_KEYS.join(',')).split(',');
  for (const m of modes) if (!L.MODES[m]) throw new Error('unknown mode ' + m);
  const conc = +arg('conc', 2);
  const out = path.resolve(arg('out')), har = path.resolve(arg('har'));
  const rec = JSON.parse(fs.readFileSync(path.join(har, 'recordings.json'), 'utf8'));
  const harFile = c => (c.rec === 'live' ? null : path.join(har, c.page, c.rec + '.har'));
  fs.mkdirSync(out, { recursive: true });

  if (phase === 'tryout') {
    const tryRuns = +arg('tryout-runs'), t0 = Date.now();
    const trySet = async (cells, dir) => {
      const got = {}, jobs = [];
      for (let r = 0; r < tryRuns; r++) for (const c of cells) jobs.push({ ...c, run: r, outRoot: path.join(out, dir), harFile: harFile(c) });
      await runAll(jobs, conc, res => (got[C.cellId(res)] ||= []).push(res));
      return { got, n: jobs.length };
    };
    const tried = C.tryCells(rec, pages, modes);
    const first = await trySet(tried, 'tryout');
    const again = tried.filter(c => C.needsRetry(first.got[C.cellId(c)]));
    const second = await trySet(again, 'tryout-2');
    const tryout = C.judgeTryout(tried, first.got, second.got);
    fs.writeFileSync(arg('tryout-out'), JSON.stringify({ runs: tryRuns, cells: tryout }, null, 1) + '\n');
    const left = C.leftOut(tryout), stop = C.stops(tryout);
    console.log(`tryout: ${first.n + second.n} runs of ${tried.length} cells in ${Math.round((Date.now() - t0) / 1000)}s; tried a second time: ` +
      `${again.map(C.cellId).join(', ') || 'none'}; left out: ${left.map(t => `${C.cellId(t)} (${t.reasons[0]})`).join('; ') || 'none'}`);
    if (stop.length) stopRun(`tryout: the run stops: ${stop.length} long cell(s) neither measured nor left out: ` +
      stop.map(t => `${C.cellId(t)} (${C.stopReason(t)}; ${C.countsText(t)}${t.reasons.length ? '; first reason: ' + t.reasons[0] : ''})`).join('; '));
    const firstTryout = arg('first-tryout', '');
    if (firstTryout) {
      const d = C.leftOutDiff(JSON.parse(fs.readFileSync(firstTryout, 'utf8')).cells, tryout);
      if (d) stopRun(`tryout: the run stops: the left-out cells differ from the first run's (${firstTryout}): only in the first run: ${d.onlyFirst.join(', ') || 'none'}; only in this run: ${d.onlyRepeat.join(', ') || 'none'}`);
      console.log(`tryout: the same left-out cells as the first run (${left.length})`);
    }
    return;
  }

  const runs = +arg('runs'), tryout = JSON.parse(fs.readFileSync(arg('tryout'), 'utf8')).cells;
  if (C.stops(tryout).length) throw new Error(`the tryout in ${arg('tryout')} stops the run; no long cell is run`);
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
