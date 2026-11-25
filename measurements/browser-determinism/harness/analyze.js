// Usage: node harness/analyze.js --in RUNDIR --out RESULTSDIR --runs N --tag quick|full
// Groups the runs of each cell (page, mode, recording; cells.js) by exact value of each signal (hashes of the
// screenshot file, the serialised page, the ordered request list and the console output; nothing masked), writes
// summary.json, table.md, checks.txt (with the notes of a quick run) and examples, and exits 1 if any check fails. A failed run is an outcome of its
// own (table.js). Reads RESULTSDIR/controls.json, RESULTSDIR/tryout.json and RESULTSDIR/har/recordings.json.
const fs = require('fs'), path = require('path'), cp = require('child_process');
const { PNG } = require('pngjs');
const L = require('./lib');
const C = require('./cells');
const { gapChecks } = require('./controls-check');
const { CH, groupsOf, stats, renderTable } = require('./table');
const arg = (k, d) => { const i = process.argv.indexOf('--' + k); return i > 0 ? process.argv[i + 1] : d; };
const IN = path.resolve(arg('in', 'out')), OUT = path.resolve(arg('out', 'results')), RUNS = +arg('runs', NaN), TAG = arg('tag', '');
const TOL_FRACTION = 0.001;   // tolerant screenshot column: at most 0.1% of the image's pixels differ
const EXAMPLE_GROUPS = 3;     // examples kept per signal: the representatives of the largest groups
const FILE = { shot: 'shot.png', dom: 'dom.html', requests: 'requests.txt', console: 'console.txt' };
const pad = n => String(n).padStart(3, '0');
if (!Number.isInteger(RUNS) || RUNS < 1) throw new Error('--runs N is required');
if (!['quick', 'full'].includes(TAG)) throw new Error('--tag quick|full is required');

const rows = fs.readFileSync(path.join(IN, 'runs.jsonl'), 'utf8').trim().split('\n').map(JSON.parse);
const recordings = JSON.parse(fs.readFileSync(path.join(OUT, 'har', 'recordings.json'), 'utf8'));
const tryout = JSON.parse(fs.readFileSync(path.join(OUT, 'tryout.json'), 'utf8'));
const combos = {};
for (const r of rows) (combos[C.cellId(r)] ||= []).push(r);
const runDir = (page, mode, rec, run) => path.join(IN, `${page}-${mode}-${rec}`, pad(run));

let refCache = { file: null, png: null }; // decode a reference once per page and mode, not once per run
function diffPixels(refFile, runFile, wantMask) {
  if (refCache.file !== refFile) refCache = { file: refFile, png: PNG.sync.read(fs.readFileSync(refFile)) };
  const a = refCache.png, b = PNG.sync.read(fs.readFileSync(runFile));
  if (a.width !== b.width || a.height !== b.height) return { size: `${a.width}x${a.height} vs ${b.width}x${b.height}` };
  let n = 0, x0 = Infinity, y0 = Infinity, x1 = -1, y1 = -1;
  const mask = wantMask ? new PNG({ width: a.width, height: a.height }) : null;
  for (let y = 0; y < a.height; y++) for (let x = 0; x < a.width; x++) {
    const i = (y * a.width + x) * 4;
    const d = a.data[i] !== b.data[i] || a.data[i + 1] !== b.data[i + 1] || a.data[i + 2] !== b.data[i + 2] || a.data[i + 3] !== b.data[i + 3];
    if (mask) { mask.data[i] = 255; mask.data[i + 1] = d ? 0 : 255; mask.data[i + 2] = d ? 0 : 255; mask.data[i + 3] = 255; }
    if (d) { n++; x0 = Math.min(x0, x); y0 = Math.min(y0, y); x1 = Math.max(x1, x); y1 = Math.max(y1, y); }
  }
  return { n, total: a.width * a.height, bbox: n ? [x0, y0, x1, y1] : null, mask };
}
// unified diff of two runs' text files; the serialised page gets one tag per line for reading (grouping used the raw hash)
function textDiff(c, aFile, bFile, aName, bName) {
  const view = (f, tag) => { const t = fs.readFileSync(f, 'utf8'); const v = path.join(OUT, `.view-${tag}.tmp`); fs.writeFileSync(v, c === 'dom' ? t.replace(/></g, '>\n<') : t); return v; };
  const va = view(aFile, 'a'), vb = view(bFile, 'b');
  const r = cp.spawnSync('diff', ['-u', '--label', aName, '--label', bName, va, vb], { encoding: 'utf8' });
  fs.rmSync(va); fs.rmSync(vb);
  const lines = r.stdout.split('\n');
  return lines.slice(0, 120).join('\n') + (lines.length > 120 ? `\n... (${lines.length - 120} more lines)\n` : '\n');
}

