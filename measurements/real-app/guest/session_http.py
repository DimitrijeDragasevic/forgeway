"""The scripted visitor session as a plain sequence of HTTP requests.

The session comes from the profile (`session` in profile.json): a login request, then
steps that each fetch one path with the session cookie. Steps are named by letter in
everything this module returns (A is the login, then B, C, ...), so a caller can write
its output where application names must not appear.

Between two requests the timed session does only what the session itself needs: it
keeps the cookie and reads a value a later path uses (a step's `capture`). Counting
items, hashing and saving bodies happen after the last step.

Used by mf.py; usable alone:
  python3 -I session_http.py PROFILE_JSON BASE_URL CREDENTIALS_JSON
"""
from __future__ import annotations

import hashlib
import http.client
import io
import json
import re
import socket
import sys
import time
import urllib.parse

LETTERS = "ABCDEFGHIJKLMNOPQRSTUVWXYZ"


def substitute(text: str, values: dict[str, str]) -> str:
    """Replaces {NAME} with values[NAME]; a placeholder with no value is an error."""
    def repl(m: re.Match[str]) -> str:
        key = m.group(1)
        if key not in values:
            raise KeyError(f"no value for placeholder {{{key}}}")
        return values[key]
    return re.sub(r"\{([A-Z0-9_]+)\}", repl, text)


def substitute_tree(node, values):
    if isinstance(node, str):
        return substitute(node, values)
    if isinstance(node, list):
        return [substitute_tree(n, values) for n in node]
    if isinstance(node, dict):
        return {k: substitute_tree(v, values) for k, v in node.items()}
    return node


def json_path(doc, path: str):
    """Follows a dotted path ("a.b.0.c") through dicts and lists."""
    node = doc
    for part in path.split(".") if path else []:
        if isinstance(node, list):
            node = node[int(part)]
        else:
            node = node[part]
    return node


def count_items(spec: dict | None, body: bytes) -> int | None:
    """Items a step returned: the length of a JSON array or object at `json`, or the
    number of matches of `regex` in the raw body. None when the step declares no count."""
    if not spec:
        return None
    if "json" in spec:
        try:
            node = json_path(json.loads(body), spec["json"])
        except (ValueError, KeyError, IndexError, TypeError):
            return 0
        if isinstance(node, (list, dict)):
            return len(node)
        return 0
    if "regex" in spec:
        return len(re.findall(spec["regex"].encode(), body))
    raise ValueError("items needs json or regex")


class _Bounded:
    """A connected socket whose every operation (each send, each read) waits at most
    the client's timeout and never past the request's deadline: a server that trickles
    its answer cannot hold a request longer than that."""

    def __init__(self, sock, timeout: float, deadline: float):
        self.sock, self.timeout, self.deadline = sock, timeout, deadline

    def cap(self):
        left = self.deadline - time.monotonic()
        if left <= 0:
            raise socket.timeout("timed out")
        self.sock.settimeout(min(self.timeout, left))

    def sendall(self, data):
        self.cap()
        return self.sock.sendall(data)

    def makefile(self, mode="rb"):
        return io.BufferedReader(_BoundedReader(self))

    def close(self):
        """Nothing: http.client closes the connection once the headers say it will close,
        before the body is read; Client.request closes the socket after the read."""


class _BoundedReader(io.RawIOBase):
    def __init__(self, owner: _Bounded):
        self.owner = owner

    def readable(self):
        return True

    def readinto(self, b):
        self.owner.cap()
        return self.owner.sock.recv_into(b)


