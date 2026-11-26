"""The subject under test, Python build (CPython on glibc, psycopg2 on libpq).

Same API and response shapes as the Go build: POST /orders asks the
downstream pricing service for a quote, generates an order identifier
(uuid4, from os.urandom), a creation time (wall clock) and a warehouse
(the random module, seeded from os.urandom at start), stores the order in
PostgreSQL and returns it. GET /orders/recent and GET /stats read it back.

RC_WAREHOUSE=system draws the warehouse from os.urandom on every request
(random.SystemRandom) instead of from the one generator all threads share;
without it the service is the same as the record-replay slice's.

RC_INFLIGHT_OUT=path counts the requests the service is handling at once,
each from the start of its handler to the end of its reply, and writes the
largest count to path when the service stops. It reads no clock and no random
source.
"""

import datetime
import http.client
import json
import os
import random
import signal
import sys
import threading
import urllib.parse
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import psycopg2
import psycopg2.pool

WAREHOUSES = ["ams", "fra", "iad", "sfo", "sin"]
LISTEN = os.environ.get("LISTEN", "127.0.0.1:8081")
DSN = os.environ.get("DATABASE_URL", "postgresql://bench@127.0.0.1:5432/bench?sslmode=disable")
DOWNSTREAM = urllib.parse.urlsplit(os.environ.get("DOWNSTREAM_URL", "http://127.0.0.1:9000"))
choose_warehouse = random.SystemRandom().choice if os.environ.get("RC_WAREHOUSE") == "system" else random.choice
INFLIGHT_OUT = os.environ.get("RC_INFLIGHT_OUT")
inflight_lock = threading.Lock()
inflight = {"now": 0, "most": 0}


def counted(handler):
    """The handler, counted in inflight while it runs."""
    def run(self):
        with inflight_lock:
            inflight["now"] += 1
            inflight["most"] = max(inflight["most"], inflight["now"])
        try:
            return handler(self)
        finally:
            with inflight_lock:
                inflight["now"] -= 1
    return run

# Sixteen connections opened at start and kept, like the Go build's pool:
# with a smaller minimum psycopg2 closes every connection above it on return.
pool = psycopg2.pool.ThreadedConnectionPool(16, 16, DSN)

ORDER_COLS = ("seq", "order_id", "customer", "item", "qty", "warehouse", "quote_id",
              "unit_cents", "total_cents", "created_at", "quoted_at")
SELECT_ORDER = """SELECT seq, order_id, customer, item, qty, warehouse, quote_id, unit_cents, total_cents,
  to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
  to_char(quoted_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') FROM orders"""


def db(fn):
    conn = pool.getconn()
    try:
        with conn.cursor() as cur:
            out = fn(cur)
        conn.commit()
        return out
    except Exception:
        conn.rollback()
        raise
    finally:
        pool.putconn(conn)


def get_quote(item, qty, order_ref):
    body = json.dumps({"item": item, "order_ref": order_ref, "qty": qty}, separators=(",", ":"))
    conn = http.client.HTTPConnection(DOWNSTREAM.hostname, DOWNSTREAM.port, timeout=10)
    try:
        conn.request("POST", "/quote", body=body, headers={"Content-Type": "application/json"})
        resp = conn.getresponse()
        raw = resp.read()
        if resp.status != 200:
            raise RuntimeError(f"downstream status {resp.status}")
        return json.loads(raw)
    finally:
        conn.close()


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    # Headers and body go out in two writes; without TCP_NODELAY every
    # keep-alive response waits for the client's delayed acknowledgement (~40 ms).
    disable_nagle_algorithm = True

    def log_message(self, *args):
        pass

    def reply(self, status, obj):
        raw = obj if isinstance(obj, bytes) else json.dumps(obj, separators=(",", ":")).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    @counted
    def do_POST(self):
        if self.path != "/orders":
            return self.reply(404, {"error": "not found"})
        length = int(self.headers.get("Content-Length", "0"))
        try:
            req = json.loads(self.rfile.read(length))
        except ValueError as e:
            return self.reply(400, {"error": str(e)})
        order = {
            "order_id": str(uuid.uuid4()),
            "customer": req["customer"],
            "item": req["item"],
            "qty": int(req["qty"]),
            "created_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%fZ"),
            "warehouse": choose_warehouse(WAREHOUSES),
        }
        try:
            q = get_quote(order["item"], order["qty"], order["order_id"])
        except Exception as e:
            return self.reply(502, {"error": f"downstream: {e}"})
        order["quote_id"] = q["quote_id"]
        order["unit_cents"] = q["unit_cents"]
        order["quoted_at"] = q["quoted_at"]
        order["total_cents"] = order["unit_cents"] * order["qty"]

        def insert(cur):
            cur.execute(
                """INSERT INTO orders (order_id, customer, item, qty, warehouse, quote_id, unit_cents,
                   total_cents, created_at, quoted_at) VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s) RETURNING seq""",
                (order["order_id"], order["customer"], order["item"], order["qty"], order["warehouse"],
                 order["quote_id"], order["unit_cents"], order["total_cents"], order["created_at"],
                 order["quoted_at"]))
            return cur.fetchone()[0]

        try:
            seq = db(insert)
        except Exception as e:
            return self.reply(500, {"error": f"db: {e}"})
        self.reply(200, {"seq": seq, **{k: order[k] for k in ORDER_COLS if k != "seq"}})

    @counted
    def do_GET(self):
        url = urllib.parse.urlsplit(self.path)
        try:
            if url.path == "/orders/recent":
                limit = int(urllib.parse.parse_qs(url.query).get("limit", ["5"])[0])
                limit = limit if 0 < limit <= 50 else 5
                rows = db(lambda cur: (cur.execute(SELECT_ORDER + " ORDER BY seq DESC LIMIT %s", (limit,)),
                                       cur.fetchall())[1])
                return self.reply(200, [dict(zip(ORDER_COLS, r)) for r in rows])
            if url.path == "/stats":
                row = db(lambda cur: (cur.execute(
                    "SELECT count(*), coalesce(sum(total_cents),0), coalesce(max(seq),0) FROM orders"),
                    cur.fetchone())[1])
                return self.reply(200, {"orders": row[0], "total_cents": int(row[1]), "max_seq": row[2]})
            if url.path == "/healthz":
                return self.reply(200, b"ok")
        except Exception as e:
            return self.reply(500, {"error": f"db: {e}"})
        self.reply(404, {"error": "not found"})


def main():
    host, port = LISTEN.rsplit(":", 1)
    # The default listen backlog of 5 drops connection attempts when 16
    # clients connect at once, and each dropped one waits a 1 s SYN retry.
    ThreadingHTTPServer.request_queue_size = 64
    srv = ThreadingHTTPServer((host, int(port)), Handler)
    srv.daemon_threads = True

    def stop(*_):
        threading.Thread(target=srv.shutdown, daemon=True).start()

    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    srv.serve_forever()
    if INFLIGHT_OUT:
        with open(INFLIGHT_OUT, "w") as f:
            f.write(f"{inflight['most']}\n")
    print("service stopped", file=sys.stderr)


if __name__ == "__main__":
    main()
