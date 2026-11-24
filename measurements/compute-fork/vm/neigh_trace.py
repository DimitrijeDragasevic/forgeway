#!/usr/bin/env python3
"""Summarises one Firecracker copy's address-resolution trace as JSON.

    neigh_trace.py TRACE T0_MONO_NS [LOADED_MONO_NS]
    neigh_trace.py report SAMPLES_JSONL   (the markdown section summarize.py
                                           includes, over the traced copies)

TRACE is the text of the tracefs instance measure.sh records (trace_clock
mono): the neighbour table's events for tap0, ARP frames queued to tap0
(net_dev_queue, 42 bytes), ARP frames the kernel dropped (kfree_skb,
protocol 0x0806) and the activation of tap0's queueing discipline (a kprobe
on dev_activate's entry, named dev_activate). T0 is the restore command's start and LOADED the moment the
snapshot-load call returned, both CLOCK_MONOTONIC. Times in the output are ms
from T0. Only events for the guest's address (172.16.0.2) are kept from the
neighbour table; the copy being restored is the only one resolving it.
"""
import json
import re
import sys

GUEST = "172.16.0.2"
LINE = re.compile(r"^\s*(?P<task>.+?)\s+\[\d+\]\s+(?:\S+\s+)?(?P<sec>\d+)\.(?P<frac>\d+):\s+(?P<ev>\w+):\s+(?P<rest>.*)$")
VALID = {"reachable", "stale", "delay", "probe", "permanent", "noarp"}
MODES = ("during", "pinned", "after")


def field(rest, name, pat=r"\S+"):
    m = re.search(r"(?:^|\s)" + name + r"[ =](" + pat + r")", rest)
    return m.group(1) if m else None


def parse(lines, t0_ns):
    for line in lines:
        m = LINE.match(line)
        if not m:
            continue
        ns = int(m["sec"]) * 1_000_000_000 + int(m["frac"].ljust(9, "0")[:9])
        yield round((ns - t0_ns) / 1e6, 3), m["task"].strip(), m["ev"], m["rest"]


def summarise(lines, t0_ns, loaded_ns=None):
    out = {"events": 0, "created_ms": [], "released": [], "qdisc_activated_ms": [], "arp_queued_ms": [],
           "arp_dropped": [], "timer_while_incomplete_ms": [], "updates": [], "resolved": None}
    queued = {}  # skbaddr -> time queued to tap0
    for ms, task, ev, rest in parse(lines, t0_ns):
        out["events"] += 1
        if ev == "dev_activate":
            out["qdisc_activated_ms"].append(ms)
            continue
        if ev == "net_dev_queue":
            skb = field(rest, "skbaddr")
            queued[skb] = ms
            out["arp_queued_ms"].append(ms)
            continue
        if ev == "kfree_skb":
            skb = field(rest, "skbaddr")
            out["arp_dropped"].append({"ms": ms, "location": field(rest, "location"),
                                       "reason": field(rest, "reason:"),
                                       "queued_to_tap0_ms": queued.get(skb), "task": task})
            continue
        if field(rest, "primary_key4", r"[\d.]+") != GUEST:
            continue
        state = field(rest, "nud_state", r"\w+")
        if ev == "neigh_create":
            if field(rest, "created", r"\d") == "1":
                out["created_ms"].append(ms)
        elif ev == "neigh_cleanup_and_release":
            out["released"].append({"ms": ms, "task": task, "state": state})
        elif ev == "neigh_timer_handler" and state == "incomplete":
            out["timer_while_incomplete_ms"].append(ms)
        elif ev == "neigh_update":
            new = field(rest, "new_state", r"\w+")
            u = {"ms": ms, "from": state, "to": new, "update_flags": field(rest, "update_flags", r"[0-9a-f]+"),
                 "task": task}
            if len(out["updates"]) < 20:
                out["updates"].append(u)
            if out["resolved"] is None and state not in VALID and new in VALID:
                out["resolved"] = u
    dropped_at = {d["queued_to_tap0_ms"] for d in out["arp_dropped"]}
    first = out["arp_queued_ms"][0] if out["arp_queued_ms"] else None
    out["first_arp_queued_ms"] = first
    out["first_arp_queued_was_dropped"] = None if first is None else first in dropped_at
    # Firecracker attaching to the tap flushes the unresolved entry (the tap
    # still has no carrier when the attach announces its state change), and a
    # later frame for the guest creates a new entry with a new solicitation.
    # That solicitation is sent only once the tap's queueing discipline has
    # been activated (dev_activate, run by the kernel's link watcher after the
    # carrier comes on); before that the tap drops it.
    # Only an unresolved entry counts: other copies' entries for the same
    # address (on their own tap0) can be released by garbage collection.
    rel = next((r for r in out["released"] if r["state"] == "incomplete"), None)
    after = None
    if rel is not None:
        flush = rel["ms"]
        nxt = next((q for q in out["arp_queued_ms"] if q > flush), None)
        act = next((a for a in out["qdisc_activated_ms"] if a >= flush), None)
        after = {"flushed_ms": flush, "flushed_by": rel["task"].rsplit("-", 1)[0],
                 "qdisc_activated_ms": act, "next_arp_queued_ms": nxt,
                 "next_arp_dropped": None if nxt is None else nxt in dropped_at,
                 "next_arp_before_activation": None if nxt is None or act is None else nxt < act}
    out["after_flush"] = after
    # How the entry became valid: an ARP reply to a solicitation makes it
    # REACHABLE; a frame from the guest it learns the address from (an ARP
    # request or a gratuitous ARP) makes it STALE.
    r = out["resolved"]
    out["resolved_by"] = None if r is None else {"reachable": "ARP reply", "stale": "frame from the guest"}.get(r["to"], r["to"])
    if loaded_ns is not None:
        out["load_returned_ms"] = round((loaded_ns - t0_ns) / 1e6, 3)
    return out


