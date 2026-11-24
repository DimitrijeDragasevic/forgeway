"""Python build of the compute-fork test service (same API as svc-go).

At start it reads the whole data set (DATA_PATH) into memory, records its
SHA-256 and a random instance id, and only then listens on PORT. One thread,
HTTP/1.0 (no keep-alive), so nothing but the listening socket is open when the
process is checkpointed.
"""
import hashlib
import json
import os
import secrets
import sys
import time
from http.server import BaseHTTPRequestHandler, HTTPServer

PATH = os.environ.get("DATA_PATH", "/data/dataset.bin")
PORT = int(os.environ.get("PORT", "8080"))

START = time.monotonic()
with open(PATH, "rb") as f:
    DATA = f.read()
STATE = {
    "build": "python",
    "counter": 0,
    "checksum": hashlib.sha256(DATA).hexdigest(),
    "instance": secrets.token_hex(8),
    "bytes": len(DATA),
}
DIRTY = []  # memory written by POST /dirty, kept so it stays resident
print(f"mf: loaded {len(DATA)} bytes and hashed them in {(time.monotonic() - START) * 1000:.0f} ms",
      file=sys.stderr, flush=True)


class Handler(BaseHTTPRequestHandler):
    def _json(self, body):
        raw = json.dumps(body).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self):
        if self.path == "/state":
            self._json(STATE)
        elif self.path == "/verify":
            self._json({"checksum": hashlib.sha256(DATA).hexdigest()})
        else:
            self.send_error(404)

    def do_POST(self):
        if self.path == "/inc":
            STATE["counter"] += 1
            self._json(STATE)
        elif self.path.startswith("/dirty?mib="):
            # Write workload for the memory measurement: allocate N MiB, write
            # one byte into every 4 KiB page and keep it.
            try:
                n = int(self.path.split("=", 1)[1])
            except ValueError:
                n = 0
            if not 1 <= n <= 1024:
                self.send_error(400, "mib must be 1..1024")
                return
            b = bytearray(n << 20)
            b[::4096] = b"\x01" * len(range(0, len(b), 4096))
            DIRTY.append(b)
            self._json({"dirty_mib": sum(len(d) for d in DIRTY) >> 20})
        else:
            self.send_error(404)

    def log_message(self, *args):
        pass


HTTPServer(("0.0.0.0", PORT), Handler).serve_forever()
