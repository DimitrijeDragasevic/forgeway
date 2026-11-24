// What the page saw against what the ordered replay sent: runs the slow page under the ordered replay with the
// real-time driver and compares the order in which its API answers were released with the order in which the page
// consumed them (its console lines). Used by the release-gap series in controls.js and by test/replay-order.js.
const fs = require('fs');
const L = require('./lib');

const label = u => (u.pathname === '/api/detail' ? 'detail ' : 'arrived ') + u.searchParams.get('id');
// The slow page's API answers in recorded order, as the page logs them.
const recordedOrder = har => har.log.entries.filter(e => /\/api\//.test(e.request.url))
  .sort((a, b) => a._arrival - b._arrival).map(e => label(new URL(e.request.url)));

async function slowOnce(build, harFile, gapMs) {
  const browser = await L.chromium.launch(L.launchOptions(build));
  let rp = null;
  try {
    const page = await (await browser.newContext(L.CONTEXT)).newPage();
    const consumed = [], released = [];
    page.on('console', m => consumed.push(m.text()));
    rp = L.orderedReplay(harFile, { gapMs });
    await page.route(/127\.0\.0\.1/, (route, request) => {
      const u = new URL(request.url()), fulfill = route.fulfill.bind(route);
      if (u.pathname.startsWith('/api/')) route.fulfill = o => { released.push(label(u)); return fulfill(o); };
      return rp.handler(route, request);
    });
    const t = L.realDriver(page);
    await t.nav(L.BASE + L.PAGES.slow.path); await t.after(L.PAGES.slow.ready); await t.adv(L.PAGES.slow.settle);
    return { released, consumed, failure: rp.failure() };
  } finally { if (rp) rp.stop(); await browser.close().catch(() => {}); }
}

// n runs, conc at a time; a run that throws or whose replay reports a failure counts as failed.
async function series(build, harFile, gapMs, n, conc) {
  const recorded = JSON.stringify(recordedOrder(JSON.parse(fs.readFileSync(harFile, 'utf8'))));
  const out = []; let next = 0;
  await Promise.all(Array.from({ length: conc }, async () => {
    while (next < n) {
      next++;
      try { out.push(await slowOnce(build, harFile, gapMs)); } catch (e) { out.push({ failure: String(e.message || e).split('\n')[0] }); }
    }
  }));
  const ok = out.filter(r => !r.failure), groups = new Map();
  for (const r of ok) { const k = r.consumed.join(','); groups.set(k, (groups.get(k) || 0) + 1); }
  return { build, gapMs, runs: n, failed: n - ok.length, failures: [...new Set(out.filter(r => r.failure).map(r => r.failure))],
    releasedInRecordedOrder: ok.filter(r => JSON.stringify(r.released) === recorded).length,
    consumedInReleaseOrder: ok.filter(r => JSON.stringify(r.consumed) === JSON.stringify(r.released)).length,
    distinctConsoleOrders: groups.size, largestGroup: Math.max(0, ...groups.values()) };
}
module.exports = { recordedOrder, series };
