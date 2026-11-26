"""What the bench computes from its runs, and the checks that give the numbers
their meaning. Standard library only, no I/O beyond the files it is handed,
so vm/test_analysis.py runs it on the host.

Job 1 (startup): which source each differing Go startup replay comes from.
Job 2 (load): what a replay of the Python build gives with 16 requests in
flight, with the control's log kept per load client.

A run is a dict, one line of runs.jsonl; bench.py fills it from the run's
files with the parse functions here, and evaluate() checks and summarizes
all of them. The fields each check reads are named in its docstring.
"""

import base64
import collections
import hashlib
import json
import os

PROTOCOL_3 = 196608  # PostgreSQL protocol 3.0, the startup message's code
STARTUP_CONNECTIONS = 16  # the Go service opens 16 connections at start
SOURCE_LABELS = ("thread", "draws", "mixed", "unattributed")
REPLAY_LABELS = ("identical",) + SOURCE_LABELS
CREATE_FIELDS = ("seq", "order_id", "customer", "item", "qty", "warehouse", "quote_id", "unit_cents",
                 "total_cents", "created_at", "quoted_at")
FEW_VALUES = 50  # a field with fewer distinct recorded values is reported as changed, never as moved


# ---------------------------------------------------------------- shared

def dir_sha(path):
    """SHA-256 over every regular file under path: its relative path and the SHA-256 of its content."""
    h = hashlib.sha256()
    for root, dirs, files in os.walk(path):
        dirs.sort()
        for name in sorted(files):
            p = os.path.join(root, name)
            if os.path.islink(p) or not os.path.isfile(p):
                continue
            with open(p, "rb") as f:
                digest = hashlib.sha256(f.read()).hexdigest()
            h.update(f"{os.path.relpath(p, path)}\0{digest}\n".encode())
    return h.hexdigest()


def check_recording_unchanged(run):
    """A replay must run against the recording as it was made: run['rec_sha'] is
    the recording's hash taken when it was made, rec_sha_before and rec_sha_after
    the hashes taken just before and just after this replay."""
    want = run.get("rec_sha")
    for k in ("rec_sha_before", "rec_sha_after"):
        if not want or run.get(k) != want:
            return f"{run['name']}: recording {run['rec']} hash {k} {run.get(k)} is not the recorded {want}"
    return None


def check_control_replay(run):
    """A control replay must answer every clock and random read from the
    recording: no real wall-clock value, no real random byte, no open of
    /dev/(u)random, and in the Go build the AT_RANDOM bytes replayed."""
    s = run.get("ctl")
    if s is None:
        return f"{run['name']}: no control stats (the control did not run)"
    bad = [k for k in ("wall_real", "random_real", "random_dev_opens") if s.get(k, 0) != 0]
    if run.get("build") == "go" and s.get("at_random") != 1:
        bad.append("at_random")
    return f"{run['name']}: control replay read real values: {', '.join(bad)}" if bad else None


# ---------------------------------------------------------------- job 1: startup

def parse_startup_log(text):
    """The tracer's S lines (format in src/ctl/ctl.h) as dicts; packet in hex, state [seed, i, c] or None."""
    out = []
    for line in text.splitlines():
        p = line.split()
        if not p or p[0] != "S":
            continue
        if len(p) != 9:
            raise ValueError(f"malformed startup line: {line[:120]}")
        state = None if p[5] == "-" else [p[5], int(p[6]), int(p[7])]
        out.append({"k": int(p[1]), "thread": int(p[2]), "tid": int(p[3]), "m": int(p[4]), "state": state,
                    "packet": p[8]})
    return out