class Client:
    """One HTTP/1.1 connection per request (as a browser's first request on a fresh
    connection would be), a cookie jar, and a monotonic clock around each exchange."""

    def __init__(self, base_url: str, timeout: float = 300.0):
        u = urllib.parse.urlsplit(base_url)
        self.host, self.port = u.hostname, u.port or 80
        self.origin = f"{u.scheme}://{u.netloc}"
        self.timeout = timeout
        self.cookies: dict[str, str] = {}

    def request(self, method: str, path: str, body: bytes | None = None,
                headers: dict[str, str] | None = None, deadline: float | None = None):
        """Returns (status, headers, body, ms). Each socket operation (the connection,
        each send, each read) waits at most `timeout`; with a `deadline` (a
        time.monotonic() value) each also waits at most the time left to it, so the
        whole request ends by then (socket.timeout)."""
        h = {"Accept-Encoding": "identity"}
        if self.cookies:
            h["Cookie"] = "; ".join(f"{k}={v}" for k, v in self.cookies.items())
        h.update(headers or {})
        deadline = float("inf") if deadline is None else deadline
        left = deadline - time.monotonic()
        if left <= 0:
            raise socket.timeout("timed out")
        conn = http.client.HTTPConnection(self.host, self.port, timeout=min(self.timeout, left))
        t0 = time.monotonic()
        sock = None
        try:
            conn.connect()
            sock = conn.sock
            conn.sock = _Bounded(sock, self.timeout, deadline)
            conn.request(method, path, body=body, headers=h)
            resp = conn.getresponse()
            data = resp.read()
            t1 = time.monotonic()
        finally:
            conn.close()
            if sock is not None:
                sock.close()
        got = resp.getheaders()
        for name, value in got:
            if name.lower() == "set-cookie":
                pair = value.split(";", 1)[0]
                if "=" in pair:
                    k, v = pair.split("=", 1)
                    if v:
                        self.cookies[k.strip()] = v.strip()
                    else:
                        self.cookies.pop(k.strip(), None)
        return resp.status, got, data, (t1 - t0) * 1000.0


def run_session(profile: dict, base_url: str, creds: dict[str, str], between=None, client=None,
                login=True) -> list[dict]:
    """Runs the session once. Returns one record per step, login first (without login,
    the steps alone, on the cookies of the `client` given):
    {step, status, ms, t_end, expect_status, expect_items, items, bytes, sha256,
     headers, body}, where t_end is the time.monotonic() at which the response was
    complete. `between(letter, phase)` is called before each step ("before") and after
    it ("after"), and what it returns after the step is stored as `between`; it is for
    an untimed pass and is never given in a timed one. A `client` given is used, and
    keeps the session's cookies for the caller; by default a new one."""
    session = profile["session"]
    values = {"BASE_URL": base_url, **creds}
    client = client or Client(base_url)
    raw = []

    def one(letter, method, path, body, headers, spec, capture, expect_status):
        if between:
            between(letter, "before")
        status, hdrs, data, ms = client.request(method, path, body, headers)
        t_end = time.monotonic()
        rec = {"step": letter, "status": status, "ms": round(ms, 2), "t_end": t_end, "headers": hdrs, "body": data,
               "spec": spec, "expect_status": expect_status}
        if between:
            rec["between"] = between(letter, "after")
        for name, path_expr in (capture or {}).items():
            try:
                values[name] = str(json_path(json.loads(data), path_expr))
            except (ValueError, KeyError, IndexError, TypeError):
                rec["capture_failed"] = True
        raw.append(rec)

    if login:
        s = substitute_tree(session["login"]["http"], values)
        body = s.get("json")
        headers = {"Origin": client.origin, **s.get("headers", {})}
        if body is not None:
            body = json.dumps(body).encode()
            headers.setdefault("Content-Type", "application/json")
        elif "form" in s:
            body = urllib.parse.urlencode(s["form"]).encode()
            headers.setdefault("Content-Type", "application/x-www-form-urlencoded")
        one(LETTERS[0], s.get("method", "POST"), s["path"], body, headers, None, None, s.get("expect_status", 200))

    for i, step in enumerate(session["steps"], start=1):
        try:
            path = substitute(step["path"], values)
        except KeyError:
            # An earlier capture failed: the step cannot be requested. It is recorded
            # as failed (status 0) so the run's checks fail instead of the driver.
            raw.append({"step": LETTERS[i], "status": 0, "ms": None, "t_end": time.monotonic(), "headers": [],
                        "body": b"", "spec": step.get("items"), "expect_status": step.get("expect_status", 200),
                        "capture_failed": True})
            continue
        one(LETTERS[i], "GET", path, None, {"Accept": step.get("accept", "*/*")},
            step.get("items"), step.get("capture"), step.get("expect_status", 200))

    # After the session: counts and hashes.
    for rec in raw:
        spec = rec.pop("spec")
        rec["expect_items"] = spec.get("expect") if spec else None
        rec["items"] = count_items(spec, rec["body"])
        rec["bytes"] = len(rec["body"])
        rec["sha256"] = hashlib.sha256(rec["body"]).hexdigest()
    return raw


def main(argv):
    if len(argv) != 4:
        print(__doc__, file=sys.stderr)
        return 2
    with open(argv[1]) as f:
        profile = json.load(f)
    with open(argv[3]) as f:
        creds = json.load(f)
    for rec in run_session(profile, argv[2], creds):
        print(json.dumps({k: v for k, v in rec.items() if k not in ("headers", "body")}))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
