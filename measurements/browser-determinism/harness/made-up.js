// Made-up recordings: answers in a fixed order that no live visit decides, for the controls that must read the same
// whatever order the run's own visits happened to record.
//   slowReverse(): the slow page with all eight first answers ready at once, in the reverse of request order, and the
//     eight follow-up answers the same way (test/replay-order.js and the release-gap series).
//   appInOrder(har, name): a recording of app with its answers put in the order APP_ORDERS[name], every answer with
//     a duration of 1 ms. Only each answer's type, status, content type and body come from har (app's files are static,
//     so every visit records the same ones); the order, the durations and everything else come from here. Throws
//     unless har has exactly the answers the order names.
const fs = require('fs'), path = require('path');
const L = require('./lib');

const T0 = Date.UTC(2026, 0, 1);
// start and duration agree with _arrival, so a replay that orders by recorded end time gives the same order
const entry = (url, type, startMs, time, arrival, body, ctype, status = 200, encoding) => ({ _resourceType: type, _arrival: arrival, time,
  startedDateTime: new Date(T0 + startMs).toISOString(), request: { method: 'GET', url: L.BASE + url },
  response: { status, headers: [{ name: 'content-type', value: ctype }], content: { text: body, ...(encoding ? { encoding } : {}) } } });

function slowReverse() {
  const entries = [entry('/slow.html', 'document', 0, 1, 0, fs.readFileSync(path.join(__dirname, '../site/slow.html'), 'utf8'), 'text/html')];
  for (let id = 1; id <= 8; id++) {
    entries.push(entry('/api/slow?id=' + id, 'fetch', 10, 30 + (9 - id) / 100, 9 - id, JSON.stringify({ id, nonce: 'n' + id }), 'application/json'));
    entries.push(entry('/api/detail?id=' + id, 'fetch', 100, 1 + (9 - id) / 100, 17 - id, JSON.stringify({ id, nonce: 'd' + id }), 'application/json'));
  }
  return { log: { entries } };
}

// app's answers by path under /app/; the scripts in document order (base.js requests learn.json when it runs)
const C = 'bower_components/todomvc-common/';
const APP_SCRIPTS = [C + 'base.js', 'js/helpers.js', 'js/store.js', 'js/model.js', 'js/template.js', 'js/view.js', 'js/controller.js', 'js/app.js'];
const APP_ORDERS = {
  // the image (requested during style and layout) answered third, after the document and its stylesheet
  'image-third': ['', C + 'base.css', C + 'bg.png', ...APP_SCRIPTS, 'learn.json'],
  // learn.json (an XHR) answered right after base.js, the script that requests it, and before the seven later scripts
  'xhr-before-script': ['', C + 'base.css', C + 'base.js', 'learn.json', ...APP_SCRIPTS.slice(1), C + 'bg.png'],
};
const appPath = e => new URL(e.request.url).pathname.replace(/^\/app\//, '');

function appInOrder(har, name) {
  const order = APP_ORDERS[name];
  if (!order) throw new Error('unknown app order ' + name);
  const have = har.log.entries.map(appPath).sort(), want = [...order].sort();
  if (JSON.stringify(have) !== JSON.stringify(want)) throw new Error(`app order ${name}: the recording's answers (${have.join(', ')}) are not the order's (${want.join(', ')})`);
  const entries = order.map((p, i) => {
    const e = har.log.entries.find(x => appPath(x) === p), r = e.response, c = r.content || {};
    const ctype = (r.headers.find(h => /^content-type$/i.test(h.name)) || {}).value || c.mimeType;
    return entry('/app/' + p, e._resourceType, i, 1, i, c.text, ctype, r.status, c.encoding);
  });
  return { log: { entries } };
}

module.exports = { slowReverse, APP_ORDERS, appInOrder, appPath };
