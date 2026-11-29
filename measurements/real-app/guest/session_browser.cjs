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
// What the page held when the session failed, in counts and words of the harness only,
// never the page's text or the browser's log: printed to stderr, which goes to the run's
// private folder.
const seen = { where: "launch", goto_status: null, crashed: false, page_errors: 0, console_errors: 0, requests_failed: 0,
  shm_failures: 0 };
// Playwright's log of the browser ("pw:browser") is read only to count the browser's
// failures to make its shared memory, Chromium's message when its TMPDIR is not one it
// can write (its page then crashes); its lines are neither printed nor kept.
process.env.DEBUG = "pw:browser*";
const SHM_FAILED = /Creating shared memory in .* failed/;
const stderrWrite = process.stderr.write.bind(process.stderr);
process.stderr.write = (chunk, ...rest) => {
  const text = String(chunk);
  if (!/pw:browser/.test(text)) return stderrWrite(chunk, ...rest);
  for (const l of text.split("\n")) if (SHM_FAILED.test(l)) seen.shm_failures++;
  return true;
};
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

let diagPage = null, diagBrowser = null, loginFields = [];
function countFiles(dir) {
  try {
    let n = 0;
    for (const e of fs.readdirSync(dir, { withFileTypes: true })) n += e.isDirectory() ? countFiles(`${dir}/${e.name}`) : 1;
    return n;
  } catch { return null; }
}
async function diagnostic() {
  const d = { ...seen };
  try { d.browser_version = diagBrowser ? diagBrowser.version() : null; } catch { d.browser_version = null; }
  d.font_files = countFiles("/usr/share/fonts");
  try { const st = fs.statfsSync("/dev/shm"); d.dev_shm_free_mib = Math.floor(st.bavail * st.bsize / 1048576); } catch { d.dev_shm_free_mib = null; }
  if (diagPage && !seen.crashed) {
    try {
      const u = new URL(diagPage.url());
      d.url_scheme = u.protocol.replace(":", "");
      d.on_login_path = u.pathname === sub(profile.session.login.browser.path);
      Object.assign(d, await diagPage.evaluate((labels) => ({
        ready_state: document.readyState,
        labels: document.querySelectorAll("label").length,
        inputs: document.querySelectorAll("input").length,
        labels_matching: labels.map((l) => [...document.querySelectorAll("label")].filter((e) => e.textContent.trim() === l).length),
        body_chars: document.body ? document.body.innerText.length : null,
      }), loginFields));
      d.fields_found = [];
      for (const l of loginFields) d.fields_found.push(await diagPage.getByLabel(l, { exact: true }).count());
    } catch { d.read_failed = true; }
  }
  return d;
}

(async () => {
  const browser = await chromium.launch({ headless: true });
  diagBrowser = browser;
  const context = await browser.newContext({ baseURL });
  const page = await context.newPage();
  diagPage = page;
  page.on("crash", () => { seen.crashed = true; });
  page.on("pageerror", () => { seen.page_errors++; });
  page.on("console", (m) => { if (m.type() === "error") seen.console_errors++; });
  page.on("requestfailed", () => { seen.requests_failed++; });
  const out = [];
  const t = () => performance.now();

  const s = profile.session.login.browser;
  loginFields = s.fields.map((f) => f.label);
  let t0 = t();
  seen.where = "login_page";
  const r0 = await page.goto(sub(s.path));
  seen.goto_status = r0 ? r0.status() : 0;
  seen.where = "login_fields";
  for (const f of s.fields) await page.getByLabel(f.label, { exact: true }).fill(sub(f.value));
  seen.where = "login_submit";
  await page.getByRole("button", { name: s.submit, exact: true }).click();
  await page.waitForURL((u) => u.pathname === sub(s.wait_path), { timeout: 120000 });
  await page.waitForLoadState("networkidle", { timeout: 60000 }).catch(() => {});
  seen.where = "steps";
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
})().catch(async (err) => {
  console.error(String(err && err.stack || err).split("\n")[0]);
  console.error("diagnostic " + JSON.stringify(await diagnostic()));
  process.exit(1);
});
