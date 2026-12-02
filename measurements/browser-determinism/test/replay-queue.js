// Usage (on the host, from a clean checkout; needs only node): node test/replay-queue.js
// Proves the ordered replay's queue (harness/lib.js orderedReplay) with stand-in routes and made-up recordings, no
// browser: answers go out in recorded order, one at a time, each after the previous fulfil resolved plus the release
// gap, no earlier than their recorded delay; the bounded wait (failure kind stall); how renderer-made answers are ordered;
// and the refusals (an unrecorded request: kind unrecorded); a run keeps its first failure and that failure's kind.
// Every case but the first runs the queue on a stepped clock of its own (orderedReplay's clock option): its timers fire
// in order of their time, each once every promise the previous one started has settled, so the cases give the same
// times, exactly, on a loaded host. The first case runs on the real clock that every run uses, with lower bounds only.
// Exits 1 at the first failed case.
const assert = require('assert'), fs = require('fs'), os = require('os'), path = require('path');
// lib.js loads playwright for its browser helpers; the queue does not use it, so a stand-in is enough here.
const Module = require('module'), load = Module._load;
Module._load = function (req, ...a) { return req === 'playwright' ? { chromium: {} } : load.call(this, req, ...a); };
const L = require('../harness/lib');
const TMP = fs.mkdtempSync(path.join(os.tmpdir(), 'replay-queue-'));
process.on('exit', () => fs.rmSync(TMP, { recursive: true, force: true }));
let passed = 0;
const pass = (...msg) => { passed++; console.log('ok:', ...msg); };
const G = L.RELEASE_GAP_MS, FUL_MS = 15; // each fake fulfil takes FUL_MS to resolve
const entry = (url, arrival, time, type) => ({ _resourceType: type, _arrival: arrival, startedDateTime: '2026-01-01T00:00:00Z', time,
  request: { method: 'GET', url }, response: { status: 200, headers: [{ name: 'content-type', value: 'text/plain' }, { name: 'content-length', value: '1' }], content: { text: url.slice(-1) } } });
const harOf = (name, entries) => { const f = path.join(TMP, name); fs.writeFileSync(f, JSON.stringify({ log: { entries } })); return f; };
// A Node timer can fire up to about 1 ms before its time (it rounds to whole ms), so on the real clock an answer recorded at
// 100 ms may start at 99. The real-clock case allows TIMER_ROUNDING_MS of that and no more. This is in the test only: the
// replay itself still waits the full recorded delay.
const TIMER_ROUNDING_MS = 2;
// Indexes of the rows of log (start ms in column 2) that started more than TIMER_ROUNDING_MS before their delay.
const startedEarly = (log, delays, tol = TIMER_ROUNDING_MS) => log.map((r, i) => r[2] < delays[i] - tol ? i : -1).filter(i => i >= 0);
const realSleep = ms => new Promise(r => setTimeout(r, ms));
// A stepped clock: now() is the time of the timer that fired last; run(ms) fires every timer due within ms, in order of
// time (then of setting), letting all promises settle (setImmediate) after each, and ends at now + ms.
function steppedClock() {
  let now = 0, ids = 0; const timers = new Map();
  const clock = { now: () => now, setTimeout: (fn, ms) => { const id = ++ids; timers.set(id, { at: now + Math.max(0, ms || 0), fn, id }); return id; }, clearTimeout: id => timers.delete(id) };
  const settle = () => new Promise(r => setImmediate(r));
  async function run(ms) {
    const end = now + ms; await settle();
    for (let t; (t = [...timers.values()].filter(x => x.at <= end).sort((a, b) => a.at - b.at || a.id - b.id)[0]); ) { timers.delete(t.id); now = t.at; t.fn(); await settle(); }
    now = end;
  }
  return { clock, run, sleep: ms => new Promise(r => clock.setTimeout(r, ms)) };
}
// stand-in route and request; log rows: [kind, letter, start ms, end ms, content-length header]
function fake(url, log, c) {
  return [{ fulfill: async o => { const s = c.now(); await c.sleep(FUL_MS); log.push(['fulfill', url.slice(-1), s, c.now(), o.headers['content-length']]); },
    abort: async () => log.push(['abort', url.slice(-1), c.now()]) }, { method: () => 'GET', url: () => url }];
}
const order = log => log.map(x => x[0] + x[1]);
const at = log => log.map(x => x[1] + '@' + x[2]).join(' ');
const spaced = (log, gap = G) => { for (let i = 1; i < log.length; i++) assert.strictEqual(log[i][2], log[i - 1][3] + gap, `fulfil ${i} did not start ${gap} ms after the previous ended: ` + JSON.stringify(log)); };
const har = harOf('t.har', [entry('http://h/A', 1, 100), entry('http://h/B', 0, 50), entry('http://h/C', 2, 400)]);
// a replay on its own stepped clock
const stepped = (file, o = {}) => { const k = steppedClock(); return { ...k, rp: L.orderedReplay(file, { ...o, clock: k.clock }), now: k.clock.now }; };