fs.mkdirSync(OUT, { recursive: true });
const checks = []; let bad = 0;
const check = (ok, msg) => { checks.push((ok ? 'check ok: ' : 'CHECK FAILED: ') + msg); if (!ok) bad++; };
const summary = [];

for (const id of Object.keys(combos).sort()) {
  const [page, mode, rec] = id.split('|'), name = `${page} mode ${mode} recording ${rec}`;
  const runs = combos[id].sort((p, q) => p.run - q.run);
  const indices = runs.map(r => r.run).join(',');
  check(runs.length === RUNS && runs.every((r, i) => r.run === i), `${name} has exactly runs 0..${RUNS - 1}` + (runs.length === RUNS ? '' : ` (has ${runs.length}: ${indices.slice(0, 80)})`));
  const failed = runs.filter(r => r.error);
  const s = { page, mode, rec, class: runs[0].class, runs: runs.length, failed: failed.length, stats: stats(runs), groups: {}, errors: failed.map(r => ({ run: r.run, error: r.error })) };
  for (const c of [...CH, 'all']) s.groups[c] = groupsOf(runs, c);

  // tolerant screenshot column, against the representative of the largest screenshot group
  s.tolerant = { matching: 0, max_differing_pixels: 0, union_bbox: null, size_mismatch: null };
  const rep = s.groups.shot[0];
  if (rep) {
    const refFile = path.join(runDir(page, mode, rec, rep.runs[0]), FILE.shot), refHash = runs.find(r => r.run === rep.runs[0]).shot;
    for (const r of runs) {
      if (r.error) continue;
      if (r.shot === refHash) { s.tolerant.matching++; continue; }
      const d = diffPixels(refFile, path.join(runDir(page, mode, rec, r.run), FILE.shot));
      if (d.size) { s.tolerant.size_mismatch = d.size; continue; }
      if (d.n <= d.total * TOL_FRACTION) s.tolerant.matching++;
      s.tolerant.max_differing_pixels = Math.max(s.tolerant.max_differing_pixels, d.n);
      const u = s.tolerant.union_bbox, b = d.bbox;
      if (b) s.tolerant.union_bbox = u ? [Math.min(u[0], b[0]), Math.min(u[1], b[1]), Math.max(u[2], b[2]), Math.max(u[3], b[3])] : b;
    }
  }

  // examples: for each signal with more than one group, the representative of each of the largest groups, and its
  // difference from the largest group's representative; group sizes in groups.json, failure reasons in errors.txt
  const ex = path.join(OUT, 'examples', `${page}-${mode}-${rec}`);
  const varied = CH.filter(c => s.groups[c].length > 1);
  if (varied.length || failed.length) {
    fs.mkdirSync(ex, { recursive: true });
    fs.writeFileSync(path.join(ex, 'groups.json'), JSON.stringify({ runs: runs.length, failed: s.errors, groups: s.groups }, null, 1) + '\n');
    if (failed.length) fs.writeFileSync(path.join(ex, 'errors.txt'), failed.map(r => `run ${pad(r.run)}: ${r.error}`).join('\n') + '\n');
  }
  for (const c of varied) {
    const dir = path.join(ex, c); fs.mkdirSync(dir, { recursive: true });
    const gs = s.groups[c].slice(0, EXAMPLE_GROUPS), ext = path.extname(FILE[c]);
    const repFile = g => path.join(runDir(page, mode, rec, g.runs[0]), FILE[c]);
    gs.forEach((g, k) => {
      const name = `g${k + 1}-size${g.size}-run${pad(g.runs[0])}`;
      fs.copyFileSync(repFile(g), path.join(dir, name + ext));
      if (k === 0) return;
      if (c === 'shot') {
        const d = diffPixels(repFile(gs[0]), repFile(g), true);
        if (d.mask) fs.writeFileSync(path.join(dir, `g${k + 1}-vs-g1-mask.png`), PNG.sync.write(d.mask));
        else fs.writeFileSync(path.join(dir, `g${k + 1}-vs-g1-size.txt`), d.size + '\n');
      } else fs.writeFileSync(path.join(dir, `g${k + 1}-vs-g1.diff`), textDiff(c, repFile(gs[0]), repFile(g), `g1 run-${pad(gs[0].runs[0])}`, `g${k + 1} run-${pad(g.runs[0])}`));
    });
  }
  summary.push(s);
}

