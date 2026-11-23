// Usage: node harness/analyze.js --in RUNDIR --out RESULTSDIR
// Compares every run with the first successful run of the same page and mode, byte for byte (hashes of the
// screenshot file, the serialised page, the ordered request list and the console output; nothing masked).
// Also reports, as SEPARATE columns, a tolerant screenshot comparison (<= 0.1% of pixels differ) and how many
// distinct values each channel took. Saves examples of differences. Exits 1 if the proof checks fail.
const fs = require('fs'), path = require('path'), cp = require('child_process');
const { PNG } = require('pngjs');
const arg = (k, d) => { const i = process.argv.indexOf('--' + k); return i > 0 ? process.argv[i + 1] : d; };
const IN = path.resolve(arg('in', 'out')), OUT = path.resolve(arg('out', 'results'));
const CH = ['shot', 'dom', 'requests', 'console'];
const TOL_FRACTION = 0.001;
const pad = n => String(n).padStart(3, '0');

const rows = fs.readFileSync(path.join(IN, 'runs.jsonl'), 'utf8').trim().split('\n').map(JSON.parse);
const groups = {};
for (const r of rows) (groups[r.page + '|' + r.mode] ||= []).push(r);

function diffPixels(refPng, runPng) {
  const a = PNG.sync.read(fs.readFileSync(refPng)), b = PNG.sync.read(fs.readFileSync(runPng));
  if (a.width !== b.width || a.height !== b.height) return { size: `${a.width}x${a.height} vs ${b.width}x${b.height}` };
  let n = 0, x0 = 1e9, y0 = 1e9, x1 = -1, y1 = -1;
  const mask = new PNG({ width: a.width, height: a.height });
  for (let y = 0; y < a.height; y++) for (let x = 0; x < a.width; x++) {
    const i = (y * a.width + x) * 4;
    const d = a.data[i] !== b.data[i] || a.data[i + 1] !== b.data[i + 1] || a.data[i + 2] !== b.data[i + 2] || a.data[i + 3] !== b.data[i + 3];
    mask.data[i] = 255; mask.data[i + 1] = d ? 0 : 255; mask.data[i + 2] = d ? 0 : 255; mask.data[i + 3] = 255;
    if (d) { n++; x0 = Math.min(x0, x); y0 = Math.min(y0, y); x1 = Math.max(x1, x); y1 = Math.max(y1, y); }
  }
  return { n, total: a.width * a.height, bbox: n ? [x0, y0, x1, y1] : null, mask };
}
const median = a => { const s = [...a].sort((p, q) => p - q); return s.length ? s[Math.floor(s.length / 2)] : 0; };

