// Usage (on the host or in the VM; needs only node): node test/checks.js
// Proves each check of harness/checks.js on made-up series (test/made-up.js): a correct series passes every check, in a
// quick and in a full run; each defect below makes the check meant for it fail, naming the cell. Also proves the
// session identity read from /proc (lib.js parseStatStart, procSession). Exits 1 at the first failed case.
const assert = require('assert'), fs = require('fs'), os = require('os'), path = require('path');
const K = require('../harness/checks');
const L = require('../harness/lib');
const M = require('./made-up');
let passed = 0;
const pass = msg => { passed++; console.log('ok:', msg); };
const failures = lines => lines.filter(l => l.startsWith('CHECK FAILED'));
const check = (recs, runs = 5, tag = 'quick') => K.checkSeries(recs, { runs, tag });
// the series fails, and one of its failures matches re
function caught(recs, re, msg, runs, tag) {
  const f = failures(check(recs, runs, tag));
  assert.ok(f.some(l => re.test(l)), `${msg}: no failure matching ${re}; failures: ${JSON.stringify(f)}`);
  pass(msg);
  return f;
}
const cellOf = (recs, page, variant) => recs.filter(r => r.page === page && r.variant === variant);

// --- a correct series passes
assert.deepStrictEqual(failures(check(M.series(5))), []);
pass('a correct quick series passes every check');
assert.deepStrictEqual(failures(check(M.series(L.FULL_RUNS), L.FULL_RUNS, 'full')), []);
pass('a correct full series of 100 runs per cell passes every check');

// --- run counts
caught(M.series(5), /a full run takes 100 runs per cell, this one 5/, 'a full run with fewer than 100 runs per cell fails', 5, 'full');
{ const s = M.series(5).filter(r => !(r.page === 'keyframes' && r.variant === 'base' && r.run === 3));
  caught(s, /keyframes\|base: runs 0,1,2,4, wanted 0\.\.4/, 'a cell missing a run fails'); }
{ const s = M.series(5); s.push({ ...s[0], variant: 'other' });
  caught(s, /cells not part of the series: keyframes\|other/, 'a cell not part of the series fails'); }

// --- the unstepped control
caught(M.series(5).filter(r => !(r.page === 'keyframes' && r.variant === 'unstepped')), /keyframes: no unstepped control/, 'a page without its unstepped control fails');
{ const s = M.series(5); for (const r of cellOf(s, 'keyframes', 'unstepped')) { r.error = 'x'; delete r.shot; delete r.dom; }
  caught(s, /keyframes: every run of the unstepped control failed/, 'an unstepped control whose every run failed fails'); }

// --- failed runs: at most max(1, 5%) per cell
{ const s = M.series(5); Object.assign(cellOf(s, 'still', 'init')[1], { error: 'boom' });
  assert.deepStrictEqual(failures(check(s)), []); pass('one failed run in a cell of 5 is within the limit'); }
{ const s = M.series(5); for (const r of cellOf(s, 'still', 'init').slice(1, 3)) r.error = 'boom';
  caught(s, /still\|init: 2 failed runs, more than 1; first: boom/, 'two failed runs in a cell of 5 fail'); }
assert.strictEqual(K.failLimit(100), 5); assert.strictEqual(K.failLimit(5), 1);
pass('the failure limit is max(1, 5% of the runs)');

// --- the browser version: one, reported by every successful run
assert.strictEqual(K.browserVersion(M.series(5)), M.BROWSER);
pass("a correct series' browser version is the one its runs report");
{ const s = M.series(5); cellOf(s, 'still', 'base')[2].browser = 'Chromium 160.0.1.0';
  caught(s, /the runs launched 2 browser versions, not one: Chromium 159\.0\.8154\.6, Chromium 160\.0\.1\.0/, 'runs that launched two browser versions fail');
  assert.strictEqual(K.browserVersion(s), null); pass('a series of two browser versions has no browser version'); }
{ const s = M.series(5); cellOf(s, 'keyframes', 'init')[1].browser = null;
  caught(s, /successful runs without a browser version: keyframes\|init run 1/, 'a successful run without a browser version fails');
  assert.strictEqual(K.browserVersion(s), null); }
{ const s = M.series(5); Object.assign(cellOf(s, 'keyframes', 'init')[1], { error: 'launch failed', browser: null });
  assert.deepStrictEqual(failures(check(s)), []); assert.strictEqual(K.browserVersion(s), M.BROWSER);
  pass('a failed run without a browser version leaves the series its version'); }

// --- sessions
{ const s = M.series(5); const [a, b] = [s[0], s[7]]; b.session = { ...a.session };
  caught(s, /runs that share one browser session, so their hashes are not a comparison across sessions: keyframes\|unstepped run 0 and/,
    'two runs that report the same session (boot, pid and start time) fail'); }
{ const s = M.series(5); s[4].session = null;
  caught(s, /successful runs without a browser session: still\|init run 0/, 'a successful run without a session fails'); }
