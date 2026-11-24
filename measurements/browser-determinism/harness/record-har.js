// Usage: node harness/record-har.js --out DIR
// Records one real visit per page (full build, no controls, the same flow as the runs) against the local server
// into DIR/<page>.har. The replay modes answer every request from these files, so the server's random delays become
// recorded durations and its nonces are frozen. Playwright's HAR replay ignores the durations; the ordered replay
// releases answers in recorded order, each after its recorded duration (lib.js, orderedReplay).
// Recorded order is the order of Playwright's response events during the recording (an answer's status and headers
// reached the browser): each HAR entry gets its position in that order as _arrival. Entries with the same method and
// URL take their positions in HAR order. The recording fails if a request failed, or if the events and the HAR
// entries do not name the same requests. (requestfinished is not used: the document's comes after its subresources'.)
const path = require('path'), fs = require('fs');
const L = require('./lib');
const arg = (k, d) => { const i = process.argv.indexOf('--' + k); return i > 0 ? process.argv[i + 1] : d; };

(async () => {
  const out = path.resolve(arg('out', 'har'));
  fs.mkdirSync(out, { recursive: true });
  for (const [name, P] of Object.entries(L.PAGES)) {
    const browser = await L.chromium.launch(L.launchOptions('full'));
    const ctx = await browser.newContext({ ...L.CONTEXT, recordHar: { path: path.join(out, name + '.har'), content: 'embed', urlFilter: /127\.0\.0\.1/ } });
    const answered = [], failed = [];
    ctx.on('response', r => answered.push(r.request().method() + ' ' + r.url()));
    ctx.on('requestfailed', r => failed.push(r.method() + ' ' + r.url()));
    const page = await ctx.newPage();
    const time = L.realDriver(page);
    await time.nav(L.BASE + P.path);
    if (P.flow) await P.flow(page, time, false);
    if (P.ready) await time.after(P.ready);
    await time.adv(P.settle);
    await ctx.close(); await browser.close();
    if (failed.length) throw new Error(`${name}: request failed during the recording: ${failed[0]}`);
    const file = path.join(out, name + '.har'), har = JSON.parse(fs.readFileSync(file, 'utf8'));
    const local = answered.filter(k => /^\S+ http:\/\/127\.0\.0\.1[:/]/.test(k)), used = new Set();
    for (const e of har.log.entries) {
      const k = e.request.method + ' ' + e.request.url, i = local.findIndex((x, j) => x === k && !used.has(j));
      if (i < 0) throw new Error(`${name}: HAR entry ${k} has no response event`);
      used.add(i); e._arrival = i;
    }
    if (used.size !== local.length) throw new Error(`${name}: ${local.length - used.size} answered request(s) missing from the HAR`);
    fs.writeFileSync(file, JSON.stringify(har, null, 2) + '\n');
    console.log('recorded', name, har.log.entries.length, 'entries');
  }
})().catch(e => { console.error(e); process.exit(1); });
