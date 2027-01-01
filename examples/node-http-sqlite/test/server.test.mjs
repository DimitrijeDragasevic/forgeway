import assert from "node:assert/strict";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { createLedgerServer, openLedgerDb, resolveDbPath, resolvePort } from "../src/server.mjs";

async function startEphemeralServer() {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "fw-node-sqlite-"));
  const dbPath = path.join(tmpDir, "ledger.sqlite");
  const { server, db } = createLedgerServer({ dbPath });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const addr = server.address();
  const baseUrl = `http://127.0.0.1:${addr.port}`;

  return {
    baseUrl,
    port: addr.port,
    db,
    async close() {
      await new Promise((resolve) => server.close(resolve));
      fs.rmSync(tmpDir, { recursive: true, force: true });
    },
  };
}

test("GET /healthz and /accounts return seeded ledger state", async () => {
  const app = await startEphemeralServer();
  try {
    const health = await fetch(`${app.baseUrl}/healthz`);
    assert.equal(health.status, 200);
    assert.deepEqual(await health.json(), { ok: true, service: "node-http-sqlite" });

    const list = await fetch(`${app.baseUrl}/accounts`);
    assert.equal(list.status, 200);
    const body = await list.json();
    assert.equal(body.accounts.length, 2);
    assert.equal(body.accounts[0].id, "acct-alice");
    assert.equal(body.accounts[0].balance_cents, 10000);
  } finally {
    await app.close();
  }
});

test("debit and credit enforce non-negative balance invariant", async () => {
  const app = await startEphemeralServer();
  try {
    const debitOk = await fetch(`${app.baseUrl}/accounts/acct-alice/debit`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ amount_cents: 2500, memo: "checkout" }),
    });
    assert.equal(debitOk.status, 200);
    assert.equal((await debitOk.json()).account.balance_cents, 7500);

    const overdraft = await fetch(`${app.baseUrl}/accounts/acct-alice/debit`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ amount_cents: 999999, memo: "overdraft" }),
    });
    assert.equal(overdraft.status, 409);

    const creditOk = await fetch(`${app.baseUrl}/accounts/acct-bob/credit`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ amount_cents: 1500, memo: "refund" }),
    });
    assert.equal(creditOk.status, 200);
    assert.equal((await creditOk.json()).account.balance_cents, 6500);

    const invariantRow = app.db
      .prepare("SELECT COUNT(*) = 0 AS holds FROM accounts WHERE balance_cents < 0")
      .get();
    assert.equal(invariantRow.holds, 1);
  } finally {
    await app.close();
  }
});

test("POST /accounts/%ZZ/debit returns 400 invalid_account_id on malformed percent-encoding", async () => {
  const app = await startEphemeralServer();
  try {
    const res = await fetch(`${app.baseUrl}/accounts/%ZZ/debit`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ amount_cents: 100 }),
    });
    assert.equal(res.status, 400);
    assert.deepEqual(await res.json(), { error: "invalid_account_id" });
  } finally {
    await app.close();
  }
});

test("resolvePort defaults empty or undefined values and validates 1..=65535", () => {
  assert.equal(resolvePort(""), 3000);
  assert.equal(resolvePort("   "), 3000);
  assert.equal(resolvePort(undefined), 3000);
  assert.equal(resolvePort("8081"), 8081);
  assert.equal(resolvePort(" 8081 "), 8081);
  assert.equal(resolvePort("1"), 1);
  assert.equal(resolvePort("65535"), 65535);

  for (const invalid of ["not-a-port", "0", "65536", "-1", "8081abc", "3000.5"]) {
    assert.throws(() => resolvePort(invalid), /invalid PORT/);
  }
});

test("POST /accounts/:id/debit rejects non-object JSON payloads with HTTP 400", async () => {
  const app = await startEphemeralServer();
  try {
    for (const rawBody of ["null", "[]", '"hello"', "123"]) {
      const res = await fetch(`${app.baseUrl}/accounts/alice/debit`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: rawBody,
      });
      assert.equal(res.status, 400, `expected 400 for body ${rawBody}`);
      assert.deepEqual(await res.json(), { error: "request body must be a JSON object" });
    }
  } finally {
    await app.close();
  }
});