// the per-cell requirement on its own: one successful run (one session), the other failed before it had a browser;
// no two runs share a session, so only the per-cell check can catch it
{ const s = M.series(2); const r1 = cellOf(s, 'keyframes', 'init')[1]; Object.assign(r1, { error: 'launch failed', session: null });
  const f = caught(s, /keyframes\|init: successful runs from 1 browser session\(s\); a cell needs at least 2/, 'a cell whose outcomes all come from one session fails', 2);
  assert.ok(!f.some(l => /share one browser session/.test(l)), 'the single-session cell is caught by the per-cell check, not the duplicate check');
  pass('the single-session cell is caught without any duplicate session'); }
// a whole cell run in one browser process: caught both ways
{ const s = M.series(5); const c = cellOf(s, 'still', 'base'); for (const r of c) r.session = { ...c[0].session };
  caught(s, /still\|base: successful runs from 1 browser session\(s\)/, 'a cell whose every run came from one process fails'); }
// the same pid with different start times: two processes, so two sessions
{ const s = M.series(5); const c = cellOf(s, 'keyframes', 'init');
  c.forEach((r, i) => { r.session = { boot: 'boot-1', pid: 4242, start: String(70000 + i), key: `boot-1:4242:${70000 + i}` }; });
  assert.deepStrictEqual(failures(check(s)), []);
  const sum = K.summarize(s, { runs: 5, tag: 'quick' }).cells.find(x => x.page === 'keyframes' && x.variant === 'init');
  assert.strictEqual(sum.sessions, 5);
  pass('runs that share a pid but have different start times count as separate sessions'); }
// the same pid and start time in another boot of the VM: another process
{ const s = M.series(5); const c = cellOf(s, 'still', 'unstepped');
  c.forEach((r, i) => { r.session = { boot: `boot-${i}`, pid: 4242, start: '70000', key: `boot-${i}:4242:70000` }; });
  assert.deepStrictEqual(failures(check(s)), []); pass('the same pid and start time in different boots count as separate sessions'); }

// --- frameTimeTicks follow the variant
{ const s = M.series(5); const r = cellOf(s, 'keyframes', 'init')[2]; r.frames = r.frames.map(f => ({ ...f, ticks: r.baseMs + 1024 + f.k * 16 }));
  caught(s, /keyframes\|init: 1 runs whose frames do not follow the variant; run 2: frame 1 sent frameTimeTicks 5040\.25, not 4018\.75/,
    'an init-variant run stepped from the virtual-time base instead of the init event fails'); }
{ const s = M.series(5); const r = cellOf(s, 'keyframes', 'init')[0]; r.frames = r.frames.map(f => ({ ...f, ticks: r.initMs + (f.k - 1) * 16 }));
  caught(s, /keyframes\|init: .*frame 1 sent frameTimeTicks 4002\.75, not 4018\.75/, 'an init-variant run off by one step (frame k at init + (k-1) × 16) fails'); }
{ const s = M.series(5); const r = cellOf(s, 'keyframes', 'init')[0]; r.frames[40] = { ...r.frames[40], ticks: r.frames[40].ticks + 0.5 };
  caught(s, /keyframes\|init: .*frame 41 sent/, 'an init-variant run whose capture frame alone is off fails'); }
{ const s = M.series(5); cellOf(s, 'still', 'init')[0].initMs = null;
  caught(s, /still\|init: .*run 0: no init timestamp/, 'a successful init-variant run without an init timestamp fails'); }
{ const s = M.series(5); const r = cellOf(s, 'keyframes', 'base')[1]; r.frames = r.frames.map(f => ({ ...f, ticks: r.initMs + f.k * 16 }));
  caught(s, /keyframes\|base: .*run 1: frame 1 sent frameTimeTicks 4018\.75, not 5040\.25/, 'a base-variant run stepped from the init event fails'); }
{ const s = M.series(5); const r = cellOf(s, 'still', 'unstepped')[0]; r.frames[5] = { ...r.frames[5], ticks: 9999 };
  caught(s, /still\|unstepped: .*frame 6 sent frameTimeTicks 9999; this variant sends none/, 'an unstepped run that sends frameTimeTicks fails'); }
{ const s = M.series(5); cellOf(s, 'keyframes', 'base')[0].frames.pop();
  caught(s, /keyframes\|base: .*run 0: 40 frames, not 41/, 'a run with a frame missing fails'); }
// a failed run is not judged on its frames (it may have stopped before them)
{ const s = M.series(5); Object.assign(cellOf(s, 'keyframes', 'init')[0], { error: 'no init', frames: [], initMs: null });
  assert.deepStrictEqual(failures(check(s)), []); pass('a failed run is not judged on its frames'); }

// --- the init anchor's offset from the base: reported for every init cell, whatever its value, and never a failure
{ const s = M.series(5); const r = cellOf(s, 'keyframes', 'init')[2]; r.initMs = M.BASE_MS + 700;
  r.frames = r.frames.map(f => ({ ...f, ticks: r.initMs + f.k * 16 })); cellOf(s, 'still', 'init')[0].error = 'boom';
  const lines = check(s);
  assert.deepStrictEqual(failures(lines), []);
  assert.ok(lines.includes('check ok: keyframes|init: init − base (ms), reported, not limited: 2.500 in 4 runs, 700.000 in 1 runs'), lines.join('\n'));
  assert.ok(lines.includes('check ok: still|init: init − base (ms), reported, not limited: 2.500 in 4 runs'), lines.join('\n'));
  assert.ok(!lines.some(l => /\|(unstepped|base): init − base/.test(l)));
  pass("checks.txt reports each init cell's init − base over its successful runs, and an unusual value fails nothing"); }
