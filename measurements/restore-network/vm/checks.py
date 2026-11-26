"""Checks on the raw records of the restore-network measurement (samples.jsonl).

analyse(records) sorts what it finds into four kinds:

- failed checks: something that makes a reading untrustworthy (a timed window
  that does not hold the network setup it claims to, a copy that answers with
  the wrong state, a guest report that contradicts itself or the database's
  own count, a missing record, a variant run without its setting). summarize.py
  exits 1 when there is one, and run.sh then rejects the run.
- failed copies: a restore that did not answer. Counted and listed, as in
  compute-fork; the run stands.
- missing readings: a reading that should be there and is not (no answer to the
  database call, a CRIU failure without an error line). Counted and listed.
- outcomes: what the measurement found (how a stale connection failed, whether
  the retry remedy worked, whether CRIU could checkpoint an MPTCP listener).
  An outcome is a result, never a failed check.

Every duration is a difference of CLOCK_MONOTONIC readings in ns, taken by
mftool (probe, restore, netup)."""
from collections import Counter

# The steps of a copy's network setup, in order: vm/lib.sh net_steps writes
# them (test_lib.py holds the two together).
REQUIRED_STEPS = ("netns_add", "lo_up", "tap_add", "tap_mac", "tap_addr", "tap_up", "neigh_pin", "veth_add",
                  "veth_host_addr", "veth_host_up", "veth_ns_addr", "veth_ns_up", "ip_forward", "dnat")
NET_MODES = ("cold", "pool")
SNAPSHOT_MODES = ("plain", "dbext", "dbin")
TCP_VARIANTS = (("dbext", "stale"), ("dbext", "retry"), ("dbin", "cosnap"))
MPTCP_VARIANTS = ("default", "off")
PROTO_TCP, PROTO_MPTCP = 6, 262
SLOW_MS = 1000


class Report:
    def __init__(self):
        self.failed, self.failed_copies, self.missing = [], [], []

    def fail(self, where, msg):
        self.failed.append(f"{where}: {msg}")

    def miss(self, where, msg):
        self.missing.append(f"{where}: {msg}")


def where(r):
    parts = [r.get("kind", "?")]
    for key in ("case", "variant", "group", "mode", "run", "series", "copy", "rep"):
        if r.get(key) not in (None, 0, ""):
            parts.append(f"{key}={r[key]}")
    return " ".join(parts)


def ms(a, b):
    return (b - a) / 1e6


