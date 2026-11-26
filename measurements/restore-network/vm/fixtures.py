"""Builders for the records measure.sh writes, shaped as a complete, valid run
that passes every check. Tests change one field to make the bad case."""
import copy
import itertools

import checks

SNAP = 3  # the database's value at the dbext and dbin snapshots
STATE = {"counter": 3, "instance": "a1b2c3"}
SRC_CONN = {"conn_id": "c1", "instance": "src", "local_port": 40000}
IN_CONN = {"conn_id": "c1", "instance": "guest", "local_port": 40001}
MS = 1_000_000


class Clock:
    def __init__(self):
        self.t = 1_000 * MS

    def __call__(self, ms=1.0):
        self.t += int(ms * MS)
        return self.t


def steps(clock):
    out = []
    for name in checks.REQUIRED_STEPS:
        s = clock(0.1)
        out.append({"name": name, "start_ns": s, "end_ns": clock(0.4), "rc": 0})
    return out


SEQ = itertools.count(1)


def restore(mode, group="single", run=1, series=0, copy_=1, kind="restore", snapshot="plain", clock=None):
    clock = clock or Clock()
    entry = None
    if mode == "pool":
        st = clock()
        entry = {"start_ns": st, "steps": steps(clock), "end_ns": clock(0.1)}
    settle = {"start_ns": clock(0.5), "end_ns": clock(2000)}
    t0 = clock(5)
    times = {"start_ns": clock(0.05)}
    if mode == "cold":
        times["steps"] = steps(clock)
    else:
        times["claim"] = {"start_ns": clock(0.01), "end_ns": clock(0.02), "from": "free", "to": "used"}
    probe_start = clock(0.05)  # the ready file appeared: the first request goes out
    times |= {"fc_start_ns": clock(0.5), "socket_ns": clock(6), "loaded_ns": clock(9), "end_ns": clock(0.1)}
    first = clock(2)
    probe = {"ok": True, "t0_mono_ns": t0, "probe_start_mono_ns": probe_start, "first_response_mono_ns": first,
             "first_response_from_cmd_start_ms": (first - t0) / MS, "body": dict(STATE, listener_protocol=6)}
    return {"seq": next(SEQ), "kind": kind, "group": group, "mode": mode, "run": run, "series": series,
            "copy": copy_, "snapshot": snapshot, "settle": settle, "probe": probe, "times": times, "pool_entry": entry,
            "pin_held": True, "want": dict(STATE)}


def unanswered(r, asked_again=True, body=None):
    """Turns restore record r into a copy that did not answer, and returns the
    second_ask record measure.sh's ask_again writes for it (None: not asked)."""
    r["probe"] = {"ok": False, "error": "no answer within 30s", "t0_mono_ns": r["probe"]["t0_mono_ns"]}
    if not asked_again:
        return None
    return {"kind": "second_ask", "of": r["seq"], "timeout_s": 10, "answered": body is not None,
            "curl_rc": 0 if body is not None else 28, "body": body}


def attempt(conn, kind=None, phase="done"):
    a = {"conn_id": conn["conn_id"], "local_port": conn["local_port"], "phase": phase, "ms": 1.0}
    if kind:
        a |= {"kind": kind, "error": kind, "phase": "read"}
    return a


def tcp_dbext(variant, run=1):
    fork = f"fork-{run}-{variant}"
    r = restore("pool", run=run, kind="tcp", snapshot="dbext") | {
        "case": "dbext", "variant": variant, "fork_instance": fork,
        "fork_before": {"instance": fork, "value": SNAP, "accepted": 0, "pid": 9}}
    if variant == "stale":
        r["call"] = {"ok": False, "retry": False, "reply": None, "conn_before": dict(SRC_CONN),
                     "conn_after": None, "reconnects": 0, "attempts": [attempt(SRC_CONN, "reset")],
                     "total_ms": 1.5}
        r["fork_after"] = dict(r["fork_before"])
    else:
        new = {"conn_id": "c1", "instance": fork, "local_port": 40100}
        r["call"] = {"ok": True, "retry": True, "reply": {"instance": fork, "conn_id": "c1", "value": SNAP + 1},
                     "conn_before": dict(SRC_CONN), "conn_after": new, "reconnects": 1,
                     "attempts": [attempt(SRC_CONN, "reset"), attempt(new)], "total_ms": 3.0}
        r["fork_after"] = {"instance": fork, "value": SNAP + 1, "accepted": 1, "pid": 9}
    return r


