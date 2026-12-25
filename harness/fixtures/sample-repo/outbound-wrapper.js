// Slice 2+ sample-repo entrypoint wrapping measurements/real-app/sample/app/server.js
// without modifying measurements/real-app/sample/. Adds:
//   - GET /healthz (proves live PostgreSQL queryability)
//   - POST /api/demo-gadgets (proves write isolation in forks)
//   - GET /api/outbound-check (makes an outbound HTTP request honoring HTTP_PROXY / OUTBOUND_CHECK_URL)
"use strict";
const http = require("node:http");
const crypto = require("node:crypto");
const path = require("node:path");
const { Pool } = require(path.join(__dirname, "app", "node_modules", "pg"));

const pool = new Pool({
  connectionString: process.env.DATABASE_URL,
  max: 5,
  idleTimeoutMillis: 30000,
});
pool.on("error", (err) => console.error("pool error:", err.message));
const port = Number(process.env.PORT || 3000);
const host = process.env.HOST || "127.0.0.1";

function verifyPassword(stored, password) {
  const [salt, hash] = stored.split(":");
  const got = crypto.scryptSync(password, Buffer.from(salt, "hex"), 32);
  return crypto.timingSafeEqual(got, Buffer.from(hash, "hex"));
}

async function currentMember(req) {
  const m = /(?:^|;\s*)sid=([A-Za-z0-9_-]+)/.exec(req.headers.cookie || "");
  if (!m) return null;
  const r = await pool.query(
    "SELECT m.id, m.login FROM demo_visit v JOIN demo_member m ON m.id = v.member WHERE v.token = $1 AND v.ends > now()",
    [m[1]],
  );
  return r.rows[0] || null;
}

function readBody(req) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
    req.on("error", reject);
  });
}

function send(res, status, type, body, headers = {}) {
  res.writeHead(status, {
    "Content-Type": type,
    "Cache-Control": "private, no-store",
    ...headers,
  });
  res.end(body);
}

function httpGetWithProxy(targetUrlStr) {
  return new Promise((resolve, reject) => {
    const targetUrl = new URL(targetUrlStr);
    const proxyStr = process.env.HTTP_PROXY || process.env.http_proxy || "";
    const reqOpts = proxyStr
      ? (() => {
          const p = new URL(proxyStr);
          return {
            hostname: p.hostname,
            port: Number(p.port || 80),
            path: targetUrl.toString(),
            method: "GET",
            headers: { Host: targetUrl.host },
            timeout: 4000,
          };
        })()
      : {
          hostname: targetUrl.hostname,
          port: Number(targetUrl.port || 80),
          path: targetUrl.pathname + targetUrl.search,
          method: "GET",
          timeout: 4000,
        };

    const req = http.request(reqOpts, (resp) => {
      const chunks = [];
      resp.on("data", (c) => chunks.push(c));
      resp.on("end", () => {
        resolve({
          status: resp.statusCode || 0,
          headers: resp.headers,
          body: Buffer.concat(chunks).toString("utf8"),
        });
      });
    });
    req.on("timeout", () => req.destroy(new Error("outbound request timeout")));
    req.on("error", reject);
    req.end();
  });
}

const esc = (s) =>
  String(s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]);

const loginPage = `<!doctype html><html><head><meta charset="utf-8"><title>Log in</title></head><body>
<form method="post" action="/demo-login">
<label for="login">Login</label><input id="login" name="login" type="text">
<label for="password">Password</label><input id="password" name="password" type="password">
<button type="submit">Log in</button>
</form></body></html>`;