def proxy_startups(pg_lines):
    """The startup messages the database proxy received, in connection order, as hex of
    the message after its length field (protocol code and parameters). SSL and GSS
    requests are not startup messages and are left out."""
    by_conn = {}
    for line in pg_lines:
        e = json.loads(line)
        if e.get("dir") != "C" or e.get("type") != "startup":
            continue
        payload = base64.b64decode(e.get("payload") or "")
        if len(payload) >= 4 and int.from_bytes(payload[:4], "big") == PROTOCOL_3:
            by_conn.setdefault(e["conn"], payload.hex())
    return [by_conn[c] for c in sorted(by_conn)]


def param_order(payload_hex):
    """The parameter names of a startup message, in the order sent."""
    parts = bytes.fromhex(payload_hex)[4:].split(b"\0")
    return tuple(parts[i].decode(errors="replace") for i in range(0, len(parts) - 1, 2) if parts[i])


def check_startup_count(run):
    """Every run, recording or replay, must show the service's 16 startup messages (run['payloads'])."""
    n = len(run.get("payloads") or [])
    return None if n == STARTUP_CONNECTIONS else f"{run['name']}: {n} startup messages, not {STARTUP_CONNECTIONS}"


def check_observer_aligned(run):
    """In an observed arm the tracer's k-th startup write (run['obs']) must be the
    proxy's k-th startup message (run['payloads']) and carry a readable M and
    generator state; otherwise the observations cannot be matched to the
    connections they explain."""
    obs, payloads = run.get("obs") or [], run.get("payloads") or []
    if len(obs) != len(payloads):
        return f"{run['name']}: tracer saw {len(obs)} startup writes, proxy {len(payloads)} startup messages"
    for k, (o, p) in enumerate(zip(obs, payloads)):
        if o["k"] != k or o["packet"][8:] != p:
            return f"{run['name']}: startup write {k} is not the proxy's message {k}"
        if o["m"] < 0 or o["state"] is None:
            return f"{run['name']}: startup write {k} has no readable M or generator state"
    return None


def check_held_fixed(run):
    """In the locked arm the service holds its connection loop on one thread, so
    all 16 startup writes of a run must come from one M; otherwise the lock did
    not hold and the arm measures nothing. Whether that M is the recording's is
    a result (the contingency), not a check."""
    ms = sorted({o["m"] for o in run.get("obs") or []})
    return f"{run['name']}: locked arm, startup writes on {len(ms)} Ms {ms}, not one" if len(ms) != 1 else None


def connection_source(rec_obs, rep_obs):
    """Why one connection's startup message may differ: another M (thread), the same M
    at another generator state (draws), or neither observable differs (none)."""
    if rec_obs["m"] != rep_obs["m"]:
        return "thread"
    if rec_obs["state"] != rep_obs["state"]:
        return "draws"
    return "none"


def attribute_replay(rec, rep):
    """Compares a replay's startup messages with its recording's, connection by
    connection. Returns the differing connections, the replay's labels (a list
    that holds exactly one of REPLAY_LABELS) and, when both runs were observed,
    one contingency key per connection: order, m and state, each same/differs."""
    a, b = rec["payloads"], rep["payloads"]
    differing = [k for k in range(max(len(a), len(b))) if k >= len(a) or k >= len(b) or a[k] != b[k]]
    out = {"differing": differing, "contingency": []}
    ro, po = rec.get("obs"), rep.get("obs")
    if not differing:
        out["labels"] = ["identical"]
    elif ro is None or po is None:
        out["labels"] = ["unattributed"]  # the plain arm observes nothing
    else:
        sources = {connection_source(ro[k], po[k]) for k in differing if k < len(ro) and k < len(po)}
        if "none" in sources or len(sources) == 0:
            out["labels"] = ["unattributed"]
        elif len(sources) == 1:
            out["labels"] = [sources.pop()]
        else:
            out["labels"] = ["mixed"]
    if ro is not None and po is not None:
        for k in range(min(len(a), len(b), len(ro), len(po))):
            out["contingency"].append(" ".join((
                "order-differs" if a[k] != b[k] else "order-same",
                "m-differs" if ro[k]["m"] != po[k]["m"] else "m-same",
                "state-differs" if ro[k]["state"] != po[k]["state"] else "state-same")))
    return out


