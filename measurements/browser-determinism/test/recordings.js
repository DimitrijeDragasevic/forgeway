// Usage (on the host or in the VM; needs only node): node test/recordings.js
// Proves, with made-up series and no browser, the parts that make the recording a stated input of a run: the feature
// classes of a recorded order (recordings.js), the rule that chooses the recordings the long cells replay (most
// frequent order first, then one per class that occurred, a class that did not occur stated as missing), that the
// made-up app orders do not depend on the visit they are built from (made-up.js), and which cells the tryout leaves out
// of the long run (cells.js). Exits 1 at the first failed case.
const assert = require('assert');
// lib.js loads playwright for its browser helpers; nothing here uses them, so a stand-in is enough.
const Module = require('module'), load = Module._load;
Module._load = function (req, ...a) { return req === 'playwright' ? { chromium: {} } : load.call(this, req, ...a); };
const R = require('../harness/recordings');
const MU = require('../harness/made-up');
const C = require('../harness/cells');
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
{ // most frequent order first; then one recording per other class that occurred, that class's most frequent order
  const c = R.choose(series([ONLY_X, NONE, NONE2, NONE, ONLY_R, ONLY_X, NONE, ONLY_R, ONLY_R]));
  assert.deepStrictEqual(c.chosen.map(x => [x.rec, x.visit, x.class, x.orderCount]), [['r1', 1, 'none', 3], ['r2', 4, 'R', 3], ['r3', 0, 'X', 2]]);
  assert.deepStrictEqual(c.classes, { none: 4, R: 3, X: 2, 'R+X': 0 });
  assert.deepStrictEqual(c.missing, ['R+X']);
  assert.strictEqual(c.orders.length, 4);
  assert.strictEqual(c.orders.reduce((n, o) => n + o.count, 0), 9);
  pass('choose: the most frequent order, then one per class that occurred; the class that did not occur is missing');
}
{ // a tie between orders goes to the order seen first; a class whose most frequent order is r1 is not chosen twice
  const c = R.choose(series([ONLY_X, NONE, NONE, ONLY_X]));
  assert.deepStrictEqual(c.chosen.map(x => [x.rec, x.visit, x.class]), [['r1', 0, 'X'], ['r2', 1, 'none']]);
  assert.deepStrictEqual(c.missing, ['R', 'R+X']);
  const one = R.choose(series([BOTH, BOTH]));
  assert.deepStrictEqual(one.chosen.map(x => [x.rec, x.class]), [['r1', 'R+X']]);
  assert.deepStrictEqual(one.missing, ['none', 'R', 'X']);
  pass('choose: ties go to the order seen first; every class at most once');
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
{ // tryout: a cell is left out only when every try failed the same way (numbers aside); the long run has the rest
  const recs = { pages: { app: { chosen: [{ rec: 'r1', class: 'none' }, { rec: 'r2', class: 'X' }] } } };
  const cells = C.cellsOf(recs, ['app'], ['1s', '4v', '2os']);
  assert.deepStrictEqual(cells.map(C.cellId), ['app|1s|live', 'app|4v|r1', 'app|4v|r2', 'app|2os|r1', 'app|2os|r2']);
  const row = (c, run, error) => ({ ...c, run, ...(error ? { error } : { shot: 'h' }) });
  const [, v1, v2, o1, o2] = cells;
  const tries = {
    [C.cellId(v1)]: [row(v1, 0), row(v1, 1, 'replay: x not released after 5000 ms'), row(v1, 2)],      // mixed: goes on to the long cell
    [C.cellId(v2)]: [0, 1, 2].map(r => row(v2, r, `replay: learn.json not released after ${5000 + r} ms`)), // every try, one way: left out
    [C.cellId(o1)]: [0, 1, 2].map(r => row(o1, r)),
    [C.cellId(o2)]: [row(o2, 0, 'replay: a'), row(o2, 1, 'replay: b'), row(o2, 2, 'replay: a')],             // every try, two ways: goes on
  };
  const t = C.judgeTryout(cells, tries);
  assert.deepStrictEqual(t.map(x => [C.cellId(x), x.tries, x.failed, x.excluded]), [['app|4v|r1', 3, 1, false], ['app|4v|r2', 3, 3, true], ['app|2os|r1', 3, 0, false], ['app|2os|r2', 3, 3, false]]);
  assert.strictEqual(t[1].reason, 'replay: learn.json not released after 5000 ms');
  assert.deepStrictEqual(C.expectedCells(cells, t).map(C.cellId), ['app|1s|live', 'app|4v|r1', 'app|2os|r1', 'app|2os|r2']);
  // a cell with no tries is never left out
  assert.strictEqual(C.judgeTryout(cells, {}).some(x => x.excluded), false);
  pass('tryout: only a cell whose tries all failed the same way is left out of the long run');
}
console.log(`${passed} cases passed`);