(async () => {
  { // on the real clock: requested A, C, B, released in recorded order (_arrival) B, A, C, each no earlier than its delay
    const rp = L.orderedReplay(har), log = [], t0 = Date.now();
    const real = { now: () => Date.now() - t0, sleep: realSleep };
    for (const u of ['A', 'C', 'B']) rp.handler(...fake('http://h/' + u, log, real));
    for (let i = 0; i < 100 && log.length < 3; i++) await realSleep(50);
    rp.stop();
    assert.deepStrictEqual(order(log), ['fulfillB', 'fulfillA', 'fulfillC']);
    assert.deepStrictEqual(startedEarly(log, [50, 100, 400]), [], 'no earlier than the recorded delay, less timer rounding: ' + JSON.stringify(log));
    assert.strictEqual(log[0][4], undefined, 'content-length stripped'); assert.strictEqual(rp.failure(), null);
    pass('recorded order and delay, real clock', at(log));
  }
  { // the real-clock bound: an answer at the rounding edge passes, one just past it and one far too early fail
    assert.deepStrictEqual(startedEarly([['fulfill', 'A', 100 - TIMER_ROUNDING_MS]], [100]), [], 'at the rounding edge');
    assert.deepStrictEqual(startedEarly([['fulfill', 'A', 99]], [100]), [], 'the 99 ms start seen on a real run');
    assert.deepStrictEqual(startedEarly([['fulfill', 'A', 100 - TIMER_ROUNDING_MS - 1]], [100]), [0], 'just past the edge');
    assert.deepStrictEqual(startedEarly([['fulfill', 'A', 50], ['fulfill', 'B', 100]], [100, 100]), [0], 'half the delay');
    pass('real-clock bound: rounding allowed, early start refused');
  }
  { // the same on the stepped clock: each answer goes out at its delay or when the one before it is done, exactly
    const k = stepped(har), log = [];
    for (const u of ['A', 'C', 'B']) k.rp.handler(...fake('http://h/' + u, log, k));
    await k.run(600); k.rp.stop();
    assert.deepStrictEqual(log.map(x => x.slice(0, 4)), [['fulfill', 'B', 50, 65], ['fulfill', 'A', 100, 115], ['fulfill', 'C', 400, 415]]);
    assert.strictEqual(k.rp.failure(), null);
    pass('recorded order and delay, stepped clock', at(log));
  }
  { // eight answers ready in the same turn: one at a time, each after the previous fulfil resolved plus the gap
    const h = harOf('t4.har', [...'STUVWXYZ'].map((c, i) => entry('http://h/' + c, 7 - i, 30)));
    const k = stepped(h), log = [];
    for (const c of 'STUVWXYZ') k.rp.handler(...fake('http://h/' + c, log, k));
    await k.run(30 + 8 * (FUL_MS + G) + 200); k.rp.stop();
    assert.deepStrictEqual(order(log), [...'ZYXWVUTS'].map(c => 'fulfill' + c)); assert.strictEqual(log[0][2], 30); spaced(log); assert.strictEqual(k.rp.failure(), null);
    pass('same-turn answers released one at a time', at(log));
  }
  { // gapMs 0 still serialises: each fulfil starts when the previous one resolved
    const k = stepped(path.join(TMP, 't4.har'), { gapMs: 0 }), log = [];
    for (const c of 'STUVWXYZ') k.rp.handler(...fake('http://h/' + c, log, k));
    await k.run(30 + 8 * FUL_MS + 200); k.rp.stop();
    assert.strictEqual(log.length, 8); spaced(log, 0);
    pass('gap 0 releases one at a time');
  }
  { // the bounded wait counts from when an answer began to wait (its delay passed), not from its request:
    // A (delay 300) requested, B (earlier in recorded order) never; the run fails at 300 + ORDER_WAIT_MS and A is aborted
    const h = harOf('t5.har', [entry('http://h/A', 1, 300), entry('http://h/B', 0, 10, 'fetch')]);
    const k = stepped(h), log = [];
    k.rp.handler(...fake('http://h/A', log, k));
    await k.run(300 + L.ORDER_WAIT_MS - 1);
    assert.strictEqual(k.rp.failure(), null, 'failed before the answer had waited ORDER_WAIT_MS: ' + k.rp.failure());
    await k.run(1); k.rp.stop();
    assert.match(k.rp.failure() || '', new RegExp(`GET http://h/B \\(fetch\\), next in recorded order, was not requested within ${L.ORDER_WAIT_MS} ms while 1 answer\\(s\\) waited for it`));
    assert.strictEqual(k.rp.failureKind(), 'stall');
    assert.deepStrictEqual(log, [['abort', 'A', 300 + L.ORDER_WAIT_MS]]);
    pass('bounded wait from the start of the wait ->', k.rp.failure(), '@', log[0][2]);
  }
  { // an image recorded before a script, requested only after the script is answered (a CSS background under frame
    // control): the script is not held for it, and the image goes out after its own delay
    const h2 = harOf('t2.har', [entry('http://h/I', 0, 20, 'image'), entry('http://h/S', 1, 60, 'script')]);
    const k = stepped(h2), log = [];
    const [r, q] = fake('http://h/S', log, k), f = r.fulfill;
    r.fulfill = async o => { await f(o); k.rp.handler(...fake('http://h/I', log, k)); };
    k.rp.handler(r, q); await k.run(L.ORDER_WAIT_MS + 300); k.rp.stop();
    assert.strictEqual(k.rp.failure(), null, 'no failure: ' + k.rp.failure());
    assert.deepStrictEqual(log.map(x => x.slice(0, 4)), [['fulfill', 'S', 60, 75], ['fulfill', 'I', 95, 110]], 'the image 20 ms after its request');
    pass('renderer-made request is not held against page-made answers', at(log));
  }
  { // the same recording with total: true (mode 2ot) keeps the image in the one order: the script waits, the run fails
    const k = stepped(path.join(TMP, 't2.har'), { total: true }), log = [];
    k.rp.handler(...fake('http://h/S', log, k)); await k.run(60 + L.ORDER_WAIT_MS + 300); k.rp.stop();
    assert.match(k.rp.failure() || '', /GET http:\/\/h\/I \(image\), next in recorded order, was not requested/); assert.strictEqual(k.rp.failureKind(), 'stall');
    assert.deepStrictEqual(log, [['abort', 'S', 60 + L.ORDER_WAIT_MS]]);
    pass('total order keeps the image in order ->', k.rp.failure());
  }
  { // renderer answers pending together go out in recorded order, not in order of their delays: J (_arrival 0, delay 30)
    // before K (_arrival 1, delay 10), and spaced
    const h3 = harOf('t3.har', [entry('http://h/K', 1, 10, 'image'), entry('http://h/J', 0, 30, 'font')]);
    const k = stepped(h3), log = [];
    k.rp.handler(...fake('http://h/K', log, k)); k.rp.handler(...fake('http://h/J', log, k)); await k.run(200); k.rp.stop();
    assert.deepStrictEqual(log.map(x => x.slice(0, 4)), [['fulfill', 'J', 30, 45], ['fulfill', 'K', 50, 65]]); assert.strictEqual(k.rp.failure(), null);
    pass('pending renderer answers keep recorded order', at(log));
  }
  { // a renderer answer never waits for an earlier-recorded renderer request that has not been made
    const k = stepped(path.join(TMP, 't3.har')), log = [];
    k.rp.handler(...fake('http://h/K', log, k)); await k.run(300); k.rp.stop();
    assert.deepStrictEqual(log.map(x => x.slice(0, 4)), [['fulfill', 'K', 10, 25]], 'K released on its own delay');
    assert.strictEqual(k.rp.failure(), null);
    pass('renderer answer does not wait for an unmade request');
  }
  { // a page-made and a renderer-made answer both releasable (both became ready while A was going out): the one earlier
    // in recorded order goes first, in the same lane
    const h6 = harOf('t6.har', [entry('http://h/A', 0, 5, 'script'), entry('http://h/R', 1, 8, 'image'), entry('http://h/P', 2, 8, 'script')]);
    const k = stepped(h6), log = [];
    for (const c of 'PRA') k.rp.handler(...fake('http://h/' + c, log, k));
    await k.run(200); k.rp.stop();
    assert.deepStrictEqual(order(log), ['fulfillA', 'fulfillR', 'fulfillP']); assert.strictEqual(log[0][2], 5); spaced(log); assert.strictEqual(k.rp.failure(), null);
    pass('one lane for page-made and renderer-made answers, lower _arrival first', at(log));
  }
  { // after a stall, the late request for the awaited answer is refused, but the run's failure and its kind stay the
    // first one's (stall), so the tryout reads the stall, not the refusal that follows from it
    const h = harOf('t5b.har', [entry('http://h/A', 1, 300), entry('http://h/B', 0, 10, 'fetch')]);
    const k = stepped(h), log = [];
    k.rp.handler(...fake('http://h/A', log, k));
    await k.run(300 + L.ORDER_WAIT_MS);
    k.rp.handler(...fake('http://h/B', log, k)); await k.run(100); k.rp.stop();
    assert.deepStrictEqual(order(log), ['abortA', 'abortB']);
    assert.match(k.rp.failure() || '', /GET http:\/\/h\/B \(fetch\), next in recorded order, was not requested/); assert.strictEqual(k.rp.failureKind(), 'stall');
    pass('the first failure and its kind are kept: a stall, then a refused request ->', k.rp.failureKind());
  }
  { // a request not in the recording is aborted and fails the run
    const k = stepped(har), log = [];
    k.rp.handler(...fake('http://h/X', log, k)); k.rp.stop();
    assert.match(k.rp.failure(), /not in the recording: GET http:\/\/h\/X/); assert.strictEqual(k.rp.failureKind(), 'unrecorded'); assert.deepStrictEqual(log.map(x => x[0]), ['abort']);
    pass('unknown request ->', k.rp.failure());
  }
  { // only B requested: released; A and C never requested and nothing waits for them, so no failure
    const k = stepped(har), log = [];
    k.rp.handler(...fake('http://h/B', log, k)); await k.run(L.ORDER_WAIT_MS + 300); k.rp.stop();
    assert.deepStrictEqual(order(log), ['fulfillB']); assert.strictEqual(k.rp.failure(), null);
    pass('unrequested recorded entries are not a failure');
  }
  { // a recording without the sequence number is refused, not replayed in some other order
    const h7 = harOf('t7.har', [{ ...entry('http://h/A', 0, 1), _arrival: undefined }]);
    assert.throws(() => L.orderedReplay(h7), /entry 0 has no _arrival; record with harness\/record-har.js/);
    pass('recording without _arrival refused');
  }
  console.log(`${passed} cases passed`);
})().catch(e => { console.error('FAIL', e.message); process.exit(1); });