def window(r):
    """The problems with a restore's timed window, and its durations in ms.

    The window is the probe's: from t0 (just before the restore command
    starts) to the first answer. A cold restore must have every setup step,
    in order, inside it; a pool restore must have only the claim inside it and
    its entry's setup finished before t0. Then Firecracker's start, its API
    socket and the loaded snapshot follow, in that order, before the answer."""
    p, t, mode = r.get("probe") or {}, r.get("times") or {}, r.get("mode")
    problems, chain, d = [], [("t0", p.get("t0_mono_ns"))], {}
    steps, claim = t.get("steps") or [], t.get("claim")
    if mode == "cold":
        if claim:
            problems.append("a cold restore claimed a pool entry")
        names = tuple(s.get("name") for s in steps)
        if names != REQUIRED_STEPS:
            problems.append(f"the setup steps in the window are {list(names)}, not {list(REQUIRED_STEPS)}")
        elif any(s.get("rc") for s in steps):
            problems.append("a setup step failed")
        else:
            for s in steps:
                chain += [(f"{s['name']} start", s.get("start_ns")), (f"{s['name']} end", s.get("end_ns"))]
            d["steps_ms"] = {s["name"]: ms(s["start_ns"], s["end_ns"]) for s in steps
                             if isinstance(s.get("start_ns"), int) and isinstance(s.get("end_ns"), int)}
            net = (steps[0].get("start_ns"), steps[-1].get("end_ns"))
    elif mode == "pool":
        if steps:
            problems.append("a pool restore ran setup steps in its window")
        entry = r.get("pool_entry") or {}
        if tuple(s.get("name") for s in entry.get("steps") or []) != REQUIRED_STEPS or entry.get("error"):
            problems.append("its pool entry was not fully set up")
        if not claim:
            problems.append("a pool restore has no claim")
        else:
            chain = [("pool entry set up", entry.get("end_ns"))] + chain
            chain += [("claim start", claim.get("start_ns")), ("claim end", claim.get("end_ns"))]
            net = (claim.get("start_ns"), claim.get("end_ns"))
    else:
        problems.append(f"unknown network mode {mode!r}")
    chain += [("Firecracker start", t.get("fc_start_ns")), ("API socket", t.get("socket_ns")),
              ("snapshot loaded", t.get("loaded_ns")), ("first answer", p.get("first_response_mono_ns"))]
    for name, v in chain:
        if not isinstance(v, int):
            problems.append(f"no reading for {name}")
    if problems:
        return problems, None
    for (n1, v1), (n2, v2) in zip(chain, chain[1:]):
        # The pool entry must be finished strictly before the window opens.
        if v2 < v1 or (n1 == "pool entry set up" and v2 == v1):
            problems.append(f"{n2} ({v2}) comes before {n1} ({v1}): negative duration")
    if problems:
        return problems, None
    t0, first = p["t0_mono_ns"], p["first_response_mono_ns"]
    d |= {"total_ms": ms(t0, first), "network_ms": ms(*net), "to_fc_start_ms": ms(t0, t["fc_start_ns"]),
          "fc_to_socket_ms": ms(t["fc_start_ns"], t["socket_ns"]), "load_ms": ms(t["socket_ns"], t["loaded_ns"]),
          "to_answer_ms": ms(t["loaded_ns"], first)}
    if mode == "pool":
        d["pool_entry_setup_ms"] = ms(entry["start_ns"], entry["end_ns"]) if isinstance(entry.get("start_ns"), int) \
            else None
    return [], d


def check_restore(rep, r):
    """A restore's answer and window. Returns its durations, or None when it
    did not answer or its window is not valid."""
    p = r.get("probe") or {}
    if not p.get("ok"):
        err = p.get("error") or "no answer"
        terr = (r.get("times") or {}).get("error")
        rep.failed_copies.append(f"{where(r)}: {err}" + (f" (restore: {terr})" if terr else ""))
        return None
    body, want = p.get("body") or {}, r.get("want") or {}
    if not isinstance(body, dict) or body.get("counter") != want.get("counter") \
            or body.get("instance") != want.get("instance"):
        rep.fail(where(r), f"answered with state {body!r}, not the snapshot's {want!r}")
    problems, d = window(r)
    for msg in problems:
        rep.fail(where(r), msg)
    return d


def same_conn(a, b):
    keys = ("conn_id", "instance", "local_port")
    return bool(a) and bool(b) and all(a.get(k) == b.get(k) for k in keys)


