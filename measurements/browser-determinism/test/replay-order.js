// Usage (in the VM, from ~/bd): node test/replay-order.js [--runs N]
// Proves that a real page consumes the ordered replay's answers in the order they are released. The slow page is
// answered from the made-up recording of harness/made-up.js (slowReverse): all eight first answers have the same delay
// and the reverse of request order, so all eight are ready at once and only the replay decides how they reach the page;
// the eight follow-up answers are recorded the same way. In every run of both builds, the release order must be the
// recorded order and the page's console order must be the release order. Exits 1 on any difference or failed run.
// Needs no server: every request is answered by the replay.
const fs = require('fs'), os = require('os'), path = require('path');
const L = require('../harness/lib');
const { slowReverse } = require('../harness/made-up');
const { series } = require('../harness/consume');
const arg = (k, d) => { const i = process.argv.indexOf('--' + k); return i > 0 ? process.argv[i + 1] : d; };
const RUNS = +arg('runs', 20);
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'replay-order-')), har = path.join(dir, 'slow.har');
fs.writeFileSync(har, JSON.stringify(slowReverse()));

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
