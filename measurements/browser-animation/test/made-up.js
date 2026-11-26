// A made-up series for the offline tests: the records a correct driver writes (harness/lib.js runOne), with every run
// in a browser process of its own, every frame stepped as its variant is defined (restated here, not taken from the
// harness), and one screenshot and serialised page per page and variant. Tests change one thing in it and see the
// check that must catch it fail.
const crypto = require('crypto');
const L = require('../harness/lib');
const sha = s => crypto.createHash('sha256').update(s).digest('hex');
const BASE_MS = 4000.25, COMMIT_MS = 4002.75, BROWSER = 'Chromium 159.0.8154.6';
const shotText = (page, variant) => (L.PAGES[page].animated ? `png ${page} ${variant}` : `png ${page}`);
const domText = page => `<html><title>${page}</title></html>`;

function ticks(variant, k, baseMs, commitMs) {
  if (variant === 'commit') return commitMs + k * 16;
  if (variant === 'base') return baseMs + 1024 + k * 16;
  return null;
}
function record(page, variant, run, n) {
  const pid = 1000 + n, start = String(50000 + n);
  return {
    page, variant, run,
    session: { boot: 'boot-1', pid, start, key: `boot-1:${pid}:${start}` },
    browser: BROWSER, baseMs: BASE_MS, commitMs: COMMIT_MS,
    lifecycle: [{ name: 'commit', ms: COMMIT_MS }, { name: 'load', ms: COMMIT_MS + 5 }],
    frames: Array.from({ length: 41 }, (_, i) => ({ k: i + 1, ticks: ticks(variant, i + 1, BASE_MS, COMMIT_MS), damage: true })),
    probe: { timeline: 1700, now: 1700, animations: L.PAGES[page].animated ? [{ target: 'slide', name: 'slide', start: 1024, current: 676 }] : [] },
    shot: sha(shotText(page, variant)), dom: sha(domText(page)),
  };
}
// runs per cell; boot names the VM boot of every session (two series of one boot differ in their pids and starts
// through offset)
function series(runs = 5, { boot = 'boot-1', offset = 0 } = {}) {
  const out = [];
  let n = offset;
  for (let run = 0; run < runs; run++) for (const p of L.PAGE_KEYS) for (const v of L.VARIANT_KEYS) {
    const r = record(p, v, run, n++);
    r.session.boot = boot; r.session.key = `${boot}:${r.session.pid}:${r.session.start}`;
    out.push(r);
  }
  return out;
}
module.exports = { series, sha, shotText, domText, BASE_MS, COMMIT_MS, BROWSER };
