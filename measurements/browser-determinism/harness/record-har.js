// Usage: node harness/record-har.js --out DIR
// Records one real visit per page (full build, no controls, the same flow as the runs) against the local server
// into DIR/<page>.har. The replay modes answer every request from these files, so the server's random delays become
// recorded durations and its nonces are frozen. Playwright's HAR replay ignores the durations; the ordered replay
// releases answers in recorded order, each after its recorded duration (lib.js, orderedReplay).
const path = require('path'), fs = require('fs');
const L = require('./lib');
const arg = (k, d) => { const i = process.argv.indexOf('--' + k); return i > 0 ? process.argv[i + 1] : d; };

(async () => {
  const out = path.resolve(arg('out', 'har'));
  fs.mkdirSync(out, { recursive: true });
  for (const [name, P] of Object.entries(L.PAGES)) {
    const browser = await L.chromium.launch(L.launchOptions('full'));
    const ctx = await browser.newContext({ ...L.CONTEXT, recordHar: { path: path.join(out, name + '.har'), content: 'embed', urlFilter: /127\.0\.0\.1/ } });
    const page = await ctx.newPage();
    const time = L.realDriver(page);
    await time.nav(L.BASE + P.path);
    if (P.flow) await P.flow(page, time, false);
    if (P.ready) await time.after(P.ready);
    await time.adv(P.settle);
    await ctx.close(); await browser.close();
    console.log('recorded', name);
  }
})().catch(e => { console.error(e); process.exit(1); });
