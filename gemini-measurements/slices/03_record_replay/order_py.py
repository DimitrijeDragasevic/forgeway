#!/usr/bin/env python3
"""CPython order service for Gemini Slice 3 (record-replay)."""
import argparse
import datetime
import json
import queue
import random
import threading
import urllib.request
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import psycopg


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=8081)
    ap.add_argument("--pg-dsn", required=True)
    ap.add_argument("--pricing-url", required=True)
    ap.add_argument("--pool", type=int, default=16)
    args = ap.parse_args()

    warehouses = ["AMS-1", "FRA-2", "IAD-1", "NRT-3", "SFO-2"]
    pool = queue.Queue()
    for _ in range(args.pool):
        pool.put(psycopg.connect(args.pg_dsn, autocommit=True))

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"
        disable_nagle_algorithm = True

        def log_message(self, fmt, *a):
            pass

        def _json(self, obj, status=200):
            body = json.dumps(obj, separators=(",", ":"), sort_keys=True).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_POST(self):
            n = int(self.headers.get("Content-Length", "0"))
            payload = json.loads(self.rfile.read(n).decode() or "{}")
            if self.path == "/orders":
                oid = str(uuid.uuid4())
                now_iso = datetime.datetime.now(datetime.timezone.utc).isoformat()
                wh = random.choice(warehouses)
                sku = payload.get("sku", "SKU-1")
                qty = int(payload.get("qty", 1))

                qreq = urllib.request.Request(
                    f"{args.pricing_url}/quote?sku={sku}&qty={qty}&oid={oid}",
                    method="GET",
                )
                with urllib.request.urlopen(qreq, timeout=5.0) as resp:
                    quote = json.loads(resp.read().decode())

                total_cents = int(quote["unit_cents"]) * qty
                conn = pool.get()
                try:
                    row = conn.execute(
                        "INSERT INTO orders (order_id, sku, qty, warehouse, unit_cents, total_cents, quote_id, quoted_at, created_at) "
                        "VALUES (%s, %s, %s, %s, %s, %s, %s, %s, %s) RETURNING seq",
                        (oid, sku, qty, wh, quote["unit_cents"], total_cents, quote["quote_id"], quote["quoted_at"], now_iso),
                    ).fetchone()
                finally:
                    pool.put(conn)

                self._json({
                    "seq": row[0],
                    "order_id": oid,
                    "sku": sku,
                    "qty": qty,
                    "warehouse": wh,
                    "unit_cents": quote["unit_cents"],
                    "total_cents": total_cents,
                    "quote_id": quote["quote_id"],
                    "quoted_at": quote["quoted_at"],
                    "created_at": now_iso,
                })
            else:
                self._json({"error": "not_found"}, 404)

        def do_GET(self):
            conn = pool.get()
            try:
                if self.path.startswith("/orders/recent"):
                    rows = conn.execute(
                        "SELECT seq, order_id, sku, warehouse, total_cents, created_at FROM orders ORDER BY seq DESC LIMIT 5"
                    ).fetchall()
                    self._json({"recent": [
                        {"seq": r[0], "order_id": r[1], "sku": r[2], "warehouse": r[3], "total_cents": r[4], "created_at": r[5]}
                        for r in rows
                    ]})
                elif self.path == "/stats":
                    r = conn.execute("SELECT count(*), coalesce(sum(total_cents), 0) FROM orders").fetchone()
                    self._json({"count": r[0], "revenue_cents": int(r[1])})
                elif self.path == "/health":
                    self._json({"ok": True})
                else:
                    self._json({"error": "not_found"}, 404)
            finally:
                pool.put(conn)

    srv = ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    srv.serve_forever()


if __name__ == "__main__":
    main()
