#!/usr/bin/env python3
"""Python 3 stateful HTTP service for Gemini Slice 2 (compute-fork) with deterministic 200 MiB buffer."""
import argparse
import hashlib
import json
import os
import secrets
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def build_dataset(mb: int) -> bytearray:
    # Deterministic stream generated fast in chunks using BLAKE2b keyed blocks
    buf = bytearray(mb * 1024 * 1024)
    seed = hashlib.sha256(b"makefast-gemini-py-dataset-v1").digest()
    chunk_1m = bytearray()
    for i in range(16384):
        chunk_1m.extend(hashlib.blake2b(i.to_bytes(8, "little"), key=seed, digest_size=64).digest())
    mv = memoryview(buf)
    c_bytes = bytes(chunk_1m)
    for m in range(mb):
        # XOR first 8 bytes per MiB so pages are unique and non-zero (prevents kernel KSM/zero-page collapse)
        off = m * 1024 * 1024
        mv[off:off + 1024 * 1024] = c_bytes
        mv[off:off + 8] = (m ^ 0xA5A5A5A5).to_bytes(8, "little")
    return buf


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=8080)
    ap.add_argument("--mb", type=int, default=200)
    args = ap.parse_args()

    data = build_dataset(args.mb)
    init_hash = hashlib.sha256(data).hexdigest()
    inst_id = secrets.token_hex(8)
    lock = threading.Lock()
    state = {"counter": 0}

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.0"

        def log_message(self, fmt, *a):
            pass

        def _send(self, obj, code=200):
            raw = json.dumps(obj).encode()
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(raw)

        def do_GET(self):
            if self.path == "/state":
                with lock:
                    c = state["counter"]
                self._send({"counter": c, "init_sha256": init_hash, "instance_id": inst_id, "mb": args.mb})
            elif self.path == "/verify":
                t0 = time.monotonic_ns()
                with lock:
                    h = hashlib.sha256(data).hexdigest()
                self._send({"sha256": h, "rehash_ms": round((time.monotonic_ns() - t0) / 1e6, 3)})
            else:
                self._send({"error": "not_found"}, 404)

        def do_POST(self):
            if self.path == "/inc":
                with lock:
                    state["counter"] += 1
                    c = state["counter"]
                self._send({"counter": c})
            elif self.path == "/dirty":
                with lock:
                    limit = min(64 * 1024 * 1024, len(data))
                    for off in range(0, limit, 4096):
                        data[off] ^= 0x5A
                    h = hashlib.sha256(memoryview(data)[:limit]).hexdigest()
                self._send({"dirtied_mib": limit // (1024 * 1024), "head_sha256": h})
            else:
                self._send({"error": "not_found"}, 404)

    srv = ThreadingHTTPServer(("0.0.0.0", args.port), Handler)
    srv.serve_forever()


if __name__ == "__main__":
    main()