test("POST /accounts/:id/debit returns HTTP 413 when payload exceeds 64 KiB", async () => {
  const app = await startEphemeralServer();
  try {
    const oversized = JSON.stringify({
      amount_cents: 100,
      memo: "x".repeat(65 * 1024),
    });
    const res = await fetch(`${app.baseUrl}/accounts/alice/debit`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: oversized,
    });
    assert.equal(res.status, 413);
    assert.deepEqual(await res.json(), { error: "payload too large" });
  } finally {
    await app.close();
  }
});

test("raw malformed HTTP request URL returns HTTP 400 without unhandledRejection", async () => {
  const app = await startEphemeralServer();
  const rejections = [];
  const onRejection = (reason) => rejections.push(reason);
  process.on("unhandledRejection", onRejection);
  try {
    const rawResponse = await new Promise((resolve, reject) => {
      const chunks = [];
      const socket = net.createConnection({ host: "127.0.0.1", port: app.port }, () => {
        socket.write("GET //[ HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
      });
      socket.on("data", (chunk) => chunks.push(chunk));
      socket.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
      socket.on("error", reject);
    });

    const [headerPart, bodyPart = ""] = rawResponse.split("\r\n\r\n");
    assert.match(headerPart, /^HTTP\/1\.1 400 /);
    assert.deepEqual(JSON.parse(bodyPart), { error: "invalid request URL" });

    // Confirm no unhandledRejection was emitted and the server remains healthy
    await new Promise((resolve) => setImmediate(resolve));
    assert.equal(rejections.length, 0);

    const health = await fetch(`${app.baseUrl}/healthz`);
    assert.equal(health.status, 200);
  } finally {
    process.off("unhandledRejection", onRejection);
    await app.close();
  }
});

test("POST /accounts/:id/credit rejects unsafe integer amounts and safe-integer overflow without modifying balance", async () => {
  const app = await startEphemeralServer();
  try {
    const initial = app.db
      .prepare("SELECT balance_cents FROM accounts WHERE id = ?")
      .get("acct-alice");
    assert.equal(initial.balance_cents, 10000);

    for (const rawBody of [
      '{"amount_cents": 1e20}',
      '{"amount_cents": 9007199254740992}',
    ]) {
      const res = await fetch(`${app.baseUrl}/accounts/acct-alice/credit`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: rawBody,
      });
      assert.equal(res.status, 400, `expected 400 for body ${rawBody}`);
      assert.deepEqual(await res.json(), {
        error: "amount_cents must be a positive safe integer",
      });
    }

    // Safe integer amount whose addition to existing balance_cents (10000) exceeds MAX_SAFE_INTEGER
    const overflowRes = await fetch(`${app.baseUrl}/accounts/acct-alice/credit`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ amount_cents: Number.MAX_SAFE_INTEGER }),
    });
    assert.equal(overflowRes.status, 400);
    assert.deepEqual(await overflowRes.json(), {
      error: "amount_cents exceeds safe integer bounds",
    });

    const after = app.db
      .prepare("SELECT balance_cents FROM accounts WHERE id = ?")
      .get("acct-alice");
    assert.equal(after.balance_cents, 10000);
  } finally {
    await app.close();
  }
});

test("resolveDbPath trims LEDGER_DB_PATH and treats empty/whitespace as default", () => {
  const defaultPath = resolveDbPath(undefined);
  assert.ok(defaultPath.endsWith(path.join("data", "ledger.sqlite")));
  assert.equal(resolveDbPath(null), defaultPath);
  assert.equal(resolveDbPath(""), defaultPath);
  assert.equal(resolveDbPath("   \t\n "), defaultPath);
  assert.equal(resolveDbPath("  /tmp/custom-ledger.sqlite  "), "/tmp/custom-ledger.sqlite");
});

test("openLedgerDb sets PRAGMA busy_timeout = 5000", () => {
  const db = openLedgerDb(":memory:");
  try {
    const row = db.prepare("PRAGMA busy_timeout;").get();
    assert.equal(row.timeout, 5000);
  } finally {
    db.close();
  }
});