// The pages vary where they are built to vary, in each build with no controls; otherwise a full score means nothing.
// A full run requires it. A quick run notes a single value instead: some variation is rare enough that a quick run's few
// runs can all show one value (the README's results give how often app's request order varied in modes 1 and 1s).
for (const [page, P] of Object.entries(L.PAGES)) for (const base of ['1', '1s']) {
  const s = summary.find(x => x.page === page && x.mode === base && x.rec === 'live');
  if (!s) continue;
  for (const c of P.varies) {
    const n = s.groups[c].length, ok = s.runs - s.failed;
    if (TAG === 'quick' && n < 2) checks.push(`note: ${page} mode ${base} shows ${n} value in ${c} over ${ok} successful runs; a quick run is too few runs to require more than one`);
    else check(n > 1, `${page} mode ${base} varies in ${c} (${n} distinct values over ${ok} successful runs)`);
  }
}
// A full run has every cell of every page and mode, FULL_RUNS runs each (a missing run is caught by the first check
// above): every chosen recording in every replay mode, except the cells the tryout left out, and no other cell.
const left = C.leftOut(tryout.cells);
if (TAG === 'full') {
  check(RUNS === L.FULL_RUNS, `full run asks for ${L.FULL_RUNS} runs per cell (asked: ${RUNS})`);
  const want = C.expectedCells(C.cellsOf(recordings, Object.keys(L.PAGES), L.MODE_KEYS), tryout.cells).map(C.cellId);
  const missing = want.filter(k => !combos[k]), extra = Object.keys(combos).filter(k => !want.includes(k));
  check(!missing.length && !extra.length, `full run has the ${want.length} cells of all ${Object.keys(L.PAGES).length} pages in all ${L.MODE_KEYS.length} modes with every chosen recording, less the ${left.length} left out after the tryout` +
    (missing.length ? ` (missing: ${missing.join(', ')})` : '') + (extra.length ? ` (not expected: ${extra.join(', ')})` : ''));
}
// the tryout stops the run before the long cells when a long cell is neither measured nor left out (cells.js
// stopReason); a tryout.json with such a cell is not a run's
check(!C.stops(tryout.cells).length, `the tryout has no long cell that is neither measured nor left out` + C.stops(tryout.cells).map(t => ` (${C.cellId(t)}: ${C.stopReason(t)}; ${C.countsText(t)})`).join(''));
for (const t of left) checks.push(`left out after the tryout (${t.first ? `tried twice: every one of the ${t.tries} tries of the second set, and every try of the first that did not fail in another way,` : `every one of ${t.tries} tries`} ended in the ordered replay's stall): ${t.page} mode ${t.mode} recording ${t.rec} (class ${t.class}): ${t.reasons[0]}`);
// The replay's release gap held on this host (controls-check.js; also judged before the runs by vm/measure.sh).
for (const c of gapChecks(JSON.parse(fs.readFileSync(path.join(OUT, 'controls.json'), 'utf8')))) check(c.ok, c.msg);
// A failure rate above max(1, 5%) means the harness, not the browser, decided the outcome.
for (const s of summary) check(s.failed <= Math.max(1, 0.05 * s.runs), `${s.page} mode ${s.mode} recording ${s.rec} failed ${s.failed} of ${s.runs} runs (limit max(1, 5%))`);

fs.writeFileSync(path.join(OUT, 'summary.json'), JSON.stringify(summary, null, 1) + '\n');
fs.copyFileSync(path.join(IN, 'runs.jsonl'), path.join(OUT, 'runs.jsonl'));
const tableMd = renderTable(summary, { tryout, recordings });
fs.writeFileSync(path.join(OUT, 'table.md'), tableMd);
fs.writeFileSync(path.join(OUT, 'checks.txt'), checks.join('\n') + '\n');
console.log(tableMd); console.log(checks.join('\n'));
process.exit(bad ? 1 : 0);
