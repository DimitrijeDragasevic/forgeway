// Recordings as a measured input. A run records a series of live visits per page (record-har.js); this module
// describes each visit's recorded order by the features that change a replay's result, names every distinct order as
// a recording, and chooses the recordings that the long cells replay.
//   orderOf(har): the recorded order, as "type path?query" per answer, by _arrival
//   featuresOf(har): the features below that the recorded order has; classOf(features): their class
//   choose(visits): every distinct order with its recording name, the chosen recordings (rule below), the classes
//     that did not occur
//   hashDir(dir): { hash, files }: the SHA-256 of each file under dir by relative path, and one SHA-256 over them all
//   verifyRecordings(dir, record): the check a repeat makes before anything long, against the first run's hashDir
// Command line: --hash DIR prints hashDir(DIR) as JSON (vm/measure.sh writes it as har-hash.json); --verify DIR
// --record FILE prints the check's result and exits 1 if it failed.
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

// The rule: r1 is the first visit of the most frequent order (ties: the order seen first; where every visit has its own
// order, r1 is simply visit 0). Then, for each class that occurred in the series and is not yet covered, in the order
// of CLASSES, the first visit of that class's most frequent order (same tie rule). Then, until SPREAD recordings are
// chosen or every order is, the next orders by frequency (same tie rule). So every class that occurred is replayed,
// and a page is replayed on exactly min(SPREAD, its number of orders) distinct orders: the classes add at most 3 after
// r1, and SPREAD is 8.
// Every order not chosen is named too (the names after the chosen ones, by frequency): the order series of the tryout
// replays every order (cells.js).
// visits: [{ visit, har }] in visit order. Returns { visits, classes, orders, chosen, missing }.
const SPREAD = 8;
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
  for (const o of orders) if (chosen.length < SPREAD && !o.rec) pick(o, 'next most frequent order');
  let n = chosen.length;
  for (const o of orders) if (!o.rec) o.rec = 'r' + ++n;
  const classCount = c => orders.filter(o => o.class === c).reduce((k, o) => k + o.count, 0);
  return { visits: visits.length, classes: Object.fromEntries(CLASSES.map(c => [c, classCount(c)])),
    orders: orders.map(({ key, ...o }) => o), chosen, missing: CLASSES.filter(c => !classCount(c)) };
}
// "Every class occurred." or the classes that did not, each named as a class, so that the class none is not read as
// "no class".
const missingText = missing => (missing.length ? `Classes that did not occur: ${missing.map(c => `class ${c}`).join(', ')}.` : 'Every class occurred.');

// Every file under dir but a .DS_Store, which Finder may leave in results/har on the host and which is not a recording.
function hashDir(dir) {
  const files = {};
  const walk = d => { for (const n of fs.readdirSync(d).sort()) { if (n === '.DS_Store') continue; const f = path.join(d, n); if (fs.statSync(f).isDirectory()) walk(f); else files[path.relative(dir, f)] = crypto.createHash('sha256').update(fs.readFileSync(f)).digest('hex'); } };
  walk(dir);
  const h = crypto.createHash('sha256');
  for (const [f, x] of Object.entries(files)) h.update(f + '\0' + x + '\n');
  return { hash: h.digest('hex'), files };
}
// The repeat's check of its recordings (dir: the first run's har/ as the repeat received it) against record, the
// first run's hashDir of its har/ written when it recorded them (har-hash.json): every recording that dir's
// recordings.json names exists, and every file has the SHA-256 the first run recorded, none missing and none added.
function verifyRecordings(dir, record) {
  const problems = [];
  let rec = null;
  try { rec = JSON.parse(fs.readFileSync(path.join(dir, 'recordings.json'), 'utf8')); } catch (e) { problems.push('recordings.json cannot be read: ' + String(e.message).split('\n')[0]); }
  if (rec) for (const [page, p] of Object.entries(rec.pages)) for (const o of p.orders) { const f = path.join(page, o.rec + '.har'); if (!fs.existsSync(path.join(dir, f))) problems.push('named in recordings.json and missing: ' + f); }
  const now = fs.existsSync(dir) ? hashDir(dir) : { hash: null, files: {} };
  for (const [f, x] of Object.entries(record.files)) {
    if (!(f in now.files)) { if (!problems.some(p => p.endsWith(': ' + f))) problems.push('missing: ' + f); }
    else if (now.files[f] !== x) problems.push('changed: ' + f);
  }
  for (const f of Object.keys(now.files)) if (!(f in record.files)) problems.push('not in the first run\'s record: ' + f);
  return { ok: !problems.length && now.hash === record.hash, hash: now.hash, files: Object.keys(now.files).length, problems };
}

// recordings.md: per page, the classes, every distinct order with its recording name, count and features, and which
// recordings the long cells replay.
function renderRecordings(rec) {
  const short = s => s.replace(/^(\S+) .*\/([^/]*)$/, (m, t, last) => last || t);
  const md = [`Recordings: ${rec.visits} live visits per page (full build, no controls, the flow of the runs), one at a time.`,
    'Features of a recorded order:', ...FEATURES.map(f => `- ${f.id}: ${f.text}.`),
    'Class: the features an order has (none, R, X or R+X). Every distinct order is kept as a recording (the first visit with that order). The long cells replay',
    'the chosen ones; the tryout\'s order series replays all of them (harness/recordings.js, choose; harness/cells.js).', ''];
  for (const [page, p] of Object.entries(rec.pages)) {
    md.push(`## ${page}`, '', `Visits per class: ${CLASSES.map(c => `${c} ${p.classes[c]}`).join(', ')}. ${missingText(p.missing)} Distinct orders: ${p.orders.length}; chosen for the long cells: ${p.chosen.length}.`, '',
      'Rows are in frequency order (most visits first; ties: the order seen first), so the names, given in the order chosen, are not in sequence.', '',
      '| recording | long cells | visits with this order | class | first visits | recorded order |', '|---|---|---|---|---|---|');
    for (const o of p.orders) md.push(`| ${o.rec} | ${p.chosen.some(x => x.rec === o.rec) ? 'yes' : 'no'} | ${o.count} of ${rec.visits} | ${o.class} | ${o.visits.slice(0, 5).join(', ')}${o.visits.length > 5 ? ', …' : ''} | ${o.order.map(short).join(', ')} |`);
    md.push('');
  }
  return md.join('\n');
}

if (require.main === module) {
  const arg = k => { const i = process.argv.indexOf('--' + k); return i > 0 ? process.argv[i + 1] : null; };
  if (arg('hash')) console.log(JSON.stringify(hashDir(arg('hash')), null, 1));
  else if (arg('verify') && arg('record')) {
    const v = verifyRecordings(arg('verify'), JSON.parse(fs.readFileSync(arg('record'), 'utf8')));
    if (v.ok) console.log(`recordings: the first run's: every recording named in recordings.json is present, and each of the ${v.files} files of har/ has the SHA-256 recorded in ${arg('record')} (har/: ${v.hash})`);
    else console.error(`recordings: not the first run's (${arg('record')}): ${v.problems.join('; ') || 'the hash over har/ differs'}`);
    process.exit(v.ok ? 0 : 1);
  } else { console.error('usage: recordings.js --hash DIR | --verify DIR --record FILE'); process.exit(2); }
}

module.exports = { FEATURES, CLASSES, SPREAD, featuresOf, classOf, orderOf, choose, missingText, hashDir, verifyRecordings, renderRecordings };
