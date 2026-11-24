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
        else:
            self.send_error(404)

    def log_message(self, *args):
        pass


HTTPServer(("0.0.0.0", PORT), Handler).serve_forever()
