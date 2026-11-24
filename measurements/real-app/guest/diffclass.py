"""Compares two responses to the same request, by structure, and reports counts only.

A response is {"status": int, "headers": [(name, value), ...], "body": bytes}.
compare(a, b, declared) returns:

  status_differs      1 when the status codes differ
  headers             {name: 1} for each header in VARYING_HEADERS whose values differ
  header_other        how many other header names differ (their names are not reported)
  body_identical      the body bytes are the same
  declared            per declaration of the step, how many declared parts differ
  unexplained         segments of the body that still differ once every declared part
                      is masked in both bodies (0 when the masked bodies are identical)

Nothing here guesses why a body differs. A cause is named only for a header in the
fixed list below, or for a part of the body the profile declares as varying:

  {"json": "a.*.b"}     the value at that path of a JSON body; * matches every key or index
  {"regex": "x=(\\w+)"}  the first group of every match in the raw body

Segments are counted on a token level: the bodies are split into runs of letters and
digits and single other bytes, and every non-equal block of a sequence alignment of
the two token lists is one segment.
"""
from __future__ import annotations

import difflib
import json
import re

# Headers whose value is expected to change between two runs of the same request.
VARYING_HEADERS = ("date", "set-cookie", "etag", "last-modified", "expires", "age",
                   "x-request-id", "x-response-time", "server-timing", "vary", "x-nextjs-cache",
                   "x-nextjs-stale-time", "x-nextjs-prerender")

MASK = "\x00mf-declared\x00"
TOKEN = re.compile(rb"[A-Za-z0-9]+|[^A-Za-z0-9]")


def _header_map(headers):
    m: dict[str, list[str]] = {}
    for name, value in headers:
        m.setdefault(name.lower(), []).append(value)
    return {k: sorted(v) for k, v in m.items()}


def _json_paths(node, parts, prefix=()):
    """Every concrete path that the pattern `parts` matches in node."""
    if not parts:
        yield prefix
        return
    head, rest = parts[0], parts[1:]
    if isinstance(node, dict):
        keys = list(node) if head == "*" else ([head] if head in node else [])
        for k in keys:
            yield from _json_paths(node[k], rest, prefix + (k,))
    elif isinstance(node, list):
        if head == "*":
            idx = range(len(node))
        elif head.isdigit() and int(head) < len(node):
            idx = [int(head)]
        else:
            idx = []
        for i in idx:
            yield from _json_paths(node[i], rest, prefix + (i,))


def _get(node, path):
    for p in path:
        node = node[p]
    return node


def _set(node, path, value):
    for p in path[:-1]:
        node = node[p]
    node[path[-1]] = value


def _mask_json(da, db, pattern):
    """Masks the declared JSON paths in both documents; returns how many differ."""
    parts = pattern.split(".") if pattern else []
    pa, pb = set(_json_paths(da, parts)), set(_json_paths(db, parts))
    differing = 0
    for path in pa | pb:
        va = _get(da, path) if path in pa else None
        vb = _get(db, path) if path in pb else None
        if path not in pa or path not in pb or va != vb:
            differing += 1
        if not path:
            return differing, MASK, MASK
        if path in pa:
            _set(da, path, MASK)
        if path in pb:
            _set(db, path, MASK)
    return differing, da, db


def _mask_regex(a: bytes, b: bytes, pattern: str):
    rx = re.compile(pattern.encode())
    ga = [m.group(1) for m in rx.finditer(a)]
    gb = [m.group(1) for m in rx.finditer(b)]
    differing = sum(1 for x, y in zip(ga, gb) if x != y) + abs(len(ga) - len(gb))

    def sub(m):
        s, e = m.span(1)
        return m.group(0)[:s - m.start()] + MASK.encode() + m.group(0)[e - m.start():]
    return differing, rx.sub(sub, a), rx.sub(sub, b)


def segments(a: bytes, b: bytes) -> int:
    if a == b:
        return 0
    ta, tb = TOKEN.findall(a), TOKEN.findall(b)
    sm = difflib.SequenceMatcher(None, ta, tb, autojunk=False)
    return sum(1 for op, *_ in sm.get_opcodes() if op != "equal")


def compare(a: dict, b: dict, declared: list[dict] | None = None) -> dict:
    declared = declared or []
    ha, hb = _header_map(a.get("headers", [])), _header_map(b.get("headers", []))
    headers, other = {}, 0
    for name in sorted(set(ha) | set(hb)):
        if ha.get(name) != hb.get(name):
            if name in VARYING_HEADERS:
                headers[name] = 1
            else:
                other += 1
    body_a, body_b = a["body"], b["body"]
    out = {"status_differs": int(a["status"] != b["status"]), "headers": headers, "header_other": other,
           "body_identical": body_a == body_b, "declared": [0] * len(declared), "unexplained": 0}
    if body_a == body_b:
        return out
    ja = jb = None
    if any("json" in d for d in declared):
        try:
            ja, jb = json.loads(body_a), json.loads(body_b)
        except ValueError:
            ja = jb = None
    for i, d in enumerate(declared):
        if "json" in d and ja is not None:
            out["declared"][i], ja, jb = _mask_json(ja, jb, d["json"])
    if ja is not None:
        body_a = json.dumps(ja, sort_keys=False, separators=(",", ":")).encode()
        body_b = json.dumps(jb, sort_keys=False, separators=(",", ":")).encode()
    for i, d in enumerate(declared):
        if "regex" in d:
            out["declared"][i], body_a, body_b = _mask_regex(body_a, body_b, d["regex"])
    out["unexplained"] = segments(body_a, body_b)
    return out