async function handle(req, res) {
  const url = new URL(req.url, "http://localhost");
  const requestId = crypto.randomUUID();

  if (url.pathname === "/healthz" && req.method === "GET") {
    const r = await pool.query("SELECT 1 AS ok");
    return send(res, 200, "application/json", JSON.stringify({ ok: r.rows[0].ok === 1 }));
  }

  if (url.pathname === "/api/outbound-check" && req.method === "GET") {
    const target = process.env.OUTBOUND_CHECK_URL || "http://example.com/forgeway-probe";
    try {
      const out = await httpGetWithProxy(target);
      return send(
        res,
        200,
        "application/json",
        JSON.stringify({
          ok: true,
          target,
          status: out.status,
          standin: out.headers["x-forgeway-standin"] === "true",
          body: out.body,
        }),
      );
    } catch (err) {
      return send(
        res,
        502,
        "application/json",
        JSON.stringify({ ok: false, target, error: String(err.message || err) }),
      );
    }
  }

  if (url.pathname === "/demo-login" && req.method === "GET") {
    return send(res, 200, "text/html; charset=utf-8", loginPage);
  }

  if (url.pathname === "/demo-login" && req.method === "POST") {
    const raw = await readBody(req);
    const input = (req.headers["content-type"] || "").includes("json")
      ? JSON.parse(raw || "{}")
      : Object.fromEntries(new URLSearchParams(raw));
    const r = await pool.query("SELECT id, pass_digest FROM demo_member WHERE login = $1", [
      input.login || "",
    ]);
    if (!r.rows[0] || !verifyPassword(r.rows[0].pass_digest, input.password || "")) {
      return send(res, 401, "application/json", JSON.stringify({ error: "invalid credentials" }));
    }
    const token = crypto.randomBytes(24).toString("base64url");
    await pool.query(
      "INSERT INTO demo_visit (token, member, ends) VALUES ($1, $2, now() + interval '7 days')",
      [token, r.rows[0].id],
    );
    const cookie = `sid=${token}; Path=/; HttpOnly; SameSite=Lax`;
    if ((req.headers["content-type"] || "").includes("json")) {
      return send(
        res,
        200,
        "application/json",
        JSON.stringify({ token, member: { id: r.rows[0].id } }),
        { "Set-Cookie": cookie },
      );
    }
    return send(res, 303, "text/plain", "", { "Set-Cookie": cookie, Location: "/demo-workspace" });
  }

  const member = await currentMember(req);
  if (!member) {
    if (url.pathname.startsWith("/api/")) {
      return send(res, 401, "application/json", JSON.stringify({ error: "logged out" }));
    }
    return send(res, 303, "text/plain", "", { Location: "/demo-login" });
  }

  if (url.pathname === "/demo-workspace") {
    const r = await pool.query("SELECT id, title, price FROM demo_gadget ORDER BY id LIMIT 50");
    const rows = r.rows
      .map((x) => `<tr class="gadget"><td>${x.id}</td><td>${esc(x.title)}</td><td>${x.price}</td></tr>`)
      .join("");
    return send(
      res,
      200,
      "text/html; charset=utf-8",
      `<!doctype html><html><head><meta charset="utf-8"><title>Gadgets</title></head><body>
<p>Logged in as ${esc(member.login)}. Generated at ${new Date().toISOString()} (request ${requestId}).</p>
<table>${rows}</table></body></html>`,
    );
  }

  if (url.pathname === "/api/demo-gadgets" && req.method === "POST") {
    const raw = await readBody(req);
    const input = JSON.parse(raw || "{}");
    const r = await pool.query(
      "INSERT INTO demo_gadget (title, price, kind) VALUES ($1, $2, $3) RETURNING id, title, price, kind",
      [input.title || "fork-item", Number(input.price || 42), input.kind || "fork"],
    );
    return send(res, 201, "application/json", JSON.stringify({ gadget: r.rows[0], requestId }));
  }

  if (url.pathname === "/api/demo-gadgets") {
    const page = Math.max(1, Number(url.searchParams.get("page") || 1));
    const r = await pool.query(
      "SELECT id, title, price, kind FROM demo_gadget ORDER BY id LIMIT 100 OFFSET $1",
      [(page - 1) * 100],
    );
    return send(
      res,
      200,
      "application/json",
      JSON.stringify({ gadgets: r.rows, computedAt: new Date().toISOString(), requestId }),
    );
  }

  const m = /^\/api\/demo-gadgets\/(\d+)$/.exec(url.pathname);
  if (m) {
    const r = await pool.query(
      "SELECT g.*, (SELECT count(*) FROM demo_gadget h WHERE h.kind = g.kind)::int AS same_kind FROM demo_gadget g WHERE g.id = $1",
      [Number(m[1])],
    );
    if (!r.rows[0]) {
      return send(res, 404, "application/json", JSON.stringify({ error: "not found" }));
    }
    return send(
      res,
      200,
      "application/json",
      JSON.stringify({ gadget: r.rows[0], related: [r.rows[0].same_kind], requestId }),
    );
  }

  return send(res, 404, "text/plain", "not found");
}

http
  .createServer((req, res) => {
    handle(req, res).catch((err) => {
      console.error(err);
      if (!res.headersSent) send(res, 500, "text/plain", "error");
    });
  })
  .listen(port, host, () => console.log(`listening on ${host}:${port}`));
