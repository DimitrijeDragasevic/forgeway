// Usage (on the host or in the VM; needs only node): node test/recordings.js
// Proves, with made-up series and no browser, the parts that make the recording a stated input of a run: the feature
// classes of a recorded order and its key (recordings.js), the rule that chooses the recordings the long cells replay
// (most frequent order first, then each class that occurred by its most frequent order, then the next orders by
// frequency up to SPREAD), the names of all orders, the wording of the classes that did not occur, the check a repeat
// makes of the first run's recordings (a .DS_Store ignored), and that the made-up app orders do not depend on the visit they are built from (made-up.js).
// Exits 1 at the first failed case.
const assert = require('assert');
// lib.js loads playwright for its browser helpers; nothing here uses them, so a stand-in is enough.
const Module = require('module'), load = Module._load;
Module._load = function (req, ...a) { return req === 'playwright' ? { chromium: {} } : load.call(this, req, ...a); };
const R = require('../harness/recordings');
const MU = require('../harness/made-up');
const fs = require('fs'), os = require('os'), path = require('path');
let passed = 0;
const pass = msg => { passed++; console.log('ok:', msg); };

// a recording whose answers arrived in the order given: [type, path] per answer
const rec = answers => ({ log: { entries: answers.map(([type, p], i) => ({ _resourceType: type, _arrival: i, request: { method: 'GET', url: 'http://127.0.0.1:8080' + p } })) } });
const DOC = ['document', '/'], CSS = ['stylesheet', '/a.css'], JS1 = ['script', '/1.js'], JS2 = ['script', '/2.js'], IMG = ['image', '/i.png'], XHR = ['xhr', '/d.json'], FETCH = ['fetch', '/f.json'];
const NONE = rec([DOC, CSS, JS1, JS2, XHR, IMG]), NONE2 = rec([DOC, JS1, CSS, JS2, XHR, IMG]);
const ONLY_R = rec([DOC, IMG, CSS, JS1, JS2, XHR]), ONLY_X = rec([DOC, CSS, JS1, XHR, JS2, IMG]), BOTH = rec([DOC, IMG, JS1, FETCH, JS2]);

