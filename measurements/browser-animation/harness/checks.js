// The measures and the checks, on the records of a series (runs.jsonl: one record per run, harness/lib.js runOne).
// No browser is needed; test/checks.js proves each check on made-up records.
const L = require('./lib');

const SIGNALS = ['shot', 'dom'];
const cellId = r => `${r.page}|${r.variant}`;
const ok = r => !r.error;
const failLimit = runs => Math.max(1, Math.floor(runs * L.FAIL_SHARE));
const outcome = (r, sig) => (ok(r) ? (sig === 'all' ? `${r.shot}+${r.dom}` : r[sig]) : `failed:${r.run}`);

// Per signal: runs identical to run 0, size of the largest group, number of distinct outcomes, and every group with
// its digest (the outcome itself), its runs and the number of distinct browser sessions it came from. A failed run is
// an outcome of its own. Groups are sorted by size, then by their first run.
function signalStats(runs, sig) {
  const by = new Map();
  for (const r of [...runs].sort((a, b) => a.run - b.run)) {
    const o = outcome(r, sig);
    if (!by.has(o)) by.set(o, []);
    by.get(o).push(r);
  }
  const groups = [...by.entries()].map(([o, rs]) => ({
    ...(o.startsWith('failed:') ? { failed: true } : sig === 'all' ? { shot: rs[0].shot, dom: rs[0].dom } : { sha256: o }),
    runs: rs.length, firstRun: rs[0].run, members: rs.map(r => r.run), sessions: new Set(rs.map(r => r.session && r.session.key).filter(Boolean)).size,
  })).sort((a, b) => b.runs - a.runs || a.firstRun - b.firstRun);
  const r0 = runs.find(r => r.run === 0);
  const first = r0 && ok(r0) ? by.get(outcome(r0, sig)).length : 0;
  return { first, largest: groups.length ? groups[0].runs : 0, distinct: groups.length, groups };
}

const cellsOf = records => {
  const m = new Map();
  for (const r of records) { const id = cellId(r); if (!m.has(id)) m.set(id, []); m.get(id).push(r); }
  return m;
};

// The frameTimeTicks a variant must have sent with frame k, restated here from the definition in the README
// ("Variants") rather than taken from lib.js, so that a driver that steps from anywhere else is caught.
function expectedTicks(variant, r, k) {
  if (variant === 'unstepped') return null;
  if (variant === 'init') return typeof r.initMs === 'number' ? r.initMs + k * L.FRAME_MS : undefined;
  if (variant === 'base') return typeof r.baseMs === 'number' ? r.baseMs + L.NAV_VT_MS + k * L.FRAME_MS : undefined;
  return undefined;
}
// The reason a successful run's frames do not follow its variant's definition, or null.
function anchorProblem(r) {
  const n = L.SETTLE_FRAMES + 1;
  if (!Array.isArray(r.frames) || r.frames.length !== n) return `${(r.frames || []).length} frames, not ${n}`;
  if (r.variant === 'init' && typeof r.initMs !== 'number') return 'no init timestamp';
  for (let i = 0; i < n; i++) {
    const f = r.frames[i], k = i + 1, want = expectedTicks(r.variant, r, k);
    if (f.k !== k) return `frame ${i} is numbered ${f.k}, not ${k}`;
    if (want === undefined) return `no definition of frame ${k} for variant ${r.variant}`;
    if (want === null) { if (f.ticks !== null) return `frame ${k} sent frameTimeTicks ${f.ticks}; this variant sends none`; continue; }
    if (typeof f.ticks !== 'number' || Math.abs(f.ticks - want) > 1e-6) return `frame ${k} sent frameTimeTicks ${f.ticks}, not ${want}`;
  }
  return null;
}

// Values and their run counts, the most frequent first.
const tally = vals => { const m = new Map(); for (const v of vals) m.set(v, (m.get(v) || 0) + 1); return [...m.entries()].map(([value, n]) => ({ value, runs: n })).sort((a, b) => b.runs - a.runs); };
// Each run's init event minus the virtual-time base in ms, to 3 decimals ('none' without an init event), tallied.
// to 3 decimals; a difference that rounds to zero from below is 0.000 too (toFixed keeps the sign: -0.000)
const ms3 = x => (Math.abs(x) < 0.0005 ? 0 : x).toFixed(3);
const initOffsets = runs => tally(runs.map(r => (typeof r.initMs === 'number' && typeof r.baseMs === 'number' ? ms3(r.initMs - r.baseMs) : 'none')));

