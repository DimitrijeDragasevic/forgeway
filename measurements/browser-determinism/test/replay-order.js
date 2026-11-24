// Usage (in the VM, from ~/bd): node test/replay-order.js [--runs N]
// Proves that a real page consumes the ordered replay's answers in the order they are released. The slow page is
// answered from a made-up recording in which all eight first answers have the same delay and the reverse of request
// order, so all eight are ready at once and only the replay decides how they reach the page; the eight follow-up
// answers are recorded the same way. In every run of both builds, the release order must be the recorded order and
// the page's console order must be the release order. Releasing ready answers in one event-loop turn fails this test.
// Exits 1 on any difference or failed run. Needs no server: every request is answered by the replay.
const fs = require('fs'), os = require('os'), path = require('path');
const L = require('../harness/lib');
const { series } = require('../harness/consume');
const arg = (k, d) => { const i = process.argv.indexOf('--' + k); return i > 0 ? process.argv[i + 1] : d; };
const RUNS = +arg('runs', 20);

const T0 = Date.UTC(2026, 0, 1);
// start and duration agree with _arrival, so a replay that orders by recorded end time gives the same order
const entry = (url, type, startMs, time, arrival, body, ctype) => ({ _resourceType: type, _arrival: arrival, time,
  startedDateTime: new Date(T0 + startMs).toISOString(), request: { method: 'GET', url: L.BASE + url },
  response: { status: 200, headers: [{ name: 'content-type', value: ctype }], content: { text: body } } });
const entries = [entry('/slow.html', 'document', 0, 1, 0, fs.readFileSync(path.join(__dirname, '../site/slow.html'), 'utf8'), 'text/html')];
for (let id = 1; id <= 8; id++) {
  entries.push(entry('/api/slow?id=' + id, 'fetch', 10, 30 + (9 - id) / 100, 9 - id, JSON.stringify({ id, nonce: 'n' + id }), 'application/json'));
  entries.push(entry('/api/detail?id=' + id, 'fetch', 100, 1 + (9 - id) / 100, 17 - id, JSON.stringify({ id, nonce: 'd' + id }), 'application/json'));
}
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'replay-order-')), har = path.join(dir, 'slow.har');
fs.writeFileSync(har, JSON.stringify({ log: { entries } }));

(async () => {
  let bad = 0;
  for (const build of ['full', 'shell']) {
    const s = await series(build, har, L.RELEASE_GAP_MS, RUNS, 2);
    const ok = s.failed === 0 && s.releasedInRecordedOrder === RUNS && s.consumedInReleaseOrder === RUNS;
    if (!ok) bad++;
    console.log(`${ok ? 'ok' : 'FAILED'}: ${build} build, ${RUNS} runs: released in recorded order ${s.releasedInRecordedOrder}, ` +
      `consumed in release order ${s.consumedInReleaseOrder}, failed ${s.failed}${s.failures.length ? ' (' + s.failures.join('; ') + ')' : ''}`);
  }
  fs.rmSync(dir, { recursive: true, force: true });
  process.exit(bad ? 1 : 0);
})().catch(e => { console.error(e); process.exit(1); });
