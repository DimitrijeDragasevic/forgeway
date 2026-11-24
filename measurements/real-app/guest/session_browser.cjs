// The scripted visitor session driven through Playwright's bundled Chromium.
//   node session_browser.cjs PROFILE_JSON BASE_URL CREDENTIALS_JSON
// Logs in through the form the profile names, then walks the same steps as the
// HTTP form (session_http.py). A step whose items are counted from JSON is fetched
// with the browser's cookies (kind "api"); every other step is a page navigation
// (kind "page") that waits for the network to go quiet. Prints one JSON line per
// step, named by letter only.
"use strict";
const fs = require("node:fs");
const crypto = require("node:crypto");
const { chromium } = require("/opt/mf-tools/node_modules/playwright");

const LETTERS = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
const [profilePath, baseURL, credsPath] = process.argv.slice(2);
const profile = JSON.parse(fs.readFileSync(profilePath, "utf8"));
const values = { BASE_URL: baseURL, ...JSON.parse(fs.readFileSync(credsPath, "utf8")) };

const sub = (s) => s.replace(/\{([A-Z0-9_]+)\}/g, (_, k) => {
  if (!(k in values)) throw new Error(`no value for placeholder {${k}}`);
  return values[k];
});
const jsonPath = (doc, path) => path.split(".").filter(Boolean).reduce((n, p) => (Array.isArray(n) ? n[Number(p)] : n[p]), doc);

function countItems(spec, body) {
  if (!spec) return null;
  if (spec.json !== undefined) {
    try {
      const n = jsonPath(JSON.parse(body.toString("utf8")), spec.json);
      if (Array.isArray(n)) return n.length;
      if (n && typeof n === "object") return Object.keys(n).length;
      return 0;
    } catch { return 0; }
  }
  if (spec.regex !== undefined) return (body.toString("latin1").match(new RegExp(spec.regex, "g")) || []).length;
  throw new Error("items needs json or regex");
}

(async () => {
  const browser = await chromium.launch({ headless: true });
  const context = await browser.newContext({ baseURL });
  const page = await context.newPage();
  const out = [];
  const t = () => performance.now();

  const s = profile.session.login.browser;
  let t0 = t();
  await page.goto(sub(s.path));
  for (const f of s.fields) await page.getByLabel(f.label, { exact: true }).fill(sub(f.value));
  await page.getByRole("button", { name: s.submit, exact: true }).click();
  await page.waitForURL((u) => u.pathname === sub(s.wait_path), { timeout: 120000 });
  await page.waitForLoadState("networkidle", { timeout: 60000 }).catch(() => {});
  const loggedIn = (await context.cookies()).length > 0;
  out.push({ step: LETTERS[0], status: loggedIn ? 200 : 0, ms: +(t() - t0).toFixed(2), bytes: null, items: null, expect_status: 200, expect_items: null });

  for (const [i, step] of profile.session.steps.entries()) {
    const kind = step.kind || (step.items && step.items.json !== undefined ? "api" : "page");
    const path = sub(step.path);
    t0 = t();
    let status, body, redirected = false;
    if (kind === "api") {
      const r = await context.request.get(path, { maxRedirects: 0 });
      status = r.status(); body = await r.body();
    } else {
      const r = await page.goto(path, { waitUntil: "load", timeout: 120000 });
      await page.waitForLoadState("networkidle", { timeout: 60000 }).catch(() => {});
      status = r ? r.status() : 0;
      body = r ? await r.body() : Buffer.alloc(0);
      redirected = new URL(page.url()).pathname !== new URL(path, baseURL).pathname;
    }
    const rec = { step: LETTERS[i + 1], kind, status, ms: +(t() - t0).toFixed(2), bytes: body.length,
      items: countItems(step.items, body), redirected, sha256: crypto.createHash("sha256").update(body).digest("hex"),
      expect_status: step.expect_status || 200, expect_items: step.items ? step.items.expect : null };
    for (const [name, expr] of Object.entries(step.capture || {})) {
      try { values[name] = String(jsonPath(JSON.parse(body.toString("utf8")), expr)); } catch { rec.capture_failed = true; }
    }
    out.push(rec);
  }
  await browser.close();
  for (const r of out) console.log(JSON.stringify(r));
})().catch((err) => { console.error(String(err && err.stack || err).split("\n")[0]); process.exit(1); });