// The distinct browser versions the successful runs report (lib.js runOne reads each from the browser it launched).
const browserVersions = records => [...new Set(records.filter(r => ok(r) && r.browser).map(r => r.browser))].sort();
// The series' browser version: the one version every successful run reports, or null (none, a run without one, or
// several; checkSeries then fails).
function browserVersion(records) {
  const v = browserVersions(records);
  return v.length === 1 && records.every(r => !ok(r) || r.browser) ? v[0] : null;
}

// Every check of a series. Returns lines "check ok: ..." and "CHECK FAILED: ..." in a fixed order.
// runs: the runs per cell the series was asked for; tag: quick or full.
function checkSeries(records, { runs, tag }) {
  const lines = [], pass = m => lines.push('check ok: ' + m), fail = m => lines.push('CHECK FAILED: ' + m);
  const cells = cellsOf(records);
  const expected = L.PAGE_KEYS.flatMap(p => L.VARIANT_KEYS.map(v => `${p}|${v}`));

  // the run count a full run fixes
  if (tag === 'full' && runs !== L.FULL_RUNS) fail(`a full run takes ${L.FULL_RUNS} runs per cell, this one ${runs}`);
  else pass(`${runs} runs per cell asked for (${tag} run)`);

  // the unstepped control: without it no stepped variant can be compared with what Chromium does on its own clock
  for (const p of L.PAGE_KEYS) {
    const ctl = cells.get(`${p}|unstepped`) || [];
    const okRuns = ctl.filter(ok).length;
    if (!ctl.length) fail(`${p}: no unstepped control; the stepped variants have nothing to be compared with`);
    else if (!okRuns) fail(`${p}: every run of the unstepped control failed (${ctl.length}); the stepped variants have nothing to be compared with`);
    else pass(`${p}: unstepped control present, ${okRuns} of ${ctl.length} runs succeeded`);
  }

  // every cell present with its run count, runs numbered 0..runs-1 once, and nothing not asked for
  const unexpected = [...cells.keys()].filter(c => !expected.includes(c));
  if (unexpected.length) fail(`cells not part of the series: ${unexpected.join(', ')}`);
  for (const c of expected) {
    const rs = cells.get(c) || [];
    const nums = rs.map(r => r.run).sort((a, b) => a - b);
    if (rs.length !== runs || nums.some((n, i) => n !== i)) fail(`${c}: runs ${rs.length ? nums.join(',') : 'none'}, wanted 0..${runs - 1} once each`);
    else pass(`${c}: ${runs} runs`);
  }

  // failed runs: an outcome of their own, but at most max(1, FAIL_SHARE of the cell): above it the harness, not the
  // browser, decided the outcome
  for (const c of expected) {
    const rs = cells.get(c) || [], failed = rs.filter(r => !ok(r)), limit = failLimit(runs);
    if (failed.length > limit) fail(`${c}: ${failed.length} failed runs, more than ${limit}; first: ${failed[0].error}`);
    else pass(`${c}: ${failed.length} failed runs (at most ${limit})`);
  }

  // sessions: every run that started a browser names its process, no two runs name the same one, and every cell's
  // outcomes come from at least 2 distinct processes, so that its groups compare separate browser sessions
  const seen = new Map(), dup = [], missing = [];
  for (const r of records) {
    const key = r.session && r.session.key;
    if (!key) { if (ok(r)) missing.push(`${cellId(r)} run ${r.run}`); continue; }
    if (seen.has(key)) dup.push(`${seen.get(key)} and ${cellId(r)} run ${r.run} (${key})`); else seen.set(key, `${cellId(r)} run ${r.run}`);
  }
  if (missing.length) fail(`successful runs without a browser session: ${missing.slice(0, 5).join('; ')}${missing.length > 5 ? ` and ${missing.length - 5} more` : ''}`);
  if (dup.length) fail(`runs that share one browser session, so their hashes are not a comparison across sessions: ${dup.slice(0, 5).join('; ')}${dup.length > 5 ? ` and ${dup.length - 5} more` : ''}`);
  if (!missing.length && !dup.length) pass(`every run in a browser session of its own (${seen.size} sessions)`);
  for (const c of expected) {
    const keys = new Set((cells.get(c) || []).filter(ok).map(r => r.session && r.session.key).filter(Boolean));
    if (keys.size < 2) fail(`${c}: successful runs from ${keys.size} browser session(s); a cell needs at least 2 to compare across sessions`);
    else pass(`${c}: outcomes from ${keys.size} browser sessions`);
  }

  // the browser: every successful run names the version of the browser it launched, and all name the same one, which
  // summary.json records as the series' build
  { const unnamed = records.filter(r => ok(r) && !r.browser), versions = browserVersions(records);
    if (unnamed.length) fail(`successful runs without a browser version: ${unnamed.slice(0, 5).map(r => `${cellId(r)} run ${r.run}`).join('; ')}${unnamed.length > 5 ? ` and ${unnamed.length - 5} more` : ''}`);
    if (versions.length > 1) fail(`the runs launched ${versions.length} browser versions, not one: ${versions.join(', ')}`);
    if (!unnamed.length && versions.length === 1) pass(`every successful run launched ${versions[0]}`); }

  // frameTimeTicks: what each successful run sent follows its variant's definition
  for (const c of expected) {
    const bad = (cells.get(c) || []).filter(ok).map(r => [r, anchorProblem(r)]).filter(([, p]) => p);
    if (bad.length) fail(`${c}: ${bad.length} runs whose frames do not follow the variant; run ${bad[0][0].run}: ${bad[0][1]}`);
    else pass(`${c}: every run's frameTimeTicks follow the variant`);
  }

  // the init anchor: its offset from the virtual-time base, in every successful run of an init cell. Reported, not
  // limited (the README says what it means); a successful run without it fails above, in the frameTimeTicks check.
  for (const c of expected.filter(c => c.endsWith('|init'))) {
    const offs = initOffsets((cells.get(c) || []).filter(ok));
    pass(`${c}: init − base (ms), reported, not limited: ${offs.length ? offs.map(o => `${o.value} in ${o.runs} runs`).join(', ') : 'no successful run'}`);
  }

  // the still page: with nothing animated, one screenshot and one serialised page in every variant, or the screenshot
  // method itself varies and no difference on the animated page can be put down to its animations
  for (const p of L.PAGE_KEYS.filter(p => !L.PAGES[p].animated)) {
    for (const v of L.VARIANT_KEYS) {
      const rs = (cells.get(`${p}|${v}`) || []).filter(ok);
      const d = SIGNALS.map(s => [s, new Set(rs.map(r => r[s])).size]);
      if (d.some(([, n]) => n > 1)) fail(`${p}|${v}: ${d.map(([s, n]) => `${n} distinct ${s}`).join(', ')}; a page with nothing animated must give one of each`);
      else pass(`${p}|${v}: one screenshot and one serialised page`);
    }
  }
  return lines;
}