def tally_attribution(attributions):
    """Counts the replays per label. Every replay must have exactly one label, the
    identical ones 'identical' and the differing ones a source label, so that the
    source labels sum to the number of differing replays, counted apart from the
    labels. Returns (tally, failures)."""
    tally = collections.Counter()
    failures = []
    for name, at in attributions:
        labels = at["labels"]
        tally.update(labels)
        if len(labels) != 1:
            failures.append(f"{name}: {len(labels)} labels {labels}, not one")
        elif at["differing"] and labels[0] not in SOURCE_LABELS:
            failures.append(f"{name}: differs in {len(at['differing'])} connections but labelled {labels[0]}")
        elif not at["differing"] and labels[0] != "identical":
            failures.append(f"{name}: identical but labelled {labels[0]}")
    n_differing = sum(1 for _, at in attributions if at["differing"])
    if sum(tally[l] for l in SOURCE_LABELS) != n_differing:
        failures.append(f"source labels sum to {sum(tally[l] for l in SOURCE_LABELS)}, "
                        f"differing replays are {n_differing}")
    return tally, failures


# ---------------------------------------------------------------- job 2: load

def max_in_flight(intervals):
    """The largest number of requests outstanding at once, each request the
    half-open interval [start, end): one that ends when another starts does not
    overlap it."""
    events = sorted([(s, 1) for s, _ in intervals] + [(e, -1) for _, e in intervals])
    cur = best = 0
    for _, d in events:
        cur += d
        best = max(best, cur)
    return best


def check_in_flight(run):
    """A run claims run['clients'] requests in flight; run['in_flight'] is what its
    load measured (max_in_flight over the responses' send and answer times).
    Fewer means the run did not have the concurrency it reports; more means the
    load tool did not hold each client to one request at a time."""
    if run.get("in_flight") != run["clients"]:
        return f"{run['name']}: {run.get('in_flight')} requests in flight measured, {run['clients']} claimed"
    return None


def check_keyed(run):
    """A keyed arm must have made reads under a client key (run['ctl']['keyed_reads']
    > 0), or the per-client log was not in use; a global arm must have made none."""
    s = run.get("ctl") or {}
    n = s.get("keyed_reads", 0)
    if run["key"] == "client" and n <= 0:
        return f"{run['name']}: keyed arm made no keyed reads"
    if run["key"] == "global" and n != 0:
        return f"{run['name']}: global arm made {n} keyed reads"
    return None


def check_recording(run):
    """A recording must have had no load error (run['load']['errors']) and must end with
    one database row per create request (run['rows'], run['expected_rows'])."""
    if run["load"].get("errors", 0) != 0:
        return f"{run['name']}: recording had {run['load']['errors']} load errors"
    if run.get("rows") != run.get("expected_rows"):
        return f"{run['name']}: {run.get('rows')} rows after the recording, {run.get('expected_rows')} creates sent"
    return None


def check_offline(run):
    """A replay must not reach the real downstream service (run['real_downstream_listening'])."""
    return f"{run['name']}: the real downstream service was listening" if run.get("real_downstream_listening") else None


def request_kinds(req_lines):
    """idx -> create, recent or stats, from the requests file."""
    out = {}
    for line in req_lines:
        q = json.loads(line)
        out[int(q["idx"])] = "create" if q["method"] == "POST" else ("stats" if q["path"] == "/stats" else "recent")
    return out


def load_responses(lines):
    """idx -> (status, body bytes, client, start_ns, end_ns), from the load tool's output."""
    out = {}
    for line in lines:
        e = json.loads(line)
        out[int(e["idx"])] = (e["status"], base64.b64decode(e.get("body") or ""), e["client"], e["start_ns"],
                              e["end_ns"])
    return out


def _json(body):
    try:
        return json.loads(body)
    except ValueError:
        return None


