// Usage: node harness/record-har.js --out DIR --visits N --work DIR
// Records N live visits per page (full build, no controls, the same flow as the runs) against the local server, one
// visit at a time and interleaved (visit 0 of every page, then visit 1, ...), into WORK/<page>/vNNN.har. Then, per page,
// names every distinct recorded order and chooses the recordings the long cells replay (recordings.js, choose), and
// copies the first visit of every order to DIR/<page>/r1.har, r2.har, ..., with DIR/recordings.json and
// DIR/recordings.md describing the whole series. The server's random delays become
// recorded durations and its nonces are frozen. Playwright's HAR replay ignores the durations; the ordered replay
// releases answers in recorded order, each after its recorded duration (lib.js, orderedReplay).
// Recorded order is the order of Playwright's response events during the visit (an answer's status and headers
// reached the browser): each HAR entry gets its position in that order as _arrival. Entries with the same method and
// URL take their positions in HAR order. A visit fails if a request failed, or if the events and the HAR entries do
// not name the same requests. (requestfinished is not used: the document's comes after its subresources'.)
// recordVisit(page, file, { build, vt }) records one visit; vt: true drives it under virtual time without frame
// control (mode 4v's time, shell build), for the controls row on recordings made under virtual time.
const path = require('path'), fs = require('fs');
const L = require('./lib');
const R = require('./recordings');

async function recordVisit(name, file, { build = 'full', vt = false } = {}) {
  const P = L.PAGES[name];
  const browser = await L.chromium.launch(L.launchOptions(build));
  try {
    const ctx = await browser.newContext({ ...L.CONTEXT, recordHar: { path: file, content: 'embed', urlFilter: /127\.0\.0\.1/ } });
    const answered = [], failed = [];
    ctx.on('response', r => answered.push(r.request().method() + ' ' + r.url()));
    ctx.on('requestfailed', r => failed.push(r.method() + ' ' + r.url()));
    const page = await ctx.newPage();
    let time;
    if (vt) {
      const cdp = await ctx.newCDPSession(page);
      const r = await cdp.send('Emulation.setVirtualTimePolicy', { policy: 'pause', initialVirtualTime: L.FIXED_EPOCH_MS / 1000 });
      time = L.vtDriver(page, cdp, r.virtualTimeTicksBase, false);
    } else time = L.realDriver(page);
    await time.nav(L.BASE + P.path);
    if (P.flow) await P.flow(page, time, false);
    if (P.ready) await time.after(P.ready, L.READY_VT_MS);
    await time.adv(P.settle);
    await ctx.close();
    if (failed.length) throw new Error(`${name}: request failed during the recording: ${failed[0]}`);
    const har = JSON.parse(fs.readFileSync(file, 'utf8'));
    const local = answered.filter(k => /^\S+ http:\/\/127\.0\.0\.1[:/]/.test(k)), used = new Set();
    for (const e of har.log.entries) {
      const k = e.request.method + ' ' + e.request.url, i = local.findIndex((x, j) => x === k && !used.has(j));
      if (i < 0) throw new Error(`${name}: HAR entry ${k} has no response event`);
      used.add(i); e._arrival = i;
    }
    if (used.size !== local.length) throw new Error(`${name}: ${local.length - used.size} answered request(s) missing from the HAR`);
    fs.writeFileSync(file, JSON.stringify(har, null, 2) + '\n');
    return har;
  } finally { await browser.close().catch(() => {}); }
}

if (require.main === module) (async () => {
  const arg = k => { const i = process.argv.indexOf('--' + k); if (i < 0) throw new Error(`--${k} is required`); return process.argv[i + 1]; };
  const out = path.resolve(arg('out')), work = path.resolve(arg('work')), visits = +arg('visits');
  if (!Number.isInteger(visits) || visits < 1) throw new Error('--visits N is required');
  const series = Object.fromEntries(Object.keys(L.PAGES).map(p => [p, []]));
  for (let v = 0; v < visits; v++) for (const name of Object.keys(L.PAGES)) {
    fs.mkdirSync(path.join(work, name), { recursive: true });
    const file = path.join(work, name, `v${String(v).padStart(3, '0')}.har`);
    series[name].push({ visit: v, file, har: await recordVisit(name, file) });
  }
  const rec = { visits, features: R.FEATURES.map(({ id, text }) => ({ id, text })), pages: {} };
  for (const [name, vs] of Object.entries(series)) {
    const c = R.choose(vs);
    fs.mkdirSync(path.join(out, name), { recursive: true });
    for (const o of c.orders) fs.copyFileSync(vs[o.visits[0]].file, path.join(out, name, o.rec + '.har'));
    rec.pages[name] = c;
    console.log(`recorded ${name}: ${visits} visits, ${c.orders.length} distinct orders, chosen for the long cells ${c.chosen.map(x => `${x.rec} (visit ${x.visit}, class ${x.class})`).join(', ')}. ${R.missingText(c.missing)}`);
  }
  fs.writeFileSync(path.join(out, 'recordings.json'), JSON.stringify(rec, null, 1) + '\n');
  fs.writeFileSync(path.join(out, 'recordings.md'), R.renderRecordings(rec));
})().catch(e => { console.error(e); process.exit(1); });

module.exports = { recordVisit };