// summary.json: per cell, the measures and every group's digests for each signal and for both together, the init event's
// offset from the virtual-time base, and the animations' start times at capture; with every session key of the series,
// so that compare.js can tell whether two series share a browser session.
function summarize(records, { runs, tag }) {
  const cells = cellsOf(records);
  const out = [];
  for (const p of L.PAGE_KEYS) for (const v of L.VARIANT_KEYS) {
    const rs = cells.get(`${p}|${v}`) || [], good = rs.filter(ok);
    out.push({
      page: p, variant: v, runs: rs.length, failed: rs.length - good.length,
      sessions: new Set(good.map(r => r.session && r.session.key).filter(Boolean)).size,
      stats: Object.fromEntries([...SIGNALS, 'all'].map(s => [s, signalStats(rs, s)])),
      initOffsetMs: initOffsets(good),
      animationStarts: tally(good.map(r => JSON.stringify(((r.probe && r.probe.animations) || []).map(a => a.start)))),
      errors: tally(rs.filter(r => !ok(r)).map(r => r.error)),
    });
  }
  return { tag, runsPerCell: runs, sessions: [...new Set(records.map(r => r.session && r.session.key).filter(Boolean))].sort(), cells: out };
}

// The largest group of a signal's successful runs: { digest }, { tie: n } when n groups share the largest size (among
// them the case where every successful run is distinct), or null when no run succeeded. A tie names no largest group.
function largest(stats, sig) {
  const gs = stats.groups.filter(g => !g.failed);
  if (!gs.length) return null;
  const n = gs.filter(g => g.runs === gs[0].runs).length;
  return n > 1 ? { tie: n } : { digest: sig === 'all' ? `${gs[0].shot}+${gs[0].dom}` : gs[0].sha256 };
}
// Two largest groups compared: 'same' or 'differs' when each side has one; 'tie' when either side has a tie for the
// largest group; 'n/a' when either side has no successful run.
function compareLargest(x, y, sig) {
  const a = largest(x, sig), b = largest(y, sig);
  if (!a || !b) return 'n/a';
  if (a.tie || b.tie) return 'tie';
  return a.digest === b.digest ? 'same' : 'differs';
}

module.exports = { SIGNALS, cellId, failLimit, signalStats, expectedTicks, anchorProblem, checkSeries, summarize, largest, compareLargest, browserVersion };