def tcp_outcome(rep, r, src):
    """Checks a database call made by a restored copy against the source's
    side of the snapshot (src: the tcp_source record) and, for dbext, the
    forked database's own count; returns the outcome."""
    w, case, variant, call = where(r), r.get("case"), r.get("variant"), r.get("call")
    if not call:
        rep.miss(w, "no answer to POST /db")
        return None
    snap = src.get("snapshot_value")
    ok, reply, rc = call.get("ok"), call.get("reply"), call.get("reconnects", 0)
    before, after = call.get("conn_before"), call.get("conn_after")
    bad = []
    if call.get("retry") != (variant == "retry"):
        bad.append(f"the call ran with retry={call.get('retry')}, which is not the {variant} variant")
    if bool(ok) != (reply is not None):
        bad.append("the guest's report says ok and reply disagree")
    if not same_conn(before, src.get("conn")):
        bad.append(f"the copy did not hold the snapshot's connection when the call began ({before} against "
                   f"{src.get('conn')})")
    if not call.get("retry") and rc:
        bad.append("a call without retry reports a reconnect")
    if ok and reply and rc == 0 and before and \
            (reply.get("conn_id"), reply.get("instance")) != (before.get("conn_id"), before.get("instance")):
        bad.append("an answer with no reconnect came over a connection other than the one held")
    if ok and rc and same_conn(before, after):
        bad.append("a call that reports a reconnect still holds the connection it started with")
    if case == "dbext":
        fb, fa, inst = r.get("fork_before"), r.get("fork_after"), r.get("fork_instance")
        if not fb or not fa:
            rep.miss(w, "the forked database's state was not read")
        elif fb.get("value") != snap or fb.get("accepted") != 0 or fb.get("instance") != inst:
            bad.append(f"the forked database was not at the snapshot point before the call: {fb}")
        if reply and reply.get("instance") == src.get("source_db_instance"):
            bad.append("the copy reached the source's database: the fork is not isolated")
        elif reply and fa and (reply.get("instance") != inst or fa.get("value") != reply.get("value")
                               or fa.get("accepted", 0) < 1):
            bad.append(f"the guest reports an answer ({reply}) that the forked database's count does not back ({fa})")
    elif reply and reply.get("instance") != src.get("source_db_instance"):
        bad.append(f"the answer came from {reply.get('instance')!r}, not the database inside the snapshot")
    for msg in bad:
        rep.fail(w, msg)
    if bad:
        return None
    kinds = [a.get("kind") for a in call.get("attempts") or [] if a.get("kind")]
    if case == "dbext":
        fb, fa = r.get("fork_before") or {}, r.get("fork_after") or {}
        if not ok:
            if fa and fb and fa.get("value") != fb.get("value"):
                return "applied_unseen"
            return "failed_" + (kinds[-1] if kinds else "other") if variant == "retry" else (kinds[-1] if kinds
                                                                                               else "other")
        if variant == "stale":
            return "answered"
        if fa.get("value", 0) > snap + 1:
            return "double_applied"
        if rc >= 1 and reply.get("value") == snap + 1:
            return "remedy_ok"
        return "answered_without_retry"
    # dbin: the database and both ends of the connection were in the snapshot.
    if not ok:
        return "failed_" + (kinds[-1] if kinds else "other")
    if reply.get("value") != snap + 1:
        rep.fail(w, f"the database inside the copy answered {reply.get('value')}, not the snapshot's "
                    f"{snap} + 1")
        return None
    return "ok"


def check_independence(rep, r):
    """Two dbin copies alive at once must each count from the snapshot's value."""
    w, snap = where(r), r.get("snapshot_value")
    values = []
    for c in r.get("copies") or []:
        call = c.get("call") or {}
        if not call.get("ok"):
            rep.miss(w, f"copy {c.get('copy')} did not answer its database call")
            return None
        values.append(call["reply"]["value"])
    if len(values) != 2:
        rep.fail(w, f"{len(values)} copies, not 2")
        return None
    if values != [snap + 1, snap + 1]:
        rep.fail(w, f"the copies' databases answered {values}, not {snap + 1} each: they share a database")
        return False
    return True


def mptcp_outcome(rep, r):
    """Checks one CRIU checkpoint of the natively run service; returns the outcome."""
    w, v = where(r), r.get("variant")
    gd, proto, ss = r.get("godebug_env") or "", r.get("listener_protocol"), r.get("ss_mptcp_listeners")
    bad = []
    if v == "off" and gd != "multipathtcp=0":
        bad.append(f"the off variant ran with GODEBUG={gd!r}, not multipathtcp=0")
    if v == "default" and "multipathtcp" in gd:
        bad.append(f"the default variant ran with GODEBUG={gd!r}")
    if v == "off" and proto == PROTO_MPTCP:
        bad.append("an MPTCP listener although GODEBUG=multipathtcp=0")
    if proto in (PROTO_TCP, PROTO_MPTCP) and isinstance(ss, int) and (ss > 0) != (proto == PROTO_MPTCP):
        bad.append(f"ss shows {ss} MPTCP listeners but the socket's protocol is {proto}")
    for msg in bad:
        rep.fail(w, msg)
    if bad:
        return None, None
    if proto not in (PROTO_TCP, PROTO_MPTCP):
        rep.miss(w, f"the listener's protocol was not read ({proto})")
    if ss is None:
        rep.miss(w, "ss -M could not list MPTCP sockets")
    note = None
    if v == "default" and proto == PROTO_TCP:
        note = f"MPTCP not in effect: the listener is TCP (net.mptcp.enabled={r.get('mptcp_enabled')})"
    dump, res = r.get("dump") or {}, r.get("restore")
    if dump.get("rc") != 0:
        if not dump.get("errors"):
            rep.miss(w, "criu dump failed without an error line")
        return "dump_failed", note
    probe = (res or {}).get("probe") or {}
    if not probe.get("ok"):
        if not (res or {}).get("errors"):
            rep.miss(w, "criu restore failed without an error line")
        return "restore_failed", note
    counter = (probe.get("body") or {}).get("counter")
    if counter != r.get("want_counter"):
        rep.fail(w, f"the restored service answered counter {counter}, not {r.get('want_counter')}")
        return None, note
    return "works", note


