import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath, pathToFileURL } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const DEFAULT_MIGRATION = path.resolve(__dirname, "../migrations/001_init.sql");
const DEFAULT_DB_PATH = path.resolve(__dirname, "../data/ledger.sqlite");

function sendJson(res, statusCode, payload) {
  const body = JSON.stringify(payload);
  res.writeHead(statusCode, {
    "content-type": "application/json; charset=utf-8",
    "content-length": Buffer.byteLength(body),
  });
  res.end(body);
}

async function readJsonBody(req) {
  const chunks = [];
  let total = 0;
  for await (const chunk of req) {
    total += chunk.length;
    if (total > 64 * 1024) {
      const err = new Error("payload too large");
      err.statusCode = 413;
      err.code = "PAYLOAD_TOO_LARGE";
      throw err;
    }
    chunks.push(chunk);
  }
  if (chunks.length === 0) {
    return {};
  }
  return JSON.parse(Buffer.concat(chunks).toString("utf8"));
}

export function resolvePort(rawPort) {
  if (rawPort === undefined || rawPort === null) {
    return 3000;
  }
  const trimmed = String(rawPort).trim();
  if (trimmed === "") {
    return 3000;
  }
  if (!/^\d+$/.test(trimmed)) {
    throw new RangeError(`invalid PORT "${trimmed}": expected an integer between 1 and 65535`);
  }
  const port = Number.parseInt(trimmed, 10);
  if (!Number.isSafeInteger(port) || port < 1 || port > 65535) {
    throw new RangeError(`invalid PORT "${trimmed}": expected an integer between 1 and 65535`);
  }
  return port;
}

export function resolveDbPath(rawDbPath) {
  if (rawDbPath === undefined || rawDbPath === null) {
    return DEFAULT_DB_PATH;
  }
  const trimmed = String(rawDbPath).trim();
  return trimmed === "" ? DEFAULT_DB_PATH : trimmed;
}

export function openLedgerDb(dbPath) {
  if (dbPath !== ":memory:") {
    fs.mkdirSync(path.dirname(dbPath), { recursive: true });
  }
  const db = new DatabaseSync(dbPath);
  db.exec("PRAGMA busy_timeout = 5000;");
  db.exec("PRAGMA foreign_keys = ON;");
  const initSql = fs.readFileSync(DEFAULT_MIGRATION, "utf8");
  db.exec(initSql);
  return db;
}

export function createLedgerServer({ dbPath = ":memory:" } = {}) {
  const db = openLedgerDb(dbPath);

  const listAccounts = db.prepare(
    "SELECT id, owner_name, balance_cents FROM accounts ORDER BY id ASC"
  );
  const getAccount = db.prepare(
    "SELECT id, owner_name, balance_cents FROM accounts WHERE id = ?"
  );
  const updateBalance = db.prepare(
    "UPDATE accounts SET balance_cents = balance_cents + ?, updated_at = datetime('now') WHERE id = ? AND balance_cents + ? >= 0"
  );
  const insertEntry = db.prepare(
    "INSERT INTO ledger_entries (account_id, delta_cents, memo) VALUES (?, ?, ?)"
  );

  const server = http.createServer(async (req, res) => {
    const method = req.method ?? "GET";

    try {
      let url;
      try {
        url = new URL(req.url ?? "/", "http://127.0.0.1");
      } catch {
        return sendJson(res, 400, { error: "invalid request URL" });
      }

      if (method === "GET" && url.pathname === "/healthz") {
        return sendJson(res, 200, { ok: true, service: "node-http-sqlite" });
      }

      if (method === "GET" && url.pathname === "/accounts") {
        return sendJson(res, 200, { accounts: listAccounts.all() });
      }

      const txMatch = url.pathname.match(/^\/accounts\/([^/]+)\/(debit|credit)$/);
      if (method === "POST" && txMatch) {
        let accountId;
        try {
          accountId = decodeURIComponent(txMatch[1]);
        } catch {
          return sendJson(res, 400, { error: "invalid_account_id" });
        }
        const action = txMatch[2];
        const body = await readJsonBody(req);
        if (!body || typeof body !== "object" || Array.isArray(body)) {
          return sendJson(res, 400, { error: "request body must be a JSON object" });
        }
        const amount = body.amount_cents;
        if (!Number.isSafeInteger(amount) || amount <= 0) {
          return sendJson(res, 400, { error: "amount_cents must be a positive safe integer" });
        }

        const delta = action === "debit" ? -amount : amount;
        const memo = typeof body.memo === "string" ? body.memo.slice(0, 120) : action;

        db.exec("BEGIN IMMEDIATE");
        try {
          const row = getAccount.get(accountId);
          if (!row) {
            db.exec("ROLLBACK");
            return sendJson(res, 404, { error: "account not found" });
          }
          if (
            delta > 0 &&
            (row.balance_cents > Number.MAX_SAFE_INTEGER - delta ||
              row.balance_cents + delta > Number.MAX_SAFE_INTEGER)
          ) {
            db.exec("ROLLBACK");
            return sendJson(res, 400, { error: "amount_cents exceeds safe integer bounds" });
          }
          const result = updateBalance.run(delta, accountId, delta);
          if (result.changes === 0) {
            db.exec("ROLLBACK");
            return sendJson(res, 409, { error: "insufficient funds" });
          }
          insertEntry.run(accountId, delta, memo);
          db.exec("COMMIT");
        } catch (err) {
          db.exec("ROLLBACK");
          throw err;
        }

        return sendJson(res, 200, { account: getAccount.get(accountId) });
      }

      return sendJson(res, 404, { error: "not found" });
    } catch (err) {
      if (err && (err.statusCode === 413 || err.code === "PAYLOAD_TOO_LARGE")) {
        return sendJson(res, 413, { error: "payload too large" });
      }
      if (err instanceof SyntaxError) {
        return sendJson(res, 400, { error: "invalid JSON body" });
      }
      return sendJson(res, 500, { error: "internal server error" });
    }
  });

  server.on("close", () => {
    db.close();
  });

  return { server, db };
}

const isMain =
  process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href;

if (isMain) {
  let port;
  try {
    port = resolvePort(process.env.PORT);
  } catch (err) {
    console.error(err instanceof Error ? err.message : String(err));
    process.exit(1);
  }
  const dbPath = resolveDbPath(process.env.LEDGER_DB_PATH);
  const { server } = createLedgerServer({ dbPath });
  server.listen(port, "127.0.0.1", () => {
    const addr = server.address();
    const boundPort = addr && typeof addr === "object" ? addr.port : port;
    console.log(`node-http-sqlite listening on http://127.0.0.1:${boundPort}`);
  });
}
