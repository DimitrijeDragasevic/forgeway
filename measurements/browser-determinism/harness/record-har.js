// Usage: node harness/record-har.js --out DIR
// Records one real visit per page (no controls) against the local server into DIR/<page>.har.
// Modes 2 and later answer every request from these files, so the server's random delay and nonces are frozen.
const path = require('path'), fs = require('fs');
const L = require('./lib');
const arg = (k, d) => { const i = process.argv.indexOf('--' + k); return i > 0 ? process.argv[i + 1] : d; };

(async () => {
  const out = path.resolve(arg('out', 'har'));
  fs.mkdirSync(out, { recursive: true });
  for (const [name, P] of Object.entries(L.PAGES)) {
    const browser = await L.chromium.launch({ channel: 'chromium' });
    const ctx = await browser.newContext({ viewport: L.VIEWPORT, recordHar: { path: path.join(out, name + '.har'), content: 'embed', urlFilter: /127\.0\.0\.1/ } });
    const page = await ctx.newPage();
    await page.goto(L.BASE + P.path, { waitUntil: 'load' });
    const time = L.realDriver(page);
    if (P.flow) await P.flow(page, () => time.adv(50));
    if (P.ready) await time.until(P.ready);
    await time.adv(P.settle);
    await ctx.close(); await browser.close();
    console.log('recorded', name);
  }
})();