def expected(cfg):
    """How many records of each kind a complete run has."""
    exp = Counter()
    for m in NET_MODES:
        exp[("restore", "single", m)] = cfg["runs"]
        for s in range(1, cfg["series"] + 1):
            exp[("restore", "series", m, s)] = cfg["copies"]
    for case, v in TCP_VARIANTS:
        exp[("tcp", case, v)] = cfg["runs"]
    exp[("tcp_independence",)] = 1
    for v in MPTCP_VARIANTS:
        exp[("mptcp", v)] = cfg["reps"]
    for m in SNAPSHOT_MODES:
        exp[("snapshot", m)] = 1
    for case in ("dbext", "dbin"):
        exp[("tcp_source", case)] = 1
    return exp


def count_key(r):
    k = r.get("kind")
    if k == "restore":
        if r.get("group") == "series":
            return (k, "series", r.get("mode"), r.get("series"))
        return (k, r.get("group"), r.get("mode"))
    if k == "tcp":
        return (k, r.get("case"), r.get("variant"))
    if k == "tcp_independence":
        return (k,)
    if k == "mptcp":
        return (k, r.get("variant"))
    if k in ("snapshot",):
        return (k, r.get("mode"))
    if k == "tcp_source":
        return (k, r.get("case"))
    return None


def analyse(records):
    """Runs every check over the records; returns the report and, per record
    kind, the rows summarize.py tabulates."""
    rep = Report()
    cfg = next((r for r in records if r.get("kind") == "config"), None)
    if cfg is None:
        rep.fail("run", "no config record")
        return rep, {}
    if not any(r.get("kind") == "end" for r in records):
        rep.fail("run", "no end record: measure.sh did not finish")
    found = Counter(count_key(r) for r in records)
    for key, n in sorted(expected(cfg).items(), key=str):
        if found[key] != n:
            rep.fail("counts", f"{' '.join(map(str, key))}: {found[key]} records, {n} expected")
    sources = {r.get("case"): r for r in records if r.get("kind") == "tcp_source"}
    for case, src in sources.items():
        if case == "dbext":
            st = src.get("source_db_stats") or {}
            if st.get("value") != src.get("snapshot_value") or st.get("instance") != src.get("source_db_instance"):
                rep.fail(where(src), f"the source database ({st}) is not at the snapshot's value "
                                     f"{src.get('snapshot_value')}")
        if not src.get("conn"):
            rep.fail(where(src), "the source held no database connection at the snapshot")
    rows = {"restore": [], "tcp": [], "independence": [], "mptcp": [], "teardown": [], "snapshot": []}
    for r in records:
        k = r.get("kind")
        if k == "restore":
            rows["restore"].append((r, check_restore(rep, r)))
        elif k == "tcp":
            d = check_restore(rep, r)
            src = sources.get(r.get("case"))
            out = None
            if d is not None and src is not None:
                out = tcp_outcome(rep, r, src)
            rows["tcp"].append((r, d, out))
        elif k == "tcp_independence":
            for c in r.get("copies") or []:
                check_restore(rep, c | {"kind": "tcp_independence", "case": "dbin"})
            rows["independence"].append((r, check_independence(rep, r)))
        elif k == "mptcp":
            rows["mptcp"].append((r, *mptcp_outcome(rep, r)))
        elif k == "teardown":
            rows["teardown"].append(r.get("ms"))
        elif k == "snapshot":
            rows["snapshot"].append(r)
    return rep, rows