// a difference a rounding error away from zero, on either side, is one value: 0.000, never -0.000
{ const s = M.series(5); const cell = cellOf(s, 'keyframes', 'init');
  cell.forEach((r, i) => { r.initMs = r.baseMs + (i % 2 ? 1e-10 : -1e-10); r.frames = r.frames.map(f => ({ ...f, ticks: r.initMs + f.k * 16 })); });
  const lines = check(s);
  assert.ok(lines.includes('check ok: keyframes|init: init − base (ms), reported, not limited: 0.000 in 5 runs'), lines.join('\n'));
  pass('an init − base that rounds to zero from below is reported as 0.000, not as a value of its own'); }

// --- the still page
{ const s = M.series(5); cellOf(s, 'still', 'base')[3].shot = M.sha('other png');
  caught(s, /still\|base: 2 distinct shot, 1 distinct dom; a page with nothing animated must give one of each/, 'a still page with two screenshots in one variant fails'); }
{ const s = M.series(5); cellOf(s, 'still', 'unstepped')[0].dom = M.sha('other dom');
  caught(s, /still\|unstepped: 1 distinct shot, 2 distinct dom/, 'a still page with two serialised pages in one variant fails'); }
{ const s = M.series(5); cellOf(s, 'keyframes', 'unstepped')[3].shot = M.sha('other png');
  assert.deepStrictEqual(failures(check(s)), []); pass('an animated page may vary: that is the measurement, not a failed check'); }

// --- summary.json: the digests of every group, with its runs and sessions
{ const s = M.series(5); const c = cellOf(s, 'keyframes', 'unstepped'); c[1].shot = c[3].shot = M.sha('frame b'); c[4].error = 'boom';
  const sum = K.summarize(s, { runs: 5, tag: 'quick' });
  const cell = sum.cells.find(x => x.page === 'keyframes' && x.variant === 'unstepped');
  assert.deepStrictEqual(cell.stats.shot.groups.map(g => [g.sha256, g.runs, g.members, g.sessions, !!g.failed]), [
    [M.sha(M.shotText('keyframes', 'unstepped')), 2, [0, 2], 2, false], [M.sha('frame b'), 2, [1, 3], 2, false], [undefined, 1, [4], 1, true]]);
  assert.deepStrictEqual([cell.stats.shot.first, cell.stats.shot.largest, cell.stats.shot.distinct], [2, 2, 3]);
  assert.strictEqual(cell.stats.dom.groups[0].sha256, M.sha(M.domText('keyframes')));
  assert.deepStrictEqual(cell.stats.all.groups.slice(0, 2).map(g => [g.shot, g.dom]),
    [[M.sha(M.shotText('keyframes', 'unstepped')), M.sha(M.domText('keyframes'))], [M.sha('frame b'), M.sha(M.domText('keyframes'))]]);
  assert.strictEqual(sum.sessions.length, s.length);
  assert.deepStrictEqual(cell.initOffsetMs, [{ value: '2.500', runs: 4 }]);
  pass('summary.json holds the digests, runs and sessions of every group, a failed run as a group of its own'); }

// --- the session identity from /proc
{ const comm = '(chrome (x) y)';
  const fields = Array.from({ length: 50 }, (_, i) => String(i + 3)); fields[22 - 3] = '987654';
  assert.strictEqual(L.parseStatStart(`123 ${comm} ${fields.join(' ')}\n`), '987654');
  assert.throws(() => L.parseStatStart('123 (x) S 1 2'), /no start time/);
  pass('the start time is field 22 of /proc/<pid>/stat, counted after the last ")" of the command name');
  const proc = fs.mkdtempSync(path.join(os.tmpdir(), 'ba-proc-'));
  try {
    fs.mkdirSync(path.join(proc, 'sys/kernel/random'), { recursive: true }); fs.writeFileSync(path.join(proc, 'sys/kernel/random/boot_id'), 'b00t\n');
    fs.mkdirSync(path.join(proc, '77')); fs.writeFileSync(path.join(proc, '77/stat'), `77 ${comm} ${fields.join(' ')}\n`);
    const a = L.procSession(77, proc);
    assert.deepStrictEqual(a, { boot: 'b00t', pid: 77, start: '987654', key: 'b00t:77:987654' });
    fields[22 - 3] = '987700'; fs.writeFileSync(path.join(proc, '77/stat'), `77 ${comm} ${fields.join(' ')}\n`);
    assert.notStrictEqual(L.procSession(77, proc).key, a.key);
    assert.throws(() => L.procSession(undefined, proc), /browser process id not known/);
    pass('procSession keys a process by boot, pid and start time: a reused pid with a later start is another session');
  } finally { fs.rmSync(proc, { recursive: true, force: true }); }
}

console.log(`checks tests: ${passed} passed`);
