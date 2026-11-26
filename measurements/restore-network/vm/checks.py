"""Checks on the raw records of the restore-network measurement (samples.jsonl).

analyse(records) sorts what it finds into five kinds:

- failed checks: something that makes a reading untrustworthy (a timed window
  that does not hold the network setup it claims to, a copy that answers with
  the wrong state, a guest report that contradicts itself or the database's
  own count, a missing record, a variant run without its setting). summarize.py
  exits 1 when there is one, and run.sh then rejects the run.
- failed copies: a restore that did not answer. Counted, listed with what it
  answered when asked once more at its series' end, and counted in the
  timing tables beside its mode, as in compute-fork; the run stands.
- lost pins: a copy whose pinned neighbour entry for the guest was gone at
  its first answer. Counted and listed, as in compute-fork; the run stands.
- missing readings: a reading that should be there and is not (no answer to the
  database call, a CRIU failure without an error line). Counted and listed.
- notes: a finding a check would fail on but has too few readings to judge
  (the mode gap with fewer than GAP_MIN_COPIES copies in a mode). Listed.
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
# Everything from "snapshot loaded" to the first answer happens after the
# copy's network is complete, in both modes, so the two modes' medians of that
# part must agree. A gap of half the kernel's 1 s neighbour retransmission
# timer or more means something other than setup cost entered one mode's
# windows (such as an address resolution started too early and retried).
ANSWER_GAP_MS = 500
# The answered copies each mode needs in a group before that gap fails the
# run; below it, one slow copy sets the median and the gap is a note.
GAP_MIN_COPIES = 3


class Report:
    def __init__(self):
        self.failed, self.failed_copies, self.missing, self.lost_pins, self.notes = [], [], [], [], []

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
    its entry's setup finished before t0. In both modes the settle (SETTLE_S
    of waiting) lies between the pool entry, if any, and t0. Then
    Firecracker's start, its API socket and the loaded snapshot follow, in
    that order, before the answer."""
    p, t, mode, st = r.get("probe") or {}, r.get("times") or {}, r.get("mode"), r.get("settle") or {}
    problems, d = [], {}
    chain = [("settle start", st.get("start_ns")), ("settle end", st.get("end_ns")), ("t0", p.get("t0_mono_ns"))]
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
    probe_start = p.get("probe_start_mono_ns")
    for name, v in chain + [("probe start", probe_start)]:
        if not isinstance(v, int):
            problems.append(f"no reading for {name}")
    if problems:
        return problems, None
    for (n1, v1), (n2, v2) in zip(chain, chain[1:]):
        # The pool entry must be finished strictly before the window opens.
        if v2 < v1 or (n1 == "pool entry set up" and v2 == v1):
            problems.append(f"{n2} ({v2}) comes before {n1} ({v1}): negative duration")
    # The first request must wait for the network, in both modes (mftool
    # probe -start-file): one sent earlier starts the host's address
    # resolution on a half-made link and can add a retransmission timer.
    if probe_start < net[1]:
        problems.append(f"the probe's first request ({probe_start}) went out before the copy's network was "
                        f"ready ({net[1]})")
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


def wrong_state(body, want):
    return not isinstance(body, dict) or body.get("counter") != want.get("counter") \
        or body.get("instance") != want.get("instance")