def tcp_dbin(run=1, group="single", copy_=1):
    r = restore("pool", group=group, run=run, copy_=copy_, kind="tcp", snapshot="dbin")
    r |= {"case": "dbin", "variant": "cosnap",
          "call": {"ok": True, "retry": False, "reply": {"instance": "guest", "conn_id": "c1", "value": SNAP + 1},
                   "conn_before": dict(IN_CONN), "conn_after": dict(IN_CONN), "reconnects": 0,
                   "attempts": [attempt(IN_CONN)], "total_ms": 0.4}}
    return r


def mptcp(variant, rep=1):
    if variant == "off":
        return {"kind": "mptcp", "variant": "off", "rep": rep, "godebug_env": "multipathtcp=0",
                "listener_protocol": 6, "ss_mptcp_listeners": 0, "mptcp_enabled": "1",
                "state_before": dict(STATE), "want_counter": 3, "dump": {"rc": 0, "ms": 80.0, "errors": []},
                "restore": {"probe": {"ok": True, "body": dict(STATE)}, "errors": [], "ss_mptcp_listeners": 0}}
    return {"kind": "mptcp", "variant": "default", "rep": rep, "godebug_env": "", "listener_protocol": 262,
            "ss_mptcp_listeners": 1, "mptcp_enabled": "1", "state_before": dict(STATE), "want_counter": 3,
            "dump": {"rc": 1, "ms": 20.0, "errors": ["Error (fixture): a made-up dump error line"]},
            "restore": None}


def run(runs=2, series=1, copies=2, reps=2):
    """A complete run with the given sizes."""
    recs = [{"kind": "config", "quick": False, "runs": runs, "series": series, "copies": copies, "reps": reps,
             "counter_target": 3, "guest_mem_mib": 256, "settle_s": 2}]
    for m in checks.SNAPSHOT_MODES:
        recs.append({"kind": "snapshot", "mode": m, "create_ms": 300.0, "source_state": dict(STATE),
                     "memory_file_bytes": 256 << 20})
    for m in checks.NET_MODES:
        recs.append(restore(m, group="warmup", run=0))
        for r in range(1, runs + 1):
            recs.append(restore(m, run=r))
        for s in range(1, series + 1):
            clock = Clock()
            for k in range(1, copies + 1):
                recs.append(restore(m, group="series", run=0, series=s, copy_=k, clock=clock))
    recs.append({"kind": "teardown", "ms": 12.0})
    recs.append({"kind": "tcp_source", "case": "dbext", "snapshot_value": SNAP, "source_db_instance": "src",
                 "conn": dict(SRC_CONN), "source_db_stats": {"instance": "src", "value": SNAP, "accepted": 1,
                                                             "pid": 7}})
    for r in range(1, runs + 1):
        recs += [tcp_dbext("stale", r), tcp_dbext("retry", r)]
    recs.append({"kind": "tcp_source", "case": "dbin", "snapshot_value": SNAP, "source_db_instance": "guest",
                 "conn": dict(IN_CONN), "source_db_stats": None})
    for r in range(1, runs + 1):
        recs.append(tcp_dbin(r))
    # measure.sh's tcp_independence: restore_copy's records with the call added.
    copies_ = [tcp_dbin(1, group="independence", copy_=k) for k in (1, 2)]
    for c in copies_:
        for key in ("case", "variant"):
            c.pop(key)
    recs.append({"kind": "tcp_independence", "case": "dbin", "snapshot_value": SNAP, "copies": copies_})
    for rep in range(1, reps + 1):
        recs += [mptcp("default", rep), mptcp("off", rep)]
    recs.append({"kind": "end", "finished": "2026-11-26T00:00:00Z"})
    return recs


def find(recs, **match):
    """The first record whose fields equal match."""
    return next(r for r in recs if all(r.get(k) == v for k, v in match.items()))


def clone(recs):
    return copy.deepcopy(recs)
