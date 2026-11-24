// Recordings as a measured input. A run records a series of live visits per page (record-har.js); this module
// describes each visit's recorded order by the features that change a replay's result, and chooses the visits that
// the long cells replay.
//   orderOf(har): the recorded order, as "type path?query" per answer, by _arrival
//   featuresOf(har): the features below that the recorded order has; classOf(features): their class
//   choose(visits): the chosen recordings, by the rule below; the series' distinct orders with their counts; the
//     classes that did not occur
//   hashDir(dir): { hash, files }: one SHA-256 over every file under dir (relative path and content), and the number
//     of files, for comparing two runs' recordings
const fs = require('fs'), path = require('path'), crypto = require('crypto');
const L = require('./lib');

const byArrival = har => [...har.log.entries].sort((a, b) => a._arrival - b._arrival);
const isRenderer = e => L.RENDERER_TYPES.has(e._resourceType);
// Each feature is a statement about the recorded order of any page; it holds when some answer of the first kind was
// recorded before some answer of the second kind.
const before = (first, second) => har => {
  const es = byArrival(har), i = es.findIndex(first), j = es.map(second).lastIndexOf(true);
  return i >= 0 && j >= 0 && i < j;
};
const FEATURES = [
  // the ordered replay keeps renderer-made answers apart from page-made ones; one total order (mode 2ot, and the
  // stall row of controls.json) holds the page-made answers for the renderer-made one
  { id: 'R', text: 'a renderer-made answer (image, font, media) before a page-made answer', test: before(isRenderer, e => !isRenderer(e)) },
  // such a recording stalled under virtual time: the XHR came only after every script was answered (the
  // xhr-before-script rows of controls.json; README, "Virtual time and the recorded order")
  { id: 'X', text: 'a fetch or XHR answer before a script answer', test: before(e => ['fetch', 'xhr'].includes(e._resourceType), e => e._resourceType === 'script') },
];
const CLASSES = ['none', 'R', 'X', 'R+X'];
const featuresOf = har => FEATURES.filter(f => f.test(har)).map(f => f.id);
const classOf = feats => feats.join('+') || 'none';
const orderOf = har => byArrival(har).map(e => { const u = new URL(e.request.url); return `${e._resourceType} ${u.pathname}${u.search}`; });

// The rule: r1 is the first visit of the most frequent order (ties: the order seen first). Then, for each class that
// occurred in the series and is not yet covered, in the order of CLASSES, the first visit of that class's most frequent
// order (same tie rule). So every class that occurred is replayed, and no class twice.
// visits: [{ visit, har }] in visit order. Returns { orders, chosen, missing }.
function choose(visits) {
  const orders = [];
  for (const { visit, har } of visits) {
    const order = orderOf(har), key = JSON.stringify(order);
    let o = orders.find(x => x.key === key);
    if (!o) { const features = featuresOf(har); o = { key, order, count: 0, visits: [], features, class: classOf(features) }; orders.push(o); }
    o.count++; o.visits.push(visit);
  }
  orders.sort((a, b) => b.count - a.count || a.visits[0] - b.visits[0]);
  const chosen = [], pick = (o, why) => { const rec = 'r' + (chosen.length + 1); chosen.push({ rec, visit: o.visits[0], class: o.class, orderCount: o.count, why }); o.rec = rec; };
  if (orders.length) pick(orders[0], 'most frequent order');
  for (const c of CLASSES) {
    if (chosen.some(x => x.class === c)) continue;
    const o = orders.find(x => x.class === c);
    if (o) pick(o, `most frequent order of class ${c}`);
  }
  const classCount = c => orders.filter(o => o.class === c).reduce((n, o) => n + o.count, 0);
  return { visits: visits.length, classes: Object.fromEntries(CLASSES.map(c => [c, classCount(c)])),
    orders: orders.map(({ key, ...o }) => o), chosen, missing: CLASSES.filter(c => !classCount(c)) };
}

function hashDir(dir) {
  const files = [];
  const walk = d => { for (const n of fs.readdirSync(d).sort()) { const f = path.join(d, n); if (fs.statSync(f).isDirectory()) walk(f); else files.push(f); } };
  walk(dir);
  const h = crypto.createHash('sha256');
  for (const f of files) h.update(path.relative(dir, f) + '\0' + crypto.createHash('sha256').update(fs.readFileSync(f)).digest('hex') + '\n');
  return { hash: h.digest('hex'), files: files.length };
}

// recordings.md: per page, the classes, the distinct orders with their counts and features, and the chosen recordings.
function renderRecordings(rec) {
  const short = s => s.replace(/^(\S+) .*\/([^/]*)$/, (m, t, last) => last || t);
  const md = [`Recordings: ${rec.visits} live visits per page (full build, no controls, the flow of the runs), one at a time.`,
    'Features of a recorded order:', ...FEATURES.map(f => `- ${f.id}: ${f.text}.`),
    'Class: the features an order has (none, R, X or R+X). The long cells replay the chosen recordings (harness/recordings.js, choose).', ''];
  for (const [page, p] of Object.entries(rec.pages)) {
    md.push(`## ${page}`, '', `Visits per class: ${CLASSES.map(c => `${c} ${p.classes[c]}`).join(', ')}. Classes that did not occur: ${p.missing.join(', ') || 'none'}.`, '',
      '| recording | visits with this order | class | first visits | recorded order |', '|---|---|---|---|---|');
    for (const o of p.orders) md.push(`| ${o.rec || '—'} | ${o.count} of ${rec.visits} | ${o.class} | ${o.visits.slice(0, 5).join(', ')}${o.visits.length > 5 ? ', …' : ''} | ${o.order.map(short).join(', ')} |`);
    md.push('');
  }
  return md.join('\n');
}

module.exports = { FEATURES, CLASSES, featuresOf, classOf, orderOf, choose, hashDir, renderRecordings };
