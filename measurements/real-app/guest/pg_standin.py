"""A stand-in for PostgreSQL that answers from a recording alone (stage C).

The recording is the pg.jsonl that slice 3's boundary writes (measurements/record-replay,
cmd/boundary): one entry per protocol message, {"conn", "dir" (C client, S server),
"type" ("startup", "ssl-reply" or the message's type byte), "payload" (base64)}, in the
order the proxy saw them. The stand-in listens where the database would and, for each
connection, follows one recorded connection:

  - A connection takes the lowest-numbered unused recorded connection whose first client
    message is the same bytes as its own first message, or else the lowest unused one.
    With none left it is closed and counted (connections_unmatched).
  - Each client message is compared with the recorded client message at the same place
    (client_identical or client_differing); then every recorded server message up to the
    next recorded client message is sent, whatever the client sent. A client message
    after the recorded connection's last one is counted (client_beyond) and the
    connection is closed, so that a client waiting for an answer the recording does not
    hold fails at once instead of waiting.

Nothing is computed: the answers are the recorded bytes. So an answer that depends on
what the client sent (the server's part of a SCRAM exchange depends on the client's
random nonce) is right only when the client sends what it sent while recording.
"""
from __future__ import annotations

import base64
import collections
import json
import socket
import struct
import threading

UNTYPED_CODES = (80877103, 80877104)  # SSLRequest, GSSENCRequest: answered with one byte
STAT_KEYS = ("connections", "connections_unmatched", "client_identical", "client_differing", "client_beyond",
             "server_sent")


def load(path):
    """{conn: [(dir, type, payload bytes), ...]} from a boundary's pg.jsonl, each in log order."""
    conns = collections.OrderedDict()
    with open(path) as f:
        for line in f:
            if not line.strip():
                continue
            e = json.loads(line)
            conns.setdefault(e["conn"], []).append((e["dir"], e["type"], base64.b64decode(e.get("payload") or "")))
    return conns


def _read_exact(sock, n):
    buf = b""
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            return None
        buf += chunk
    return buf


def read_message(sock, untyped):
    """(type, payload) of the next client message, or None at the end of the stream.
    An untyped message (the startup and its SSL or GSS request) has type "startup"."""
    typ = "startup"
    if not untyped:
        b = _read_exact(sock, 1)
        if b is None:
            return None
        typ = b.decode("latin-1")
    lenb = _read_exact(sock, 4)
    if lenb is None:
        return None
    n = struct.unpack("!I", lenb)[0]
    if n < 4:
        return None
    body = _read_exact(sock, n - 4) if n > 4 else b""
    if body is None:
        return None
    return typ, body


def encode(typ, payload):
    """A recorded server message as the bytes to send."""
    if typ == "ssl-reply":
        return payload
    return typ.encode("latin-1") + struct.pack("!I", len(payload) + 4) + payload


class Standin:
    def __init__(self, conns, port, host="127.0.0.1"):
        self.conns = conns
        self.used = set()
        self.lock = threading.Lock()
        self.stats = dict.fromkeys(STAT_KEYS, 0)
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.sock.bind((host, port))
        self.sock.listen(64)
        # Closing a listener does not wake a thread blocked in accept() on every system,
        # so the acceptor wakes on its own to see stop().
        self.sock.settimeout(0.2)
        self.clients = []
        self.threads = []
        self.stopped = False
        self.acceptor = threading.Thread(target=self._accept, daemon=True)

    def start(self):
        self.acceptor.start()
        return self

    def _bump(self, key, n=1):
        with self.lock:
            self.stats[key] += n

    def pick(self, first):
        """The recorded connection a new connection follows (see the module's text)."""
        with self.lock:
            free = [c for c in self.conns if c not in self.used]
            same = [c for c in free if self.conns[c] and self.conns[c][0][0] == "C" and self.conns[c][0][2] == first]
            pick = (same or free or [None])[0]
            if pick is not None:
                self.used.add(pick)
            return pick

    def _accept(self):
        while not self.stopped:
            try:
                c, _ = self.sock.accept()
            except socket.timeout:
                continue
            except OSError:
                return
            with self.lock:
                if self.stopped:
                    c.close()
                    return
                self.clients.append(c)
                t = threading.Thread(target=self._serve, args=(c,), daemon=True)
                self.threads.append(t)
            t.start()

    def _serve(self, c):
        try:
            self.follow(c)
        except OSError:
            pass
        finally:
            try:
                c.close()
            except OSError:
                pass

    def follow(self, c):
        untyped = True
        msg = read_message(c, untyped)
        if msg is None:
            return
        self._bump("connections")
        conn = self.pick(msg[1])
        if conn is None:
            self._bump("connections_unmatched")
            return
        entries, pos = self.conns[conn], 0
        while msg is not None:
            typ, body = msg
            if untyped and not (len(body) >= 4 and struct.unpack("!I", body[:4])[0] in UNTYPED_CODES):
                untyped = False
            if pos >= len(entries):
                self._bump("client_beyond")
                return
            if entries[pos][0] == "C":
                self._bump("client_identical" if entries[pos][1:] == (typ, body) else "client_differing")
                pos += 1
            while pos < len(entries) and entries[pos][0] == "S":
                c.sendall(encode(entries[pos][1], entries[pos][2]))
                self._bump("server_sent")
                pos += 1
            msg = read_message(c, untyped)

    def stop(self, timeout=10.0):
        """Closes the listener and every connection, and waits for their threads.
        Returns the counts; also when a thread does not end (its count is then
        threads_left, and the socket it holds is closed)."""
        with self.lock:
            self.stopped = True
            clients = list(self.clients)
        try:
            self.sock.close()
        except OSError:
            pass
        for c in clients:
            try:
                c.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            try:
                c.close()
            except OSError:
                pass
        for t in [self.acceptor] + list(self.threads):
            if t.is_alive() or t is not self.acceptor:
                t.join(timeout)
        left = sum(1 for t in self.threads if t.is_alive()) + int(self.acceptor.is_alive())
        return {**self.stats, "threads_left": left}