{ // features and classes: R is a renderer-made answer before a page-made one; X a fetch or XHR answer before a script
  assert.deepStrictEqual(R.featuresOf(NONE), []);
  assert.deepStrictEqual(R.featuresOf(ONLY_R), ['R']);
  assert.deepStrictEqual(R.featuresOf(ONLY_X), ['X']);
  assert.deepStrictEqual(R.featuresOf(BOTH), ['R', 'X']);
  assert.deepStrictEqual([NONE, ONLY_R, ONLY_X, BOTH].map(h => R.classOf(R.featuresOf(h))), ['none', 'R', 'X', 'R+X']);
  // an image last, or an XHR after the last script, is not a feature: only an answer before a later one of the other kind
  assert.deepStrictEqual(R.featuresOf(rec([DOC, JS1, XHR, IMG])), []);
  pass('features and classes of a recorded order');
}
const series = hars => hars.map((har, visit) => ({ visit, har }));
const pick = c => c.chosen.map(x => [x.rec, x.visit, x.class]);
// n orders of class none, each its own (a different script path), for series with many orders
const many = n => Array.from({ length: n }, (_, i) => rec([DOC, CSS, ['script', `/k${i}.js`]]));
{ // most frequent order first; then each other class that occurred, by its most frequent order; then the rest up to SPREAD
  const c = R.choose(series([ONLY_X, NONE, NONE2, NONE, ONLY_R, ONLY_X, NONE, ONLY_R, ONLY_R]));
  assert.deepStrictEqual(c.chosen.map(x => [x.rec, x.visit, x.class, x.orderCount]), [['r1', 1, 'none', 3], ['r2', 4, 'R', 3], ['r3', 0, 'X', 2], ['r4', 2, 'none', 1]]);
  assert.deepStrictEqual(c.classes, { none: 4, R: 3, X: 2, 'R+X': 0 });
  assert.deepStrictEqual(c.missing, ['R+X']);
  assert.deepStrictEqual(c.orders.map(o => [o.rec, o.count]), [['r1', 3], ['r2', 3], ['r3', 2], ['r4', 1]]);
  pass('choose: the most frequent order, then one per class that occurred, then the rest; fewer than SPREAD orders are all chosen');
}
{ // one order: the one recording
  const c = R.choose(series([NONE, NONE, NONE]));
  assert.deepStrictEqual(pick(c), [['r1', 0, 'none']]);
  assert.strictEqual(c.orders.length, 1);
  pass('choose: a series with one order has one recording');
}
{ // more orders than SPREAD: SPREAD are chosen, a class that occurred once among them; every order is named
  const hars = [...many(12), ONLY_X];
  const c = R.choose(series(hars));
  assert.strictEqual(R.SPREAD, 8);
  assert.strictEqual(c.chosen.length, 8);
  assert.deepStrictEqual(c.chosen.slice(0, 2).map(x => [x.rec, x.visit, x.class, x.why]), [['r1', 0, 'none', 'most frequent order'], ['r2', 12, 'X', 'most frequent order of class X']]);
  assert.deepStrictEqual(c.chosen.slice(2).map(x => x.visit), [1, 2, 3, 4, 5, 6]);
  assert.deepStrictEqual(c.orders.map(o => o.rec), ['r1', 'r3', 'r4', 'r5', 'r6', 'r7', 'r8', 'r9', 'r10', 'r11', 'r12', 'r13', 'r2']);
  assert.deepStrictEqual(c.orders.filter(o => !c.chosen.some(x => x.rec === o.rec)).map(o => [o.rec, o.visits[0]]), [['r9', 7], ['r10', 8], ['r11', 9], ['r12', 10], ['r13', 11]]);
  pass('choose: with more orders than SPREAD, SPREAD are chosen and a class seen once is among them; every order has a name');
}
{ // the recordings after r1 and the classes are filled by frequency, not in the order first seen: of ten orders of one
  // class, k9 (3 visits) is r1 and k8 (2 visits), seen after k0..k7, is chosen next
  const k = many(10), c = R.choose(series([...k, k[9], k[9], k[8]]));
  assert.deepStrictEqual(pick(c), [['r1', 9, 'none'], ['r2', 8, 'none'], ['r3', 0, 'none'], ['r4', 1, 'none'], ['r5', 2, 'none'], ['r6', 3, 'none'], ['r7', 4, 'none'], ['r8', 5, 'none']]);
  pass('choose: the remaining recordings are filled by frequency, not in the order first seen');
}
{ // a class with two orders is replayed by its more frequent one, even when the less frequent one came first
  const ONLY_X2 = rec([DOC, CSS, XHR, JS1, JS2, IMG]);
  assert.deepStrictEqual(R.featuresOf(ONLY_X2), ['X']);
  const c = R.choose(series([...many(9).flatMap(h => [h, h]), ONLY_X, ONLY_X2, ONLY_X2]));
  assert.deepStrictEqual(c.chosen[1], { rec: 'r2', visit: 19, class: 'X', orderCount: 2, why: 'most frequent order of class X' });
  assert.ok(!c.chosen.some(x => x.visit === 18));
  pass('choose: a class is replayed by its most frequent order');
}
{ // a tie between orders goes to the order seen first; a class whose most frequent order is r1 is not chosen twice
  const c = R.choose(series([ONLY_X, NONE, NONE, ONLY_X]));
  assert.deepStrictEqual(c.chosen.map(x => [x.rec, x.visit, x.class, x.why]), [['r1', 0, 'X', 'most frequent order'], ['r2', 1, 'none', 'most frequent order of class none']]);
  pass('choose: ties go to the order seen first; every class at most once');
}
{ // the order key keeps the query string: two visits that differ only in a query are two orders
  const q = s => rec([DOC, JS1, ['xhr', '/d.json?page=' + s]]);
  assert.deepStrictEqual(R.orderOf(q(1)), ['document /', 'script /1.js', 'xhr /d.json?page=1']);
  assert.strictEqual(R.choose(series([q(1), q(2)])).orders.length, 2);
  pass('the recorded order keeps the query string');
}
{ // the classes that did not occur are named as classes, so the class none is not read as "no class"
  assert.strictEqual(R.missingText([]), 'Every class occurred.');
  assert.strictEqual(R.missingText(['none', 'R+X']), 'Classes that did not occur: class none, class R+X.');
  pass('the classes that did not occur: none of them, and the class none');
}
{ // a repeat's check of the first run's recordings: the same files pass; a changed, a missing, an added file or a
  // recording named in recordings.json and absent fail
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'recordings-'));
  try {
    const w = (f, t) => { fs.mkdirSync(path.dirname(path.join(dir, f)), { recursive: true }); fs.writeFileSync(path.join(dir, f), t); };
    w('recordings.json', JSON.stringify({ pages: { app: { orders: [{ rec: 'r1' }, { rec: 'r2' }] } } })); w('app/r1.har', 'one'); w('app/r2.har', 'two');
    const record = R.hashDir(dir);
    assert.deepStrictEqual(Object.keys(record.files), ['app/r1.har', 'app/r2.har', 'recordings.json']);
    assert.deepStrictEqual(R.verifyRecordings(dir, record), { ok: true, hash: record.hash, files: 3, problems: [] });
    w('app/r2.har', 'TWO');
    assert.deepStrictEqual(R.verifyRecordings(dir, record).problems, ['changed: app/r2.har']);
    fs.rmSync(path.join(dir, 'app/r2.har'));
    assert.deepStrictEqual(R.verifyRecordings(dir, record).problems, ['named in recordings.json and missing: app/r2.har']);
    w('app/r2.har', 'two'); w('app/r3.har', 'three');
    assert.deepStrictEqual(R.verifyRecordings(dir, record).problems, ['not in the first run\'s record: app/r3.har']);
    fs.rmSync(path.join(dir, 'app/r3.har'));
    assert.strictEqual(R.verifyRecordings(dir, record).ok, true);
    // a .DS_Store that Finder leaves on the host is not a recording: neither hashed nor reported
    w('.DS_Store', 'x'); w('app/.DS_Store', 'x');
    assert.deepStrictEqual(R.verifyRecordings(dir, record), { ok: true, hash: record.hash, files: 3, problems: [] });
  } finally { fs.rmSync(dir, { recursive: true, force: true }); }
  pass('the repeat\'s check of the recordings: the same files pass, also with a .DS_Store added; changed, missing, added or named-and-absent fail');
}
{ // the made-up app orders read the same from any visit: two visits with different recorded orders give the same HAR
  const files = MU.APP_ORDERS['image-third'];
  const body = p => ({ text: 'body of ' + p });
  const type = p => (p === '' ? 'document' : p.endsWith('.css') ? 'stylesheet' : p.endsWith('.png') ? 'image' : p.endsWith('.json') ? 'xhr' : 'script');
  const visit = order => ({ log: { entries: order.map((p, i) => ({ _resourceType: type(p), _arrival: i, time: 7 * i + 3, startedDateTime: new Date(1e12 + i).toISOString(),
    request: { method: 'GET', url: 'http://127.0.0.1:8080/app/' + p }, response: { status: 200, headers: [{ name: 'Content-Type', value: 'x/' + type(p) }], content: body(p) } })) } });
  const a = visit(files), b = visit([...files].reverse());
  for (const name of Object.keys(MU.APP_ORDERS)) {
    const x = MU.appInOrder(a, name), y = MU.appInOrder(b, name);
    assert.deepStrictEqual(x, y);
    assert.deepStrictEqual(R.orderOf(x).map(s => s.split(' ')[1]), MU.APP_ORDERS[name].map(p => '/app/' + p));
  }
  assert.deepStrictEqual(R.featuresOf(MU.appInOrder(a, 'xhr-before-script')), ['X']);
  assert.deepStrictEqual(R.featuresOf(MU.appInOrder(a, 'image-third')), ['R']);
  assert.throws(() => MU.appInOrder(visit(files.slice(1)), 'image-third'), /are not the order's/);
  pass('made-up app orders: the same recording from any visit, in the stated order and class; a visit with other answers is refused');
}
console.log(`${passed} cases passed`);