def check_restore(rep, r, asks=None):
    """A restore's answer and window. Returns its durations, or None when it
    did not answer or its window is not valid. asks: the second_ask records
    by the seq of the copy they asked again."""
    p, w, want = r.get("probe") or {}, where(r), r.get("want") or {}
    if not p.get("ok"):
        err = p.get("error") or "no answer"
        terr = (r.get("times") or {}).get("error")
        ask = (asks or {}).get(r.get("seq"))
        if ask is None:
            rep.fail(w, "a copy that did not answer was not asked again")
            again = "not asked again"
        elif not ask.get("answered"):
            again = "no answer when asked again (hung)"
        elif wrong_state(ask.get("body"), want):
            rep.fail(w, f"asked again, it answered with state {ask.get('body')!r}, not the snapshot's {want!r}")
            again = "wrong state when asked again"
        else:
            again = "answered when asked again (slow)"
        rep.failed_copies.append(f"{w}: {err}" + (f" (restore: {terr})" if terr else "") + f"; {again}")
        return None
    body = p.get("body") or {}
    if wrong_state(body, want):
        rep.fail(w, f"answered with state {body!r}, not the snapshot's {want!r}")
    if r.get("pin_held") is False:
        rep.lost_pins.append(f"{w}: the guest's pinned neighbour entry was gone at the first answer")
    elif r.get("pin_held") is not True:
        rep.miss(w, "the guest's pinned neighbour entry was not read")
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
    # Every outcome is judged against the snapshot's value and, for dbext, the
    # forked database's count before and after the call: without them a call
    # applied unseen or twice cannot be ruled out, so it is not judged.
    if not isinstance(snap, int):
        rep.miss(w, "the database's value at the snapshot was not read")
        return None
    kinds = [a.get("kind") for a in call.get("attempts") or [] if a.get("kind")]
    if case == "dbext":
        fb, fa = r.get("fork_before"), r.get("fork_after")
        if not fb or not fa:
            return None
        if not ok:
            if fa.get("value") != fb.get("value"):
                return "applied_unseen"
            return "failed_" + (kinds[-1] if kinds else "other") if variant == "retry" else (kinds[-1] if kinds
                                                                                               else "other")
        # An answer with no reconnect claims the held connection (the
        # source's), so it failed above as from the wrong database or another
        # connection: a call that answered here retried and reconnected.
        if fa.get("value", 0) > snap + 1:
            return "double_applied"
        if reply.get("value") != snap + 1:
            rep.fail(w, f"the forked database answered {reply.get('value')}, not the snapshot's {snap} + 1")
            return None
        return "remedy_ok"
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
    if not isinstance(snap, int):
        rep.miss(w, "the database's value at the snapshot was not read")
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
    # The service's own protocol reading comes back from memory as it was at
    # the dump; only the kernel's listing after the restore shows what the
    # restored listener is. It is compared with the service's reading before
    # the dump or, when that is missing, with the kernel's listing then.
    after = res.get("ss_mptcp_listeners")
    if not isinstance(after, int):
        rep.miss(w, "ss -M could not list MPTCP sockets after the restore")
        return "restored_protocol_unread", note
    was_mptcp = proto == PROTO_MPTCP if proto in (PROTO_TCP, PROTO_MPTCP) else ss > 0 if isinstance(ss, int) else None
    if was_mptcp is None:
        return "restored_protocol_unread", note
    if was_mptcp and after == 0:
        return "restored_as_tcp", note
    if not was_mptcp and after > 0:
        return "restored_as_mptcp", note
    return "works", note


def check_mode_gap(rep, rows):
    """Cold and pool must agree on the time from snapshot loaded to the first
    answer (see ANSWER_GAP_MS), per group. With fewer than GAP_MIN_COPIES
    answered copies in a mode, one slow copy is its median, so a gap is only
    noted."""
    for group in ("single", "series"):
        med, n = {}, {}
        for mode in NET_MODES:
            v = sorted(d["to_answer_ms"] for r, d in rows if d and r.get("group") == group and r.get("mode") == mode)
            n[mode] = len(v)
            if v:
                med[mode] = v[len(v) // 2] if len(v) % 2 else (v[len(v) // 2 - 1] + v[len(v) // 2]) / 2
        if len(med) < 2 or abs(med["cold"] - med["pool"]) < ANSWER_GAP_MS:
            continue
        msg = f"snapshot loaded to first answer: median {med['cold']:.1f} ms cold against {med['pool']:.1f} ms pool"
        if min(n.values()) >= GAP_MIN_COPIES:
            rep.fail(f"network {group}", f"{msg}; that part follows the network setup in both modes, so something "
                                         f"other than setup cost is in one mode's windows")
        else:
            rep.notes.append(f"network {group}: {msg}; not judged with {n['cold']} cold and {n['pool']} pool "
                             f"copies (fewer than {GAP_MIN_COPIES} in a mode)")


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
    asks = {r.get("of"): r for r in records if r.get("kind") == "second_ask"}
    rows = {"restore": [], "tcp": [], "independence": [], "mptcp": [], "teardown": [], "snapshot": []}
    for r in records:
        k = r.get("kind")
        if k == "restore":
            rows["restore"].append((r, check_restore(rep, r, asks)))
        elif k == "tcp":
            d = check_restore(rep, r, asks)
            src = sources.get(r.get("case"))
            out = None
            if d is not None and src is not None:
                out = tcp_outcome(rep, r, src)
            rows["tcp"].append((r, d, out))
        elif k == "tcp_independence":
            for c in r.get("copies") or []:
                check_restore(rep, c | {"kind": "tcp_independence", "case": "dbin"}, asks)
            rows["independence"].append((r, check_independence(rep, r)))
        elif k == "mptcp":
            rows["mptcp"].append((r, *mptcp_outcome(rep, r)))
        elif k == "teardown":
            rows["teardown"].append(r.get("ms"))
        elif k == "snapshot":
            rows["snapshot"].append(r)
    check_mode_gap(rep, rows["restore"])
    return rep, rows