def _stats(v):
    v = sorted(x for x in v if x is not None)
    if not v:
        return "-"
    med = v[len(v) // 2] if len(v) % 2 else (v[len(v) // 2 - 1] + v[len(v) // 2]) / 2
    return f"{med:,.1f} [{v[0]:,.1f}–{v[-1]:,.1f}] (n={len(v)})" if len(v) > 1 else f"{med:,.1f} (n=1)"


def _dist(values):
    d = {}
    for x in values:
        k = "none" if x is None else str(x)
        d[k] = d.get(k, 0) + 1
    return ", ".join(f"{k}: {n}" for k, n in sorted(d.items())) or "-"


def _where(t):
    return [f"{(d.get('location') or '?').split('+')[0]} ({d.get('reason')})" for d in t.get("arp_dropped", [])]


def _yn(x):
    return None if x is None else ("yes" if x else "no")


def _since_load(t, key="resolved"):
    r, load = t.get(key), t.get("load_returned_ms")
    return None if r is None or load is None else r["ms"] - load


def report(rows, slow_ms=1000):
    """Markdown lines and a summary dict over the traced Firecracker copies of samples.jsonl."""
    copies = [r for r in rows if r.get("kind") == "copy" and r.get("method") == "microvm"
              and (r.get("probe") or {}).get("first_response_from_cmd_start_ms") is not None]
    first = lambda r: r["probe"]["first_response_from_cmd_start_ms"]
    slow = lambda r: first(r) >= slow_ms
    traced = [r for r in copies if r.get("traced") and isinstance(r.get("neigh_trace"), dict)
              and not r["neigh_trace"].get("error")]
    md, summ = [], {"groups": {}, "overhead": {}, "slow_copies": []}
    if not traced:
        return md, summ
    md.append("## Address resolution in the traced copies\n")
    md.append("Kernel tracepoints (tracefs, monotonic clock) recorded, from before the restore command until the first "
              "answer: every ARP frame queued to tap0, every ARP frame the kernel dropped (where and why), the moment "
              "tap0's queueing discipline was activated (a kprobe on `dev_activate`), and the neighbour table's events "
              "for the guest's address: entry created, entry flushed (and by which task), retransmission timer fired "
              "while the address was unresolved, and the update that made the entry valid. An ARP reply to a "
              "solicitation makes the entry REACHABLE; a frame from the guest that the host learns the address from "
              "(an ARP request or a gratuitous ARP) makes it STALE. \"Next ARP frame\" is the first solicitation "
              "queued to tap0 after the flush. Times are ms from the restore command's start unless marked. Unlike "
              "the packet capture, the drop event shows frames dropped before they reached the driver's taps.\n")
    md.append("| Build | Probe | Copies | Traced | First ARP frame dropped | Where ARP frames were dropped | "
              "Entry flushed at | Flushed by | Queue activated at | Next ARP frame at | "
              "Next ARP frame before queue activated | Next ARP frame dropped | Timer fired while unresolved | "
              "Entry valid at | Entry valid, after load call returned | How it became valid |")
    md.append("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|")
    builds = sorted({r["build"] for r in traced})
    for b in builds:
        for m in ("during", "pinned", "after"):
            for s_ in (True, False):
                rs = [r for r in traced if r["build"] == b and r.get("probe_mode", "during") == m and slow(r) == s_]
                if not rs:
                    continue
                ts = [r["neigh_trace"] for r in rs]
                af = [t.get("after_flush") or {} for t in ts]
                g = {"n": len(rs),
                     "first_arp_dropped": [t.get("first_arp_queued_was_dropped") for t in ts],
                     "drop_where": [w for t in ts for w in _where(t)],
                     "flushed_ms": [a.get("flushed_ms") for a in af],
                     "flushed_by": [a.get("flushed_by") for a in af],
                     "qdisc_activated_ms": [a.get("qdisc_activated_ms") for a in af],
                     "next_arp_ms": [a.get("next_arp_queued_ms") for a in af],
                     "next_arp_before_activation": [a.get("next_arp_before_activation") for a in af],
                     "next_arp_dropped": [a.get("next_arp_dropped") for a in af],
                     "timer_fired": [len(t.get("timer_while_incomplete_ms", [])) for t in ts],
                     "valid_ms": [(t.get("resolved") or {}).get("ms") for t in ts],
                     "valid_after_load_ms": [_since_load(t) for t in ts],
                     "resolved_by": [t.get("resolved_by") for t in ts]}
                summ["groups"][f"{b}/{m}/{'slow' if s_ else 'not slow'}"] = g
                md.append(f"| {b} | {m} | {'slow' if s_ else 'not slow'} | {len(rs)} | "
                          f"{_dist(map(_yn, g['first_arp_dropped']))} | {_dist(g['drop_where'])} | "
                          f"{_stats(g['flushed_ms'])} | {_dist(g['flushed_by'])} | {_stats(g['qdisc_activated_ms'])} | "
                          f"{_stats(g['next_arp_ms'])} | {_dist(map(_yn, g['next_arp_before_activation']))} | "
                          f"{_dist(map(_yn, g['next_arp_dropped']))} | {_dist(g['timer_fired'])} | "
                          f"{_stats(g['valid_ms'])} | {_stats(g['valid_after_load_ms'])} | {_dist(g['resolved_by'])} |")
    md.append("")
    md.append("Do the diagnostics move the times? First answer of the copies that were not slow, ms from the restore "
              "command's start, traced copies (tracing, Firecracker's metrics and thread times) against copies of "
              "the same series that had none of them.\n")
    md.append("| Build | Probe | Traced | Not traced |")
    md.append("|---|---|---|---|")
    for b in builds:
        for m in ("during", "pinned", "after"):
            rs = [r for r in copies if r["build"] == b and r.get("probe_mode", "during") == m and not slow(r)]
            tr = [first(r) for r in rs if r.get("traced")]
            un = [first(r) for r in rs if not r.get("traced")]
            if not tr:
                continue
            summ["overhead"][f"{b}/{m}"] = {"traced": tr, "not_traced": un}
            md.append(f"| {b} | {m} | {_stats(tr)} | {_stats(un)} |")
    md.append("")
    pred = _prediction(copies, traced, slow)
    if pred:
        summ["prediction"] = pred
        md.append("Predicted against observed slow rate, probe started with the restore command. If a copy is slow "
                  "exactly when the first SYN after the flush falls between the flush and the queue's activation, "
                  "the share of slow copies is the mean of that window (traced copies) divided by the mean interval "
                  "between the probe's requests (all copies: time of the answered request's send over the requests "
                  "before it). Observed: copies of 1,000 ms or more among all copies, traced copies whose next "
                  "ARP frame came before the activation, and traced copies whose next ARP frame was dropped. The "
                  "activation time is the entry of `dev_activate`, which swaps in the queueing discipline a little "
                  "later, so the window and the prediction run short by that much.\n")
        md.append("| Build | Flush to activation (µs) | Interval between requests (ms) | Predicted slow share | "
                  "Observed, all copies | Observed, traced: next ARP frame before activation | "
                  "Observed, traced: next ARP frame dropped |")
        md.append("|---|---|---|---|---|---|---|")
        share = lambda n, d: f"{n}/{d} ({n / max(d, 1):.1%})"
        for b, p in pred.items():
            md.append(f"| {b} | {_stats([w * 1000 for w in p['window_ms']])} | {_stats(p['interval_ms'])} | {p['predicted']:.1%} | "
                      f"{share(p['slow'], p['copies'])} | {share(p['before_activation'], p['traced_with_flush'])} | "
                      f"{share(p['next_arp_dropped'], p['traced_with_flush'])} |")
        md.append("")
    cls = classify(copies, slow_ms, console_index(rows))
    summ["classification"] = cls
    ref = cls["vcpu_wait_reference_ms"]
    md.append(f"Copies whose first answer came {slow_ms:,} ms or more after the restore command started, by arm, and "
              "what the traced ones show. Two flags, which can both be set. *Address resolution*: the trace shows "
              "the first solicitation after the flush dropped by the kernel and the entry left to the "
              "retransmission timer. *vCPU kept waiting*: the copy's vCPU thread waited for a CPU (runnable, "
              "not running; the kernel's schedstat) longer than any traced copy under "
              f"{slow_ms:,} ms did in this run: "
              + (f"{ref:,.1f} ms over {cls['reference_copies']} copies." if ref is not None
                 else "no such copy, so the flag cannot be set.")
              + " *Neither*: a traced copy with neither flag. *No vCPU wait reading*: a traced copy without address "
              "resolution whose vCPU wait was not read. Untraced copies cannot be flagged.\n")
    md.append(f"| Build | Probe | Copies | {slow_ms:,} ms or more | Traced | Address resolution | vCPU kept waiting | "
              "Both | Neither | No vCPU wait reading | Not traced |")
    md.append("|---|---|---|---|---|---|---|---|---|---|---|")
    for key, c in cls["groups"].items():
        b, m = key.split("/")
        md.append(f"| {b} | {m} | {c['copies']} | {c['slow']} | {c['slow_traced']} | {c['address_resolution']} | "
                  f"{c['vcpu_waiting']} | {c['both']} | {c['neither']} | {c['no_vcpu_wait_reading']} | "
                  f"{c['slow'] - c['slow_traced']} |")
    md.append("")
    each = [(key, x) for key, c in cls["groups"].items() for x in c["slow_traced_copies"]]
    if each:
        md.append(f"Each traced copy of {slow_ms:,} ms or more. The flags; the first answer; the time its vCPU thread and "
                  "the VMM thread (Firecracker's event loop) waited for a CPU, and the part of the first answer that "
                  "neither wait accounts for (the first answer less the larger wait: the waits can overlap); then "
                  "what was observed with it, which no flag is defined by: when the entry became valid, the request "
                  "that was answered (number, sent at, ms from the probe's start), the requests that got no answer "
                  "within the probe's 5 s timeout, the times Firecracker found no receive buffer in the guest, the "
                  "frames tap0 dropped, whether the copy wedged afterwards, and the guest kernel's stall lines from "
                  "its console. The copy number is also the number of copies running: every copy of a series stays "
                  "running until the series ends.\n")
        md.append("| Build | Probe | Series | Copy | Flags | First answer | vCPU waiting | VMM waiting | "
                  "Not accounted for by either wait | Entry valid at | Answered request | Timed out | "
                  "No receive buffer | tap0 TX dropped | Wedged | Guest stall lines |")
        md.append("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|")
        for key, x in each:
            b, m = key.split("/")
            flags = ", ".join(f for f, on in (("address resolution", x["address_resolution"]),
                                              ("vCPU kept waiting", x["vcpu_waiting"])) if on) \
                or ("neither" if x["vcpu_waiting"] is False else "no vCPU wait reading")
            md.append(f"| {b} | {m} | {x['series']} | {x['copy']} | {flags} | {x['first_answer_ms']:,.0f} ms | "
                      f"{_fmt(x['vcpu_wait_ms'])} | {_fmt(x['vmm_wait_ms'])} | "
                      f"{_fmt(x['not_accounted_for_by_either_wait_ms'])} | {_fmt(x['entry_valid_ms'])} | "
                      f"{x['answered_attempt']}, {_fmt(x['answered_sent_ms'])} ms | {x['timed_out']} | "
                      f"{_fmt(x['no_rx_avail_buffer'])} | {_fmt(x['tap0_tx_dropped'])} | "
                      f"{'yes' if x['wedged'] else 'no'} | {stall_text(x['guest_stall_lines'])} |")
        md.append("")
    config = next((r for r in rows if r.get("kind") == "config"), {})
    md.extend(_cpu_report(traced, slow, config))
    slow_traced = [r for r in traced if slow(r)]
    if slow_traced:
        md.append("Each slow traced copy: ARP frames queued to tap0 (ms), ARP frames dropped (ms, where), the flush "
                  "and the queue's activation (ms), the retransmission timer firings while unresolved (ms), and the "
                  "update that made the entry valid.\n")
        md.append("| Build | Probe | Series | Copy | First answer | Load call returned | ARP frames queued | "
                  "ARP frames dropped | Entry flushed | Queue activated | Timer fired | "
                  "Entry valid (ms, new state, context) |")
        md.append("|---|---|---|---|---|---|---|---|---|---|---|---|")
        ms_ = lambda x: "-" if x is None else f"{x:.3f}"
        for r in slow_traced:
            t = r["neigh_trace"]
            res, af = t.get("resolved"), t.get("after_flush") or {}
            summ["slow_copies"].append({"build": r["build"], "mode": r.get("probe_mode"), "series": r.get("series"),
                                        "copy": r["copy"], "first_answer_ms": first(r), "trace": t})
            md.append(f"| {r['build']} | {r.get('probe_mode')} | {r.get('series')} | {r['copy']} | {first(r):,.0f} ms | "
                      f"{t.get('load_returned_ms', '-')} | {', '.join(ms_(x) for x in t.get('arp_queued_ms', [])) or '-'} | "
                      + (", ".join(f"{ms_(d['ms'])} {w}" for d, w in zip(t.get('arp_dropped', []), _where(t))) or "-")
                      + f" | {ms_(af.get('flushed_ms'))} | {ms_(af.get('qdisc_activated_ms'))}"
                      + f" | {', '.join(ms_(x) for x in t.get('timer_while_incomplete_ms', [])) or '-'} | "
                      + (f"{res['ms']:.1f}, {res['to']}, {res['task']}" if res else "never") + " |")
        md.append("")
    diag = [r for r in traced if r.get("firecracker_net_metrics") or r.get("firecracker_threads_at_first_answer")]
    if diag:
        md.append("Per-copy diagnostics of the traced copies, at the first answer. Firecracker's own network-device "
                  "counters from its start (frames read from the tap into the guest, times the guest had no receive "
                  "buffer ready, tap and receive-queue events, failed tap reads, frames the guest sent); frames the "
                  "host's tap0 dropped because its queue to Firecracker was full; and, per Firecracker thread, the "
                  "time it ran on a CPU and the time it waited for one (ms, from the kernel's schedstat). A guest "
                  "that spins shows a busy vCPU thread, a guest that waits for an interrupt an idle one, and a "
                  "VMM thread that does not get a CPU a long wait. Then the Firecracker process's page faults "
                  "(major ones went to disk) and the time, between just before the restore and the first answer, "
                  "that some task in the VM stalled waiting for a CPU, for IO or for memory (the kernel's pressure "
                  "figures, ms): a guest waiting on memory or disk shows there. Slow copies one per row (series/copy; "
                  "the copy number is also the number of copies running), the others as a median and range.\n")
        cols = [h for h, _ in FC_NET_FIELDS] + ["tap0 TX dropped"] + [h for h, _ in THREAD_FIELDS + OTHER_FIELDS]
        md.append("| Build | Probe | Copy | First answer | " + " | ".join(cols) + " |")
        md.append("|---|---|---|---|" + "---|" * len(cols))
        for (b, m), rs in _by_group(diag).items():
            fast = [r for r in rs if not slow(r)]
            if fast:
                md.append(f"| {b} | {m} | not slow ({len(fast)}) | {_stats([first(r) for r in fast])} | "
                          + " | ".join(_stats(_values(fast, f)) for f in _fields()) + " |")
            for r in (r for r in rs if slow(r)):
                md.append(f"| {b} | {m} | {r.get('series')}/{r['copy']} | {first(r):,.0f} ms | "
                          + " | ".join(_fmt(_value(r, f)) for f in _fields()) + " |")
        md.append("")
        summ["diagnostics"] = {
            f"{b}/{m}/{'slow' if s_ else 'not slow'}": {".".join(f) if isinstance(f, tuple) else f:
                                                        _values([r for r in rs if slow(r) == s_], f)
                                                        for f in _fields()}
            for (b, m), rs in _by_group(diag).items() for s_ in (True, False)}
    return md, summ


# Firecracker's net metrics shown in the report: (column header, field).
FC_NET_FIELDS = [("Frames to guest", "rx_packets_count"), ("No receive buffer", "no_rx_avail_buffer"),
                 ("Tap events", "rx_tap_event_count"), ("Receive-queue events", "rx_queue_event_count"),
                 ("Tap read fails", "tap_read_fails"), ("Frames from guest", "tx_packets_count")]
# Per-thread times: (column header, (thread name, schedstat field)). Firecracker
# names its threads "firecracker" (the VMM's event loop, which also moves
# frames between the tap and the guest), "fc_api" and "fc_vcpu N".
THREAD_FIELDS = [("vCPU on CPU", ("fc_vcpu 0", "on_cpu_ms")), ("vCPU waiting", ("fc_vcpu 0", "runqueue_wait_ms")),
                 ("VMM on CPU", ("firecracker", "on_cpu_ms")), ("VMM waiting", ("firecracker", "runqueue_wait_ms"))]
# Page faults of the Firecracker process and the VM's pressure-stall time
# during the restore: (column header, (record field, key)).
OTHER_FIELDS = [("Major faults", ("firecracker_faults_at_first_answer", "major")),
                ("Minor faults", ("firecracker_faults_at_first_answer", "minor")),
                ("CPU stall", ("pressure_stall_ms", "cpu_some")), ("IO stall", ("pressure_stall_ms", "io_some")),
                ("Memory stall", ("pressure_stall_ms", "memory_some"))]
VCPU_WAIT, VMM_WAIT = THREAD_FIELDS[1][1], THREAD_FIELDS[3][1]


def arp_delayed(r):
    """For a traced copy, whether its first solicitation after the flush was dropped by the kernel and its entry was
    then left to the retransmission timer; None for a copy without a usable trace. The drop, not its time against
    the dev_activate kprobe, is the signal: the kprobe fires on the function's entry, before it swaps in the queueing
    discipline, and solicitations queued a few microseconds after it have been seen dropped the same way."""
    t = r.get("neigh_trace") if r.get("traced") else None
    if not isinstance(t, dict) or t.get("error"):
        return None
    return bool((t.get("after_flush") or {}).get("next_arp_dropped") and t.get("timer_while_incomplete_ms"))


def vcpu_wait_reference(copies, slow_ms):
    """The longest time a traced copy under slow_ms waited with its vCPU thread runnable but not running, over the
    whole run (every build and probe mode), and how many copies it is taken over; (None, 0) without any."""
    waits = [w for w in (_value(r, VCPU_WAIT) for r in copies
                         if r.get("traced") and r["probe"]["first_response_from_cmd_start_ms"] < slow_ms)
             if w is not None]
    return (max(waits) if waits else None), len(waits)


def stall_lines(consoles, r):
    """The guest kernel's stall lines kept for copy r (kind "console" rows, see measure.sh console_records)."""
    return consoles.get((r["build"], r["kind"], r.get("variant"), r.get("run"), r["copy"], r.get("probe_mode", "during")))


def console_index(rows):
    """Console records keyed as stall_lines looks them up. A record's run is the restore's run number, or the
    series of a copy (measure.sh passes the series as RUN)."""
    return {(c["build"], c["copy_kind"], c["variant"], c["run"], c["copy"], c.get("probe_mode", "during")):
            c.get("stall_lines") for c in rows if c.get("kind") == "console"}


def classify(copies, slow_ms, consoles=None):
    """The copies of slow_ms or more, per build and probe mode, with two flags that can both be set:
    address resolution (the trace, see arp_delayed) and vCPU kept waiting (the copy's vCPU thread waited for a CPU
    longer than any traced copy under slow_ms did in the same run); a traced copy with neither flag is "neither".
    A traced copy without address resolution whose vCPU wait was not read (or with no reference) is counted
    apart, not as neither. Untraced copies have no trace and no thread times, and cannot be flagged."""
    consoles = consoles or {}
    ref, ref_n = vcpu_wait_reference(copies, slow_ms)
    out = {"vcpu_wait_reference_ms": ref, "reference_copies": ref_n, "groups": {}}
    for r in sorted(copies, key=lambda r: (r["build"], MODES.index(r.get("probe_mode", "during")))):
        c = out["groups"].setdefault(f"{r['build']}/{r.get('probe_mode', 'during')}",
                                     {"copies": 0, "slow": 0, "slow_traced": 0, "address_resolution": 0,
                                      "vcpu_waiting": 0, "both": 0, "neither": 0, "no_vcpu_wait_reading": 0,
                                      "slow_traced_copies": []})
        c["copies"] += 1
        first = r["probe"]["first_response_from_cmd_start_ms"]
        if first < slow_ms:
            continue
        c["slow"] += 1
        delayed = arp_delayed(r)
        if delayed is None:
            continue
        c["slow_traced"] += 1
        vw, mw = _value(r, VCPU_WAIT), _value(r, VMM_WAIT)
        waiting = None if vw is None or ref is None else vw > ref
        valid = (r["neigh_trace"].get("resolved") or {}).get("ms")
        if r.get("probe_mode") == "pinned":
            valid = 0.0  # a permanent entry is valid from the start
        c["address_resolution"] += delayed
        c["vcpu_waiting"] += bool(waiting)
        c["both"] += bool(delayed and waiting)
        c["neither"] += not delayed and waiting is False
        c["no_vcpu_wait_reading"] += not delayed and waiting is None
        c["slow_traced_copies"].append({
            "series": r.get("series"), "copy": r["copy"], "first_answer_ms": first,
            "address_resolution": delayed, "vcpu_waiting": waiting, "vcpu_wait_ms": vw, "vmm_wait_ms": mw,
            # The two waits can overlap in time, so the larger one is taken, not their sum.
            "not_accounted_for_by_either_wait_ms": None if vw is None or mw is None else first - max(vw, mw),
            "entry_valid_ms": valid, "answered_attempt": r["probe"].get("answered_attempt"),
            "answered_sent_ms": r["probe"].get("answered_sent_ms"), "timed_out": r["probe"].get("timed_out"),
            "no_rx_avail_buffer": (r.get("firecracker_net_metrics") or {}).get("no_rx_avail_buffer"),
            "tap0_tx_dropped": (r.get("net_drops") or {}).get("tap0_tx_dropped"),
            "wedged": bool(r.get("wedged")), "guest_stall_lines": stall_lines(consoles, r)})
    return out


def stall_text(lines):
    """The guest's stall lines for a table cell: '-' when no console was kept, 'none' when it holds none."""
    if lines is None:
        return "-"
    short = [re.sub(r"^\[\s*[\d.]+\]\s*(watchdog: BUG: )?", "", l).replace("|", "/") for l in lines]
    return "; ".join(short) or "none"


# What had the CPUs (vm/cpu_use.py, record field cpu_use): (column header, getter).
def _top_copies(u):
    return ", ".join(f"{o['copy']}: {o['ms']:,.0f} ({o.get('vcpu', 0):,.0f} vCPU)"
                     for o in u.get("other_copies_top") or []) or "-"


def _top_procs(u):
    return ", ".join(f"{k} {v:,.0f}" for k, v in (u.get("other_processes_top_ms") or {}).items()) or "-"


CPU_FIELDS = [
    ("Interval", lambda r: r["cpu_use"]["interval_ms"]),
    ("Machine busy", lambda r: r["cpu_use"]["machine_busy_ms"]),
    ("Idle", lambda r: r["cpu_use"]["machine_ms"].get("idle")),
    ("Steal", lambda r: r["cpu_use"]["machine_ms"].get("steal")),
    ("This copy, vCPU", lambda r: (r["cpu_use"].get("this_copy_ms") or {}).get("vcpu")),
    ("This copy, VMM", lambda r: (r["cpu_use"].get("this_copy_ms") or {}).get("vmm")),
    ("Other copies", lambda r: r["cpu_use"]["other_copies_ms"]),
    ("Other copies using 1 ms or more", lambda r: r["cpu_use"]["other_copies_busy"]),
    ("Probe", lambda r: r["probe"].get("probe_cpu_ms")),
    ("Restore command", lambda r: r["probe"].get("command_cpu_ms")),
    ("Other processes", lambda r: r["cpu_use"]["other_processes_ms"]),
    ("Not in a process alive at the end", lambda r: r["cpu_use"]["not_in_a_process_alive_at_the_end_ms"]),
]


def _cpu_report(traced, slow, config):
    rs = [r for r in traced if isinstance(r.get("cpu_use"), dict)]
    if not rs:
        return []
    md = ["What had the VM's CPUs, per traced copy, from just before its restore command to just after its first "
          "answer (both readings outside the timed interval; ms of CPU time summed over the machine's "
          f"{rs[0]['cpu_use']['cpus']} CPUs). The machine's split from /proc/stat (busy: user, nice, system, irq "
          "and softirq; steal: time the hypervisor ran something else while a vCPU of this machine wanted to "
          "run). Then time on a CPU from each thread's schedstat: this copy's vCPU and VMM threads, every other "
          "Firecracker copy (the sum, and how many used 1 ms or more), the probe and the restore command (their "
          "own CPU time, which they report), every other process alive at the end, and the busy time not found "
          "in a process alive at the end (processes that ended in between, such as the harness's short-lived "
          "commands; tracing has no process of its own and is charged to the task it runs in). Slow copies one "
          "per row with the busiest other copies (copy number: ms, of which on the vCPU thread) and the busiest "
          "other processes; the others as a median and range.\n"]
    steal = [_safe(f, r) for r in rs for h, f in CPU_FIELDS if h == "Steal"]
    if steal and all(s == 0 for s in steal):
        md.append("Steal read 0 in every reading, so the sharing of the host's CPUs with other machines cannot be "
                  "seen from inside this machine.\n")
    if config.get("kvm_halt_poll_ns") is not None:
        md.append(f"KVM's halt_poll_ns in this machine: {config['kvm_halt_poll_ns']} (how long a halted vCPU's "
                  "thread keeps polling on its CPU before it sleeps).\n")
    heads = [h for h, _ in CPU_FIELDS]
    md.append("| Build | Probe | Copy | First answer | " + " | ".join(heads)
              + " | Busiest other copies | Busiest other processes |")
    md.append("|---|---|---|---|" + "---|" * (len(heads) + 2))
    first = lambda r: r["probe"]["first_response_from_cmd_start_ms"]
    for (b, m), g in _by_group(rs).items():
        fast = [r for r in g if not slow(r)]
        if fast:
            md.append(f"| {b} | {m} | not slow ({len(fast)}) | {_stats([first(r) for r in fast])} | "
                      + " | ".join(_stats([_safe(f, r) for r in fast]) for _, f in CPU_FIELDS)
                      + " | - | - |")
        for r in (r for r in g if slow(r)):
            md.append(f"| {b} | {m} | {r.get('series')}/{r['copy']} | {first(r):,.0f} ms | "
                      + " | ".join(_fmt(_safe(f, r)) for _, f in CPU_FIELDS)
                      + f" | {_top_copies(r['cpu_use'])} | {_top_procs(r['cpu_use'])} |")
    md.append("")
    return md


def _safe(f, r):
    try:
        return f(r)
    except (KeyError, TypeError):
        return None


def _prediction(copies, traced, slow):
    """Per build, probe during: the window between flush and activation, the probe's request interval, the slow
    share they predict (mean window over mean interval, capped at 1) and the observed counts."""
    out = {}
    for b in sorted({r["build"] for r in copies}):
        during = [r for r in copies if r["build"] == b and r.get("probe_mode", "during") == "during"]
        af = [r["neigh_trace"].get("after_flush") or {} for r in traced
              if r["build"] == b and r.get("probe_mode", "during") == "during"]
        window = [a["qdisc_activated_ms"] - a["flushed_ms"] for a in af
                  if a.get("qdisc_activated_ms") is not None and a.get("flushed_ms") is not None]
        interval = [r["probe"]["answered_sent_ms"] / (r["probe"]["answered_attempt"] - 1) for r in during
                    if (r["probe"].get("answered_attempt") or 0) > 1 and r["probe"].get("answered_sent_ms")]
        if not window or not interval:
            continue
        mean = lambda v: sum(v) / len(v)
        out[b] = {"window_ms": window, "interval_ms": interval,
                  "predicted": min(1.0, mean(window) / mean(interval)),
                  "copies": len(during), "slow": sum(1 for r in during if slow(r)),
                  "traced_with_flush": len([a for a in af if a.get("flushed_ms") is not None]),
                  "before_activation": sum(1 for a in af if a.get("next_arp_before_activation")),
                  "next_arp_dropped": sum(1 for a in af if a.get("next_arp_dropped"))}
    return out


def _fields():
    return [f for _, f in FC_NET_FIELDS] + ["tap0_tx_dropped"] + [f for _, f in THREAD_FIELDS + OTHER_FIELDS]


def _value(r, field):
    """One per-copy diagnostic of a row, or None when the row lacks it."""
    if field == "tap0_tx_dropped":
        return (r.get("net_drops") or {}).get("tap0_tx_dropped")
    if isinstance(field, tuple) and field[0] in (f for _, (f, _k) in OTHER_FIELDS):
        return (r.get(field[0]) or {}).get(field[1])
    if isinstance(field, tuple):
        thread, key = field
        return next((t[key] for t in r.get("firecracker_threads_at_first_answer") or [] if t["thread"] == thread), None)
    return (r.get("firecracker_net_metrics") or {}).get(field)


def _values(rows, field):
    return [v for v in (_value(r, field) for r in rows) if v is not None]


def _fmt(v):
    return "-" if v is None else f"{v:,.1f}" if isinstance(v, float) else f"{v:,}"


def _by_group(rows):
    groups = {}
    for r in rows:
        groups.setdefault((r["build"], r.get("probe_mode")), []).append(r)
    return dict(sorted(groups.items()))


def main():
    if sys.argv[1] == "report":
        with open(sys.argv[2], encoding="utf-8") as f:
            rows = [json.loads(l) for l in f if l.strip()]
        print("\n".join(report(rows)[0]))
        return
    t0 = int(sys.argv[2])
    loaded = int(sys.argv[3]) if len(sys.argv) > 3 and sys.argv[3] not in ("", "null") else None
    try:
        with open(sys.argv[1], encoding="utf-8", errors="replace") as f:
            print(json.dumps(summarise(f, t0, loaded), separators=(",", ":")))
    except OSError as e:
        print(json.dumps({"error": str(e)}))


if __name__ == "__main__":
    main()