def field_kind(recorded_values, rep_value):
    """How a create field's replayed value differs from the recorded one: changed when
    the field has few distinct recorded values (a warehouse is one of 5, so it would
    nearly always be found elsewhere), moved when the value was recorded for another
    request, new when it was not recorded at all."""
    if len(recorded_values) < FEW_VALUES:
        return "changed"
    return "moved" if json.dumps(rep_value, sort_keys=True) in recorded_values else "new"


def compare_load(kinds, rec, rep):
    """A replay's responses against its recording's, request by request.
    rec and rep are load_responses() results. Returns counts: differing requests,
    status differences (missing responses included), per create field how many
    creates had it same/changed/moved/new, creates identical but for seq, and how
    many recent-orders and stats reads differed."""
    rec_values = collections.defaultdict(set)
    for idx, kind in kinds.items():
        if kind == "create" and idx in rec and rec[idx][0] == 200:
            j = _json(rec[idx][1])
            if isinstance(j, dict):
                for f, v in j.items():
                    rec_values[f].add(json.dumps(v, sort_keys=True))
    out = {"requests": len(kinds), "differing": 0, "status": 0, "creates": 0, "creates_same_except_seq": 0,
           "create_fields": {f: dict.fromkeys(("same", "changed", "moved", "new"), 0) for f in CREATE_FIELDS},
           "recent_differs": 0, "stats_differs": 0}
    for idx, kind in sorted(kinds.items()):
        a, b = rec.get(idx), rep.get(idx)
        if a is None:
            continue
        same = b is not None and a[:2] == b[:2]
        out["differing"] += 0 if same else 1
        if b is None or a[0] != b[0]:
            out["status"] += 1
            continue
        if kind == "create":
            out["creates"] += 1
            ja, jb = _json(a[1]), _json(b[1])
            if not isinstance(ja, dict) or not isinstance(jb, dict):
                continue
            for f in CREATE_FIELDS:
                if ja.get(f) == jb.get(f):
                    out["create_fields"][f]["same"] += 1
                else:
                    out["create_fields"][f][field_kind(rec_values[f], jb.get(f))] += 1
            if {k: v for k, v in ja.items() if k != "seq"} == {k: v for k, v in jb.items() if k != "seq"}:
                out["creates_same_except_seq"] += 1
        elif not same:
            out[f"{kind}_differs"] += 1
    return out


def compare_rows(rec_rows, rep_rows):
    """The database after a replay against the database after its recording: identical
    row for row in sequence order, and identical as a set of rows when seq (the
    order of the inserts) is left out."""
    def without_seq(rows):
        return sorted(json.dumps({k: v for k, v in r.items() if k != "seq"}, sort_keys=True) for r in rows)
    return {"identical": rec_rows == rep_rows, "identical_except_seq": without_seq(rec_rows) == without_seq(rep_rows)}


def compare_replay(kinds, rec, rep, rec_rows, rep_rows):
    """compare_load and compare_rows together; identical means every response and the
    database identical."""
    c = compare_load(kinds, rec, rep)
    c["db"] = compare_rows(rec_rows, rep_rows)
    c["identical"] = c["differing"] == 0 and c["db"]["identical"]
    return c


def check_sanity_identical(run):
    """The keyed log at one client in flight must give identical replays, as the
    global log does in the record-replay slice; otherwise keying broke the control."""
    c = run.get("comparison") or {}
    if run["arm"] == "keyed-c1" and not c.get("identical"):
        return f"{run['name']}: keyed-c1 replay not identical ({c.get('differing')} requests differ)"
    return None


# ---------------------------------------------------------------- evaluate