const summary = [];
for (const key of Object.keys(groups).sort()) {
  const [page, mode] = key.split('|');
  const runs = groups[key].sort((p, q) => p.run - q.run);
  const ok = runs.filter(r => !r.error), errors = runs.length - ok.length;
  const ref = ok[0];
  const s = { page, mode, runs: runs.length, errors, ref_run: ref ? ref.run : null, identical: {}, distinct: {}, first_diff_run: {} };
  if (!ref) { summary.push(s); continue; }
  for (const c of CH) {
    s.identical[c] = ok.filter(r => r[c] === ref[c]).length;
    s.distinct[c] = new Set(ok.map(r => r[c])).size;
    const d = ok.find(r => r[c] !== ref[c]); s.first_diff_run[c] = d ? d.run : null;
  }
  s.identical.all = ok.filter(r => CH.every(c => r[c] === ref[c])).length;
  const dir = id => path.join(IN, `${page}-${mode}`, pad(id));
  // tolerant screenshot comparison, a separate column
  const counts = [];
  let union = null, size = null;
  for (const r of ok) {
    if (r.shot === ref.shot) { counts.push(0); continue; }
    const d = diffPixels(path.join(dir(ref.run), 'shot.png'), path.join(dir(r.run), 'shot.png'));
    if (d.size) { size = d.size; counts.push(Infinity); continue; }
    counts.push(d.n);
    if (d.bbox) union = union ? [Math.min(union[0], d.bbox[0]), Math.min(union[1], d.bbox[1]), Math.max(union[2], d.bbox[2]), Math.max(union[3], d.bbox[3])] : d.bbox;
  }
  const total = 800 * 600;
  s.shot_tolerant_identical = counts.filter(n => n <= total * TOL_FRACTION).length;
  const fin = counts.filter(Number.isFinite);
  s.shot_diff_pixels = { median_of_differing: median(counts.filter(n => n > 0 && Number.isFinite(n))), max: fin.length ? Math.max(...fin) : 0, union_bbox: union, size_mismatch: size };
  // examples of differences
  const ex = path.join(OUT, 'examples', `${page}-${mode}`);
  for (const c of CH) {
    const dr = s.first_diff_run[c]; if (dr === null) continue;
    fs.mkdirSync(ex, { recursive: true });
    if (c === 'shot') {
      fs.copyFileSync(path.join(dir(ref.run), 'shot.png'), path.join(ex, 'ref.png'));
      fs.copyFileSync(path.join(dir(dr), 'shot.png'), path.join(ex, `run-${pad(dr)}.png`));
      const d = diffPixels(path.join(dir(ref.run), 'shot.png'), path.join(dir(dr), 'shot.png'));
      if (d.mask) fs.writeFileSync(path.join(ex, `diffmask-run-${pad(dr)}.png`), PNG.sync.write(d.mask));
      s.first_diff_shot = d.size ? { size: d.size } : { run: dr, differing_pixels: d.n, bbox: d.bbox };
    } else {
      const file = { dom: 'dom.html', requests: 'requests.txt', console: 'console.txt' }[c];
      const r = cp.spawnSync('diff', ['-u', '--label', `run-${pad(ref.run)}`, '--label', `run-${pad(dr)}`, path.join(dir(ref.run), file), path.join(dir(dr), file)], { encoding: 'utf8' });
      const lines = r.stdout.split('\n');
      fs.writeFileSync(path.join(ex, `${c}-run-${pad(dr)}.diff`), lines.slice(0, 80).join('\n') + (lines.length > 80 ? `\n... (${lines.length - 80} more lines)\n` : '\n'));
    }
  }
  summary.push(s);
}

fs.mkdirSync(OUT, { recursive: true });
fs.writeFileSync(path.join(OUT, 'summary.json'), JSON.stringify(summary, null, 1) + '\n');
fs.copyFileSync(path.join(IN, 'runs.jsonl'), path.join(OUT, 'runs.jsonl'));

const pageOrder = ['static', 'timers', 'random', 'slow', 'app'];
const md = ['| page | mode | runs (errors) | screenshot | serialised page | request order | console | all four | screenshot, tolerant (<=0.1% px) | distinct shots / pages / request orders / consoles |', '|---|---|---|---|---|---|---|---|---|---|'];
for (const s of summary.sort((a, b) => pageOrder.indexOf(a.page) - pageOrder.indexOf(b.page) || a.mode.localeCompare(b.mode, 'en', { numeric: true }))) {
  if (!s.ref_run && s.ref_run !== 0) { md.push(`| ${s.page} | ${s.mode} | ${s.runs} (${s.errors}) | no successful run | | | | | | |`); continue; }
  const n = s.runs - s.errors, pct = x => `${s.identical[x]}/${n}`;
  md.push(`| ${s.page} | ${s.mode} | ${s.runs} (${s.errors}) | ${pct('shot')} | ${pct('dom')} | ${pct('requests')} | ${pct('console')} | ${pct('all')} | ${s.shot_tolerant_identical}/${n} | ${s.distinct.shot} / ${s.distinct.dom} / ${s.distinct.requests} / ${s.distinct.console} |`);
}
fs.writeFileSync(path.join(OUT, 'table.md'), md.join('\n') + '\n');
console.log(md.join('\n'));

// Proof checks: the varying pages really vary with no controls, and nothing is vacuous.
let bad = 0;
for (const p of ['random', 'timers', 'slow']) {
  const s = summary.find(x => x.page === p && x.mode === '1');
  if (!s || s.ref_run === null) { console.log(`CHECK FAILED: no successful runs for ${p} mode 1`); bad++; continue; }
  if (s.identical.all === s.runs - s.errors) { console.log(`CHECK FAILED: ${p} mode 1 never differed from its first run, so "identical" would mean nothing`); bad++; }
  else console.log(`check ok: ${p} mode 1 varies (${s.identical.all}/${s.runs - s.errors} runs identical to the first on all four channels)`);
}
for (const s of summary) if (s.ref_run === null) { console.log(`CHECK FAILED: ${s.page} mode ${s.mode} has no successful run`); bad++; }
process.exit(bad ? 1 : 0);