def _range(xs):
    xs = sorted(xs)
    return [xs[0], xs[len(xs) // 2], xs[-1]] if xs else None


def evaluate(runs):
    """Checks every run and summarizes per arm. Returns (summary, failures)."""
    failures = []

    def fail(msg):
        if msg:
            failures.append(msg)

    recs = {(r["job"], r["arm"], r["rec"]): r for r in runs if r["mode"] == "record"}
    summary = {"startup": {}, "load": {}}

    for r in runs:
        if r["mode"] == "replay":
            fail(check_recording_unchanged(r))
            fail(check_control_replay(r))
            if r["job"] == "load":
                fail(check_offline(r))
        if r["job"] == "startup":
            fail(check_startup_count(r))
            if r["arm"] != "plain":
                fail(check_observer_aligned(r))
            if r["arm"] == "locked":
                fail(check_held_fixed(r))
        else:
            fail(check_in_flight(r))
            fail(check_keyed(r))
            if r["mode"] == "record":
                fail(check_recording(r))
            else:
                fail(check_sanity_identical(r))

    arms = sorted({r["arm"] for r in runs if r["job"] == "startup"})
    for arm in arms:
        attributions, contingency = [], collections.Counter()
        orders = collections.Counter()
        per_rec = collections.defaultdict(lambda: [0, 0])
        for r in runs:
            if r["job"] != "startup" or r["arm"] != arm:
                continue
            orders.update(param_order(p) for p in r.get("payloads") or [])
            if r["mode"] != "replay":
                continue
            rec = recs.get(("startup", arm, r["rec"]))
            if rec is None:
                fail(f"{r['name']}: its recording {r['rec']} is not among the runs")
                continue
            at = attribute_replay(rec, r)
            attributions.append((r["name"], at))
            contingency.update(at["contingency"])
            per_rec[r["rec"]][0] += 1
            per_rec[r["rec"]][1] += 1 if at["differing"] else 0
        tally, tfail = tally_attribution(attributions)
        failures.extend(tfail)
        summary["startup"][arm] = {
            "replays": len(attributions),
            "differing_replays": sum(1 for _, at in attributions if at["differing"]),
            "differing_connections": sum(len(at["differing"]) for _, at in attributions),
            "labels": {l: tally.get(l, 0) for l in REPLAY_LABELS},
            "connections": dict(sorted(contingency.items())),
            "per_recording": {k: {"replays": v[0], "differing": v[1]} for k, v in sorted(per_rec.items())},
            "parameter_orders": len(orders),
        }

    arms = sorted({r["arm"] for r in runs if r["job"] == "load"})
    for arm in arms:
        reps = [r for r in runs if r["job"] == "load" and r["arm"] == arm and r["mode"] == "replay"]
        cs = [r["comparison"] for r in reps if r.get("comparison")]
        fields = {f: {k: sum(c["create_fields"][f][k] for c in cs) for k in ("same", "changed", "moved", "new")}
                  for f in CREATE_FIELDS}
        summary["load"][arm] = {
            "replays": len(reps),
            "identical": sum(1 for c in cs if c["identical"]),
            "differing_requests": _range([c["differing"] for c in cs]),
            "status_differs": sum(c["status"] for c in cs),
            "creates": sum(c["creates"] for c in cs),
            "creates_same_except_seq": sum(c["creates_same_except_seq"] for c in cs),
            "create_fields": fields,
            "recent_differs": sum(c["recent_differs"] for c in cs),
            "stats_differs": sum(c["stats_differs"] for c in cs),
            "db_identical": sum(1 for c in cs if c["db"]["identical"]),
            "db_identical_except_seq": sum(1 for c in cs if c["db"]["identical_except_seq"]),
            "in_flight": _range([r.get("in_flight") for r in runs if r["job"] == "load" and r["arm"] == arm]),
            "keyed_reads": _range([(r.get("ctl") or {}).get("keyed_reads", 0) for r in reps]),
            "wall_exhausted": _range([(r.get("ctl") or {}).get("wall_exhausted", 0) for r in reps]),
            "random_exhausted": _range([(r.get("ctl") or {}).get("random_exhausted", 0) for r in reps]),
        }
    return summary, failures
