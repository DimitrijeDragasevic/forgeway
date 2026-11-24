"""Turns samples.jsonl from measure.sh into summary.json and summary.md.

Usage: python3 summarize.py RESULTS_DIR

Every number in summary.md is computed here from samples.jsonl (and, for the
wedge comparison, conntrack-events.txt); nothing is typed in by hand.
"""
import json
import math
import re
import statistics
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))  # neigh_trace.py sits beside this file
import neigh_trace  # noqa: E402

out = Path(sys.argv[1])
all_rows = [json.loads(l) for l in (out / "samples.jsonl").read_text().splitlines() if l.strip()]
config = next(r for r in all_rows if r["kind"] == "config")
METHODS = [("criu", "Podman + CRIU"), ("microvm", "Firecracker")]
COLD_OF = {"criu": "container", "microvm": "microvm"}
BUILDS = ["go", "python"]
RESTORE_KINDS = ("restore", "copy", "write_copy")
# A copy is "slow" when its first answer came this long or longer after its
# restore command started, or when it gave none (see is_slow).
SLOW_MS = 1000
# Probe modes of the Firecracker copies: during (probe from the restore
# command's start), pinned (the same, with the guest's neighbour entry set as
# permanent before the restore), plain (as during, with no diagnostic on any
# copy), after (probe once the command has returned).
FC_MODES = ("during", "pinned", "plain", "after")
# The value a copy with no answer to /state takes in a distribution: it sorts
# above every answer, and fmt and num print it as "over the limit".
NO_ANSWER = math.inf


def stats(values):
    v = [x for x in values if x is not None]
    if not v:
        return None
    return {"median": statistics.median(v), "min": min(v), "max": max(v), "n": len(v)}


def pct(values, p):
    v = sorted(x for x in values if x is not None)
    return v[max(0, math.ceil(p * len(v)) - 1)] if v else None


def num(v, digits=0):
    if v is None:
        return "-"
    return "over the limit" if v == NO_ANSWER else f"{v:,.{digits}f}"


def ms(v, digits=0):
    return num(v, digits) if v is None or v == NO_ANSWER else f"{num(v, digits)} ms"


def fmt(s, unit="ms", digits=0):
    if not s:
        return "not measured"
    med = num(s["median"], digits) + ("" if s["median"] == NO_ANSWER or not unit else f" {unit}")
    if s["n"] == 1:
        return f"{med} (n=1)"
    return f"{med} [{num(s['min'], digits)}–{num(s['max'], digits)}] (n={s['n']})"


def answered_stats(values):
    """stats over the samples that answered, with "of": how many samples there were; None for no sample."""
    v = [x for x in values if x is not None]
    if not v:
        return None
    return (stats([x for x in v if x != NO_ANSWER]) or {"n": 0}) | {"of": len(v)}


def fmt_answered(s):
    """A cell of answered_stats: the answered samples' median [min-max], and how many answered when not all did."""
    if not s:
        return "not measured"
    if s["n"] == 0:
        return f"none of {s['of']} answered"
    return fmt(s) + ("" if s["n"] == s["of"] else f", {s['n']} of {s['of']} answered")


def sel(**kw):
    return [r for r in rows if all(r.get(k) == v for k, v in kw.items())]


def field(rs, name):
    return [r.get(name) for r in rs]


def probe(r, name):
    return (r.get("probe") or {}).get(name)


def from_cmd(r):
    """First answer, ms from the start of the restore or start command; NO_ANSWER for a copy that gave none."""
    return NO_ANSWER if r.get("no_state_answer") else probe(r, "first_response_from_cmd_start_ms")


def first_response(r):
    """First answer, ms from the probe's start; NO_ANSWER for a copy that gave none."""
    return NO_ANSWER if r.get("no_state_answer") else r.get("first_response_ms")


def is_slow(r):
    v = from_cmd(r)
    return v is not None and v >= SLOW_MS


def share(rs):
    s = sum(map(is_slow, rs))
    return {"n": len(rs), "slow": s, "share": s / len(rs) if rs else None}


def mode(r):
    return r.get("probe_mode", "during")


def series_of(r):
    return r.get("series", r.get("run"))


def plain(r):
    """A copy without diagnostics: not traced (no trace, Firecracker metrics, thread times, CPU readings, fault
    counts or pressure figures, some of which act inside the timed interval) and not captured."""
    return not r.get("traced") and not r.get("pcap")


def resolution_delayed(r):
    """True when a traced copy's first answer waited on address resolution (neigh_trace.resolution_delay > 0);
    None when it has no usable trace."""
    d = neigh_trace.resolution_delay(r)
    return None if d is None else d > 0


def counts(d):
    return ", ".join(f"{k.replace('_', ' ')} {v}" for k, v in sorted((d or {}).items())) or "none"


def is_pinned(r):
    return r.get("kind") == "copy" and r.get("method") == "microvm" and mode(r) == "pinned"


# Pinned-mode figures use only the copies whose pin held. A build whose pinned copies held their pin in fewer than
# half of them is not measured in pinned mode at all: every one of its pinned copies is left out of the figures, and
# the copies and pinned tables say "not measured" with the counts. `rows` is what every figure is computed from;
# `all_rows` keeps every sample for the run's totals, the state and clock checks and the list of failed copies.
pins = {b: {"copies": sum(is_pinned(r) and r["build"] == b for r in all_rows),
            "held": sum(is_pinned(r) and r["build"] == b and r.get("pin_held") is True for r in all_rows)}
        for b in BUILDS}
for p in pins.values():
    p["measured"] = p["copies"] > 0 and 2 * p["held"] >= p["copies"]
rows = [r for r in all_rows if not is_pinned(r) or (r.get("pin_held") is True and pins[r["build"]]["measured"])]


def pins_note(b):
    """The pinned copies of build b (or "both") left out of the figures, for a table cell."""
    bs = BUILDS if b == "both" else [b]
    n, held = sum(pins[x]["copies"] for x in bs), sum(pins[x]["held"] for x in bs)
    if not all(pins[x]["measured"] for x in bs if pins[x]["copies"]):
        return f"not measured ({held} of {n} pins held)"
    return f"{n - held} pins lost, left out" if held < n else ""


summary = {"config": config, "timing": {}, "copies": {}, "slow": {}, "copies_alive": {}, "probe": {}, "pcap": {},
           "memory": {}, "memory_equal_counts": {}, "write_load": {}, "snapshots": {}, "state": {}, "pins": pins}
end = next((r for r in all_rows if r["kind"] == "end"), None)
copy_rows = [r for r in all_rows if r["kind"] in RESTORE_KINDS]
lost = [r["trace_lost_events"] for r in copy_rows if r.get("trace_lost_events")]
failed_by_method = {}
for r in copy_rows + [r for r in all_rows if r["kind"] == "start"]:
    if r.get("failed_copy"):
        k = f"{r['method']} {r['kind']}"
        failed_by_method[k] = failed_by_method.get(k, 0) + 1
summary["run"] = {"finished": bool(end), "failed_checks": end and end["failed_checks"],
                  "failed_copies": end and end["failed_copies"],
                  "failed_copies_by_kind": end and end["failed_copies_by_kind"],
                  "missing_readings": end and end["missing_readings"],
                  "missing_readings_total": end and end["missing_readings_total"],
                  "pins_lost": end and end["pins_lost"],
                  "trace_events_lost": sum(lost), "copies_with_trace_events_lost": len(lost)}
md = []
md.append("# compute-fork results\n")
md.append(f"Generated by `vm/summarize.py` from `samples.jsonl`. Run started {config['started']}, "
          f"{'quick run' if config['quick'] else 'full run'}: {config['runs']} runs per timing, "
          f"{config['series']} series of up to {config['copies']} copies per build (for Firecracker, per probe mode), "
          f"{config['snapshot_reps']} snapshot creations per build. "
          "Cells are median [min–max] (n = number of samples). Every duration is a difference of readings of the "
          "VM's monotonic clock. "
          + (f"The run finished with {end['failed_checks']} failed checks; "
             f"{end['failed_copies']} failed copies ({counts(end['failed_copies_by_kind'])}: no answer to /state "
             f"within the probe's limit, or the right state and then no answer to /verify within "
             f"{config.get('verify_timeout_s', '?')} s; per method and kind: {counts(failed_by_method)}), which stay "
             "in every table, a missing answer as *over the limit* (in the first table, as the count that answered); "
             f"{end['missing_readings_total']} missing diagnostic readings ({counts(end['missing_readings'])}), "
             "whose copies are kept, and left unlabelled only when the label is computed from the missing reading; "
             f"{end['pins_lost']} pinned neighbour entries that did not hold, whose copies are left out of every "
             f"figure and counted in the copies and pinned tables; {sum(lost)} trace events lost over {len(lost)} "
             "copies."
             if end else "The run did not finish: there is no end record.") + "\n")

# --- time to first response ---------------------------------------------------
md.append("## Time from command to first successful response\n")
md.append("| Method | Build | Cold start, caches warm | Cold start, caches dropped | Restore, caches warm | Restore, caches dropped |")
md.append("|---|---|---|---|---|---|")
for m, label in METHODS:
    for b in BUILDS:
        cells = {}
        for kind, method in (("start", COLD_OF[m]), ("restore", m)):
            for v in ("warm", "dropcache"):
                cells[f"{kind}_{v}"] = answered_stats([first_response(r)
                                                       for r in sel(kind=kind, method=method, build=b, variant=v)])
        summary["timing"][f"{m}/{b}"] = cells
        md.append(f"| {label} | {b} | {fmt_answered(cells['start_warm'])} | {fmt_answered(cells['start_dropcache'])} | "
                  f"{fmt_answered(cells['restore_warm'])} | {fmt_answered(cells['restore_dropcache'])} |")
md.append("\nThis is the headline time: from the start or restore command to the first HTTP 200, with the probe "
          "running from the moment the command starts. A start or restore that gave no answer within the probe's "
          "limit is not a time: a cell gives the median, minimum and maximum of those that answered, and how many "
          "answered of how many when not all did. Cold start for the Podman + CRIU row is method 1, `podman run` "
          "of the image. Cold start for Firecracker is a boot of the microVM from its kernel and root filesystem.\n")
net = next(iter(sel(kind="network_setup")), None)
if net:
    s = stats(net["per_namespace_ms"])
    summary["network_setup"] = {"namespaces": net["namespaces"], "per_namespace_ms": s}
    md.append(f"Network setup is not in the Firecracker times: each copy's network namespace, tap device and DNAT "
              f"rule were created before the clock started, {fmt(s, digits=1)} per namespace "
              f"({net['namespaces']} namespaces). Every Podman time includes the container's network setup.\n")

md.append("## Time from restore command to the command returning\n")
md.append("The same restores as above, timed to when the restore command exited. Gap: command returned minus first "
          "response, per restore; positive means the copy answered before its restore command had finished.\n")
md.append("| Method | Build | Command returned, caches warm | Command returned, caches dropped | Gap, caches warm | Gap, caches dropped |")
md.append("|---|---|---|---|---|---|")
for m, label in METHODS:
    for b in BUILDS:
        cells = {}
        for v in ("warm", "dropcache"):
            rs = sel(kind="restore", method=m, build=b, variant=v)
            cells[f"returned_{v}"] = stats(field(rs, "cmd_exit_ms"))
            cells[f"gap_{v}"] = stats([r["cmd_exit_ms"] - r["first_response_ms"] for r in rs
                                       if r.get("cmd_exit_ms") is not None and r.get("first_response_ms") is not None])
        summary["timing"][f"{m}/{b}"].update(cells)
        md.append(f"| {label} | {b} | {fmt(cells['returned_warm'])} | {fmt(cells['returned_dropcache'])} | "
                  f"{fmt(cells['gap_warm'])} | {fmt(cells['gap_dropcache'])} |")
md.append("\nFor Firecracker the command is `mftool fc-restore`, which starts Firecracker, makes the `/snapshot/load` "
          "call, and returns once it has answered. For Podman it is `podman container restore`, which also sets up "
          "the copy's network and port.\n")

# --- where the time goes ----------------------------------------------------------
md.append("## Where the time goes (caches warm)\n")
md.append("| Method | Build | Measure | Value |")
md.append("|---|---|---|---|")


def load_returned(r):
    t = ((r.get("fc_restore_clocks") or {}).get("loaded") or {}).get("mono_ns")
    t0 = probe(r, "t0_mono_ns")
    return (t - t0) / 1e6 if t and t0 else None


def rehash(rs):
    """The /verify re-hash time over the samples that answered /verify with the right checksum; "left_out" counts
    those that did not (a copy with no answer to /state or to /verify carries the timeout there, not a time)."""
    ok = [r for r in rs if r.get("verify_ok")]
    return (stats(field(ok, "verify_ms")) or {"n": 0}) | {"left_out": len(rs) - len(ok)}


for m, label in METHODS:
    for b in BUILDS:
        cold = sel(kind="start", method=COLD_OF[m], build=b, variant="warm")
        rest = sel(kind="restore", method=m, build=b, variant="warm")
        items = [("service's own load and hash of the data set at cold start", stats(field(cold, "service_load_ms"))),
                 ("start command returned (cold)", stats(field(cold, "cmd_exit_ms"))),
                 ("restore command returned", stats(field(rest, "cmd_exit_ms"))),
                 ("/verify (re-hash 200 MiB) after cold start", rehash(cold)),
                 ("/verify (re-hash 200 MiB) after restore", rehash(rest))]
        if m == "criu":
            items += [("podman restore total (podman's own figure)", stats(field(rest, "podman_restore_ms"))),
                      ("runtime restore, crun (podman's figure)", stats(field(rest, "runtime_restore_ms"))),
                      ("CRIU restore_time (CRIU's figure)", stats(field(rest, "criu_restore_ms")))]
        else:
            items += [("snapshot load API call (Firecracker's figure)", stats(field(rest, "snapshot_load_api_ms"))),
                      ("load call returned to fc-restore, from command start", stats([load_returned(r) for r in rest]))]
        for name, s in items:
            left_out = (s or {}).get("left_out")
            md.append(f"| {label} | {b} | {name} | {fmt(s if s and s['n'] else None, digits=1)}"
                      + (f"; {left_out} left out, with no right answer to /verify" if left_out else "") + " |")
md.append("")

# --- copies -------------------------------------------------------------------
copy_groups = [(m, label, b, md_) for m, label in METHODS for b in BUILDS
               for md_ in (FC_MODES if m == "microvm" else ("during",))]


def copies_of(m, b, md_):
    return [r for r in sel(kind="copy", method=m, build=b) if mode(r) == md_]


md.append("## Many copies of one snapshot\n")
md.append("Copies are restored one after another and all stay running. Times are from the restore command's start to "
          "the copy's first answer; a copy that gave none counts as *over the limit*. Probe *during*: the probe starts "
          "with the restore command (as for every other time here). Probe *pinned* (Firecracker only): as *during*, "
          "with a permanent neighbour entry for the guest's address set in the copy's network namespace before the "
          "restore, outside the timed interval like the rest of the network setup. Probe *plain* (Firecracker only): "
          "as *during*, with no diagnostic on any copy. Probe *after* (Firecracker only): the probe starts once the "
          "restore command has returned, so no request can reach the copy while it is being restored. The order of "
          "*during*, *pinned* and *plain* rotates from series to series; *after* comes last.\n")
md.append("*Without diagnostics*: the copies that were neither traced nor captured. In a Firecracker *during*, *pinned* "
          "or *after* series the odd-numbered copies are traced (the trace, Firecracker's metrics, thread times, CPU "
          "readings, fault counts and pressure figures, some of which act inside the timed interval) and copies 1, "
          f"{1 + config['pcap_every']}, {1 + 2 * config['pcap_every']}, ... are also captured; the even-numbered ones "
          "carry no diagnostic. The 1st copy of those series is traced and captured, which its cell says; the 10th "
          "and 50th are not. No copy of a *plain* series is traced or captured, so the *plain* rows are the "
          "Firecracker headline. Pinned copies whose pin did not hold are left out of the *pinned* rows and "
          "counted beside them.\n")
md.append("| Method | Build | Probe | Copies reached (per series) | All copies | Without diagnostics | 1st copy | 10th copy | "
          "50th copy |")
md.append("|---|---|---|---|---|---|---|---|---|")


def diag_mark(rs):
    """What a cell's copies carried, when any carried a diagnostic: " (traced, captured)" and the like."""
    kinds = [k for k, f in (("traced", "traced"), ("captured", "pcap")) if any(r.get(f) for r in rs)]
    return f" ({', '.join(kinds)})" if kinds else ""


for m, label, b, md_ in copy_groups:
    copies = copies_of(m, b, md_)
    every = [r for r in all_rows if r["kind"] == "copy" and r.get("method") == m and r.get("build") == b
             and mode(r) == md_]
    if not every:
        continue
    reached = sorted(max([r["copy"] for r in every if series_of(r) == s] or [0]) for s in {series_of(r) for r in every})
    note = pins_note(b) if md_ == "pinned" else ""
    if not copies:
        md.append(f"| {label} | {b} | {md_} | {', '.join(map(str, reached))} | {note} | {note} | {note} | {note} | "
                  f"{note} |")
        continue
    firsts = {k: [r for r in copies if r["copy"] == k] for k in (1, 10, 50)}
    cell = {k: stats([from_cmd(r) for r in rs]) for k, rs in firsts.items()}
    allc = stats([from_cmd(r) for r in copies])
    plainc = stats([from_cmd(r) for r in copies if plain(r)])
    summary["copies"][f"{m}/{b}/{md_}"] = {"reached": reached, "all": allc, "without_diagnostics": plainc,
                                           **{str(k): v for k, v in cell.items()}}
    md.append(f"| {label} | {b} | {md_} | {', '.join(map(str, reached))}{f' ({note})' if note else ''} | {fmt(allc)} | "
              f"{fmt(plainc)} | {fmt(cell[1])}{diag_mark(firsts[1])} | {fmt(cell[10])}{diag_mark(firsts[10])} | "
              f"{fmt(cell[50])}{diag_mark(firsts[50])} |")
# The headline for many copies: copies with no diagnostic on any copy of their series (Firecracker's plain
# series; CRIU's copies, which carry none).
headline = {}
for m, label in METHODS:
    for b in BUILDS:
        rs = copies_of(m, b, "plain" if m == "microvm" else "during")
        if rs:
            headline[f"{m}/{b}"] = {"probe": mode(rs[0]), "all": stats([from_cmd(r) for r in rs])} | share(rs)
summary["copies_headline"] = headline
if headline:
    md.append("\nHeadline, from the copies with no diagnostic in their series (Firecracker: the *plain* series): "
              + "; ".join(f"{label} {b}: {fmt(h['all'])}, slow {h['slow']} of {h['n']}" for m, label in METHODS
                          for b in BUILDS if (h := headline.get(f"{m}/{b}"))) + ".")
for r in sel(kind="limit"):
    md.append(f"\n- {r['method']} {r['build']} series {r['series']} ({mode(r)}): stopped at {r['copies_reached']} "
              f"copies: {r['reason']}.")
md.append("")

# --- slow copies --------------------------------------------------------------
md.append(f"## Slow restores (first answer {SLOW_MS:,} ms or more after the restore command started, or none)\n")
md.append(f"A restore or copy is slow when its first answer came {SLOW_MS:,} ms or more after its restore command "
          "started, or when it gave no answer to /state within the probe's limit. The share is taken over the restores "
          "without diagnostics; the traced share is beside it, since the diagnostics act inside the timed interval.\n")
md.append("| Method | Build | Kind | Probe | Without diagnostics | Slow | Share | Traced | Slow | Share | "
          "No answer (all) | Slow ones: range (all) | Not slow: range (all) |")
md.append("|---|---|---|---|---|---|---|---|---|---|---|---|---|")
slow_all = []


def share_cells(g):
    return f"{g['n']} | {g['slow']} | " + ("-" if g["share"] is None else f"{100 * g['share']:.1f}%")


for m, label in METHODS:
    for b in BUILDS:
        for kind in RESTORE_KINDS:
            for md_ in FC_MODES:
                # The untimed warm-up restore is not one of the timed restores of the first table.
                rs = [r for r in sel(kind=kind, method=m, build=b) if mode(r) == md_ and from_cmd(r) is not None
                      and r.get("variant") != "warmup"]
                if not rs:
                    continue
                slow = [r for r in rs if is_slow(r)]
                slow_all += slow
                g = {"without_diagnostics": share([r for r in rs if plain(r)]),
                     "traced": share([r for r in rs if r.get("traced")]),
                     "all": share(rs), "no_answer": sum(bool(r.get("no_state_answer")) for r in rs),
                     "slow_range": stats([from_cmd(r) for r in slow]),
                     "normal_range": stats([from_cmd(r) for r in rs if not is_slow(r)])}
                summary["slow"][f"{m}/{b}/{kind}/{md_}"] = g
                md.append(f"| {label} | {b} | {kind} | {md_} | {share_cells(g['without_diagnostics'])} | "
                          f"{share_cells(g['traced'])} | {g['no_answer']} | {fmt(g['slow_range'])} | "
                          f"{fmt(g['normal_range'])} |")
md.append("\n*restore*: the timed restores of the first table; *copy*: the copies of the series above; *write_copy*: the "
          f"copies of the write-load measurement below. The {SLOW_MS:,} ms line cuts a continuum of first answers; it "
          "is a convention, not a gap in the data.\n")

# The effect of the diagnostics: the same copies with none, beside the untraced and traced copies of the mixed series.
fc_copy = [r for r in sel(kind="copy", method="microvm") if from_cmd(r) is not None]
if any(mode(r) == "plain" for r in fc_copy):
    md.append("### Firecracker copies with and without diagnostics\n")
    md.append("(a) the copies of the *plain* series, where no copy carries a diagnostic; (b) the copies without "
              "diagnostics of the *during* series, whose neighbours were traced; (c) the traced copies of the *during* "
              "series. Each set's own copy numbers: (b) and (c) alternate within a series, (a) has every number.\n")
    md.append("| Build | Set | Copies | Slow | Share | First answer | First answer, slow set aside |")
    md.append("|---|---|---|---|---|---|---|")
    summary["diagnostics_effect"] = {}
    for b in BUILDS:
        sets = [("(a) plain series", [r for r in fc_copy if r["build"] == b and mode(r) == "plain"]),
                ("(b) during, without diagnostics", [r for r in fc_copy if r["build"] == b and mode(r) == "during"
                                                     and plain(r)]),
                ("(c) during, traced", [r for r in fc_copy if r["build"] == b and mode(r) == "during"
                                        and r.get("traced")])]
        for name, rs in sets:
            if not rs:
                continue
            g = share(rs) | {"first": stats([from_cmd(r) for r in rs]),
                             "first_not_slow": stats([from_cmd(r) for r in rs if not is_slow(r)])}
            summary["diagnostics_effect"][f"{b}/{name[:3]}"] = g
            md.append(f"| {b} | {name} | {share_cells(g)} | {fmt(g['first'])} | {fmt(g['first_not_slow'])} |")
    md.append("")
summary["slow_restores"] = [{k: r.get(k) for k in ("method", "build", "kind", "variant", "series", "run", "copy",
                                                  "cmd_exit_ms", "probe", "pcap", "probe_mode", "net_drops",
                                                  "neigh_before", "neigh_after_first_answer",
                                                  "arp_solicitations_after_first_answer", "no_state_answer")}
                            for r in slow_all]


def answered(r):
    """The answered request: its number and when it was sent, ms from the probe's start; "-" when none was."""
    n = probe(r, "answered_attempt")
    return "-" if n is None else f"{n}, {ms(probe(r, 'answered_sent_ms'), 1)}"


def drops(r, k="tap0_tx_dropped"):
    """A counter's rise from before the restore to just after the first answer (Firecracker only)."""
    return (r.get("net_drops") or {}).get(k)


if slow_all:
    md.append("Each slow restore, with what the probe saw: requests sent before the answer, and when the request "
              "that was answered had been sent (ms from probe start). For Firecracker, the rise from before the restore "
              "to just after the first answer of tap0's TX-dropped counter, of the drops of tap0's queueing discipline "
              "and of the ARP table's unresolved discards (kept for the whole VM), and the state of the namespace's "
              "neighbour entry for the guest and the ARP solicitations sent for it, both just after the first answer.\n")
    md.append("| Method | Build | Kind | Probe | Series | Copy | First answer from command start | Command returned | "
              "Requests sent | Answered request (number, sent at) | Refused | Timed out | Captured | "
              "tap0 TX dropped | tap0 qdisc drops | ARP unresolved discards | Neighbour entry after | "
              "ARP solicitations |")
    md.append("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|")
    for r in slow_all:
        md.append(f"| {r['method']} | {r['build']} | {r['kind']} | {mode(r)} | {series_of(r)} | {r['copy']} | "
                  f"{ms(from_cmd(r))} | {ms(r.get('cmd_exit_ms'), 1)} | {probe(r, 'attempts')} | "
                  f"{answered(r)} | {probe(r, 'refused')} | "
                  f"{probe(r, 'timed_out')} | {'yes' if r.get('pcap') else 'no'} | {num(drops(r))} | "
                  f"{num(drops(r, 'tap0_qdisc_drops'))} | {num(drops(r, 'arp_unresolved_discards'))} | "
                  f"{r.get('neigh_after_first_answer', '-') or 'none'} | "
                  f"{num(r.get('arp_solicitations_after_first_answer'))} |")
    md.append("")

# --- pinned neighbour entry -------------------------------------------------------
fc_copies = [r for r in sel(kind="copy", method="microvm") if from_cmd(r) is not None]
if any(p["copies"] for p in pins.values()):
    md.append("## Firecracker copies with the guest's neighbour entry pinned\n")
    md.append("The *during* and *pinned* series differ only in the permanent neighbour entry (see the copies table). "
              "*Chance*, given when no pinned copy was slow: the probability that all n pinned copies would have been "
              "fast if each were slow at the rate of the *during* copies of the same build in this run, (1 − rate)^n. "
              "*Without diagnostics*: the copies neither traced nor captured. *Resolution delay*: traced copies whose "
              "first solicitation after the flush was dropped and whose entry became valid about one retransmission "
              "interval later (see the address-resolution section), out of the traced copies whose delay could be "
              "told, with the number traced beside it; when fewer than half of the traced copies could be told, the "
              "cell says *not measured* with the counts. *Pin lost*: pinned copies whose entry was no longer "
              "permanent just after the first answer; they are left out of every other column. A build with fewer "
              "than half of its pins held is *not measured* in pinned mode.\n")
    md.append("| Build | Probe | Copies | Slow | Share | First answer, all copies | First answer, slow set aside | "
              "First answer without diagnostics, slow set aside | Resolution delay (traced) | Pin lost | Chance |")
    md.append("|---|---|---|---|---|---|---|---|---|---|---|")
    summary["pinned"] = {}
    for b in BUILDS + ["both"]:
        arm = {}
        for md_ in ("during", "pinned"):
            rs = [r for r in fc_copies if mode(r) == md_ and (b == "both" or r["build"] == b)]
            slow = [r for r in rs if is_slow(r)]
            arm[md_] = {"n": len(rs), "slow": len(slow), "share": len(slow) / len(rs) if rs else None,
                        "all": stats([from_cmd(r) for r in rs]),
                        "not_slow": stats([from_cmd(r) for r in rs if not is_slow(r)]),
                        "not_slow_without_diagnostics": stats([from_cmd(r) for r in rs if not is_slow(r) and plain(r)]),
                        "resolution_delayed": sum(1 for r in rs if resolution_delayed(r)),
                        "told": sum(1 for r in rs if resolution_delayed(r) is not None),
                        "traced": sum(1 for r in rs if r.get("traced")),
                        "pin_lost": sum(is_pinned(r) and r.get("pin_held") is False and (b == "both" or r["build"] == b)
                                        for r in all_rows)}
        p, q = arm["during"]["share"], arm["pinned"]
        chance = None
        if p and q["n"] and q["slow"] == 0:
            chance = (1 - p) ** q["n"]
        arm["chance_of_no_slow_pinned_copy_at_the_during_rate"] = chance
        summary["pinned"][b] = arm
        for md_ in ("during", "pinned"):
            a = arm[md_]
            unmeasured = md_ == "pinned" and pins_note(b).startswith("not measured")
            if unmeasured:
                note = pins_note(b)
                md.append(f"| {b} | {md_} | {note} | {note} | {note} | {note} | {note} | {note} | {note} | "
                          f"{a['pin_lost']} | - |")
                continue
            if not a["n"]:
                continue
            ch = "" if md_ == "during" else (
                f"{chance:.2g}" if chance is not None else
                ("during series had no slow copy" if not p else f"{q['slow']} slow pinned copies"))
            delay = (f"{a['resolution_delayed']} of {a['told']} ({a['traced']} traced)" if 2 * a["told"] >= a["traced"]
                     else f"not measured ({a['told']} of {a['traced']} traced copies readable)")
            md.append(f"| {b} | {md_} | {a['n']} | {a['slow']} | {100 * a['share']:.1f}% | {fmt(a['all'])} | "
                      f"{fmt(a['not_slow'])} | {fmt(a['not_slow_without_diagnostics'])} | "
                      f"{delay} | {a['pin_lost'] if md_ == 'pinned' else '-'} | {ch} |")

    md.append("")
    md.append("Slow copies against drops, every Firecracker copy and restore (not only the captured ones): *drop* "
              "means tap0's TX-dropped counter rose between just before the restore and just after the first answer. "
              "The last columns count copies in which the drops of tap0's queueing discipline or the ARP table's "
              "unresolved discards rose, the neighbour entry's states just after the first answer, and how many copies "
              "had sent how many ARP solicitations for the guest's address by then (*solicitations: copies*; none for "
              "a pinned entry).\n")
    md.append("| Build | Kind | Probe | Slow, drop | Slow, no drop | Not slow, drop | Not slow, no drop | "
              "qdisc drops rose (slow / not slow) | ARP unresolved discards rose (slow / not slow) | "
              "Neighbour entry after the first answer | ARP solicitations, slow copies | "
              "ARP solicitations, not slow |")
    md.append("|---|---|---|---|---|---|---|---|---|---|---|---|")
    summary["drops_vs_slow"] = {}
    fc_all = [r for r in rows if r["kind"] in RESTORE_KINDS and r.get("method") == "microvm"
              and from_cmd(r) is not None and r.get("net_drops")]
    for b in BUILDS:
        for kind_label, kinds in (("copy", ("copy",)), ("restore, write_copy", ("restore", "write_copy"))):
            for md_ in FC_MODES:
                rs = [r for r in fc_all if r["build"] == b and r["kind"] in kinds and mode(r) == md_]
                if not rs:
                    continue
                cnt = lambda slow, dropped: sum(is_slow(r) == slow and ((drops(r) or 0) > 0) == dropped for r in rs)
                rose = lambda k, slow: sum(is_slow(r) == slow and (drops(r, k) or 0) > 0 for r in rs)
                states, sol = {}, {True: {}, False: {}}
                for r in rs:
                    s_ = r.get("neigh_after_first_answer") or "none"
                    states[s_] = states.get(s_, 0) + 1
                    n_ = r.get("arp_solicitations_after_first_answer")
                    n_ = "none" if n_ is None else str(n_)
                    sol[is_slow(r)][n_] = sol[is_slow(r)].get(n_, 0) + 1
                g = {"slow_drop": cnt(True, True), "slow_no_drop": cnt(True, False),
                     "fast_drop": cnt(False, True), "fast_no_drop": cnt(False, False),
                     "qdisc_rose": [rose("tap0_qdisc_drops", True), rose("tap0_qdisc_drops", False)],
                     "arp_discards_rose": [rose("arp_unresolved_discards", True), rose("arp_unresolved_discards", False)],
                     "neigh_after": states, "arp_solicitations_slow": sol[True],
                     "arp_solicitations_not_slow": sol[False]}
                dist = lambda d: ", ".join(f"{k}: {v}" for k, v in sorted(d.items())) or "-"
                summary["drops_vs_slow"][f"{b}/{kind_label}/{md_}"] = g
                md.append(f"| {b} | {kind_label} | {md_} | {g['slow_drop']} | {g['slow_no_drop']} | {g['fast_drop']} | "
                          f"{g['fast_no_drop']} | {g['qdisc_rose'][0]} / {g['qdisc_rose'][1]} | "
                          f"{g['arp_discards_rose'][0]} / {g['arp_discards_rose'][1]} | "
                          f"{dist(states)} | {dist(sol[True])} | {dist(sol[False])} |")
    md.append("")

# --- address-resolution trace ----------------------------------------------------
trace_md, summary["neigh_trace"] = neigh_trace.report(rows, SLOW_MS)
md.extend(trace_md)

# --- copies alive -------------------------------------------------------------
def band_cell(s):
    if not s:
        return "-"
    return f"{num(s['median'])} / {ms(s['max'])} ({s['slow']} of {s['n']})"


md.append("## Time to first answer against the number of copies alive\n")
md.append("Copy k of a series is restored while copies 1 to k-1 are still running, so the copy number is the number "
          "of copies alive. Per band of ten copy numbers, over all series of a build and probe mode, copies without "
          "diagnostics only (for Firecracker the even-numbered ones, and every copy of a *plain* series): median / "
          f"longest time to first answer, and (how many took {SLOW_MS:,} ms or more or gave no answer, of how many). "
          "Slow copies and copies with no answer are included. The last column gives the same count over the traced "
          f"copies of all bands. The VM has {config.get('vm_cpus', 'an unrecorded number of')} CPUs; each Firecracker "
          "copy has one vCPU.\n")
groups_seen = sorted({(r["copy"] - 1) // 10 for r in sel(kind="copy")})
band_rows = []
for m, label, b, md_ in copy_groups:
    every = [r for r in copies_of(m, b, md_) if from_cmd(r) is not None]
    copies = [r for r in every if plain(r)]
    if not copies:
        continue
    cells = {}
    for g in groups_seen:
        band = [from_cmd(r) for r in copies if (r["copy"] - 1) // 10 == g]
        s = stats(band)
        cells[g] = s and dict(s, slow=sum(v >= SLOW_MS for v in band))
    traced = share([r for r in every if r.get("traced")])
    summary["copies_alive"][f"{m}/{b}/{md_}"] = {f"{10 * g + 1}-{10 * g + 10}": s for g, s in cells.items()} | {
        "traced": traced}
    band_rows.append(f"| {label} | {b} | {md_} | " + " | ".join(band_cell(cells[g]) for g in groups_seen)
                     + (f" | {traced['slow']} of {traced['n']} |" if traced["n"] else " | - |"))
if band_rows:
    md.append("| Method | Build | Probe | " + " | ".join(f"copies {10 * g + 1}-{10 * g + 10}" for g in groups_seen)
              + " | Traced copies: slow |")
    md.append("|---|---|---|" + "---|" * (len(groups_seen) + 1))
    md.extend(band_rows)
else:
    md.append("No copy in this run went without diagnostics (a hunt traces every copy).")

md.append("")

# --- probe --------------------------------------------------------------------
md.append("## The probe\n")
md.append("The probe sends `GET /state` every 2 ms with no limit on how many requests are in flight, until one is "
          "answered with 200. Per restore and copy: requests sent, the most in flight at once, and how many requests "
          "were refused or timed out before the answer.\n")
md.append("| Method | Build | Probe | Requests sent | Most in flight | Refused | Timed out (5 s) |")
md.append("|---|---|---|---|---|---|---|")
for m, label in METHODS:
    for b in BUILDS:
        for md_ in FC_MODES:
            rs = [r for r in rows if r["kind"] in RESTORE_KINDS and r.get("method") == m and r.get("build") == b
                  and mode(r) == md_ and r.get("probe")]
            if not rs:
                continue
            g = {k: stats([probe(r, k) for r in rs]) for k in ("attempts", "max_inflight", "refused", "timed_out")}
            summary["probe"][f"{m}/{b}/{md_}"] = g
            md.append(f"| {label} | {b} | {md_} | {fmt(g['attempts'], '')} | {fmt(g['max_inflight'], '')} | "
                      f"{fmt(g['refused'], '')} | {fmt(g['timed_out'], '')} |")
moved = [r for r in all_rows if r.get("probe") and abs(probe(r, "clock_offset_change_ms") or 0) >= 1]
neg = [r for r in all_rows if r.get("durations_ok") is False]
summary["clock"] = {"samples_where_wall_clock_moved_1ms_or_more": len(moved), "samples_with_negative_duration": len(neg)}
md.append(f"\nSamples in which the VM's wall clock moved by 1 ms or more against its monotonic clock while the probe "
          f"ran: {len(moved)}. Samples with a negative duration: {len(neg)}.\n")

# --- packet captures ------------------------------------------------------------
caps = sel(kind="pcap")
cap_first = lambda c: NO_ANSWER if c.get("first_response_ms") is None else c["first_response_ms"]
if caps:
    md.append("## Packet captures of Firecracker copies\n")
    md.append(f"`tcpdump -i any` ran in the copy's network namespace for copies 1, {1 + config['pcap_every']}, "
              f"{1 + 2 * config['pcap_every']}, ... of every Firecracker series, from before the restore command "
              "started until the first answer. veth0 carries the probe's packets in; tap0 carries them to the guest "
              "and the guest's packets back. Times are ms; *after load* counts from the moment the `/snapshot/load` "
              "call returned. A capture is used only when the wall clock did not move against the monotonic clock "
              "while it ran (packet times are wall clock).\n")
    md.append("| Build | Probe | Captures (used) | of which slow | Load call returned (from command start) | "
              "First packet from the guest, after load | First ARP reply, after load | First SYN-ACK, after load | "
              "First HTTP data, after load | Connections whose SYN was sent again on veth0 | SYN-ACKs sent again by the guest | "
              "ARP requests to the guest |")
    md.append("|---|---|---|---|---|---|---|---|---|---|---|---|")
    for b in BUILDS:
        for md_ in FC_MODES:
            cs = [c for c in caps if c["build"] == b and c["probe_mode"] == md_]
            if not cs:
                continue
            used = [c for c in cs if c.get("clock_ok")]
            norm = [c for c in used if cap_first(c) < SLOW_MS]
            al = lambda c, k: (c.get("after_load_returned_ms") or {}).get(k)
            g = {"captures": len(cs), "used": len(used),
                 "slow": sum(cap_first(c) >= SLOW_MS for c in used),
                 "load_returned_ms": stats([c.get("load_returned_ms") for c in norm]),
                 "first_from_guest_after_load": stats([al(c, "first_packet_from_guest") for c in norm]),
                 "first_arp_reply_after_load": stats([al(c, "first_arp_reply") for c in norm]),
                 "first_synack_after_load": stats([al(c, "first_synack") for c in norm]),
                 "first_http_after_load": stats([al(c, "first_http_data") for c in norm]),
                 "syn_retransmitted_connections_total": sum(c["syn_in"]["retransmitted_connections"] for c in used),
                 "synack_retransmitted_total": sum(c["synack_from_guest"]["packets"] - c["synack_from_guest"]["connections"]
                                                   for c in used),
                 "arp_requests_to_guest": stats([c.get("arp_requests_to_guest") for c in used])}
            summary["pcap"][f"{b}/{md_}"] = g
            md.append(f"| {b} | {md_} | {g['captures']} ({g['used']}) | {g['slow']} | {fmt(g['load_returned_ms'], digits=1)} | "
                      f"{fmt(g['first_from_guest_after_load'], digits=1)} | {fmt(g['first_arp_reply_after_load'], digits=1)} | "
                      f"{fmt(g['first_synack_after_load'], digits=1)} | {fmt(g['first_http_after_load'], digits=1)} | "
                      f"{g['syn_retransmitted_connections_total']} | {g['synack_retransmitted_total']} | "
                      f"{fmt(g['arp_requests_to_guest'], '')} |")
    md.append("\nThe *after load* columns are taken over the captures of copies that were not slow; the last three "
              "columns over all used captures.\n")
    slow_caps = [c for c in caps if c.get("clock_ok") and cap_first(c) >= SLOW_MS]
    summary["pcap_slow"] = slow_caps
    if slow_caps:
        md.append("Captured slow copies (times from command start):\n")
        md.append("| Build | Probe | Series | Copy | First answer | Load returned | ARP requests to the guest | "
                  "ARP replies | Answered connection: SYNs in on veth0 | its SYNs out on tap0 | its SYN-ACKs |")
        md.append("|---|---|---|---|---|---|---|---|---|---|---|")
        j = lambda v: ", ".join(f"{x:,.1f}" for x in v) if v else "none"
        for c in slow_caps:
            ac = c.get("answered_connection") or {}
            md.append(f"| {c['build']} | {c['probe_mode']} | {c['series']} | {c['copy']} | {ms(cap_first(c))} | "
                      f"{num(c.get('load_returned_ms'), 1)} | {j(c.get('arp_requests_to_guest_ms'))} | "
                      f"{j(c.get('arp_replies_from_guest_ms'))} | {j(ac.get('syn_in_ms'))} | "
                      f"{j(ac.get('syn_to_guest_ms'))} | {j(ac.get('synack_ms'))} |")
        md.append("")
    kept = sorted(p.name for p in (out / "pcap").glob("*.pcap")) if (out / "pcap").exists() else []
    md.append(f"Raw captures kept (copies of 1,000 ms or more, and failed copies): {', '.join(kept) if kept else 'none'}.\n")

# --- memory -------------------------------------------------------------------
mb = lambda kb: kb / 1024
md.append("## Memory\n")
md.append("Proportional set size (PSS) of the processes holding the copies, summed over all copies: a page shared by k "
          "processes counts 1/k to each, so the sum is the memory the copies use together. "
          "For Podman the process is the service; conmon is listed separately. For Firecracker it is the "
          "`firecracker` process, whose guest memory is the snapshot's memory file mapped privately. Sampled after "
          "every copy has answered `/state` and `/verify` (reads only). *Anonymous PSS* is the PSS of anonymous "
          "pages; *private* is the pages mapped by that process alone (clean and dirty).\n")
md.append("| Method | Build | Copies | PSS total | PSS per copy | Anonymous PSS per copy | Private per copy | "
          "Shared file pages (PSS), total | conmon PSS total | MemAvailable drop |")
md.append("|---|---|---|---|---|---|---|---|---|---|")


def mem_row(rs, n):
    return {"pss_total_mb": stats([mb(r["pss_kb"]) for r in rs]),
            "pss_per_copy_mb": stats([mb(r["pss_kb"]) / n for r in rs]),
            "anon_pss_per_copy_mb": stats([mb(r["pss_anon_kb"]) / n for r in rs]),
            "private_per_copy_mb": stats([mb(r["private_kb"]) / n for r in rs]),
            "private_dirty_per_copy_mb": stats([mb(r["private_dirty_kb"]) / n for r in rs]),
            "file_total_mb": stats([mb(r["pss_file_kb"]) for r in rs]),
            "overhead_total_mb": stats([mb(r["overhead_pss_kb"]) for r in rs]),
            "memavailable_drop_mb": stats([mb(r["memavailable_drop_kb"]) for r in rs])}


for m, label in METHODS:
    for b in BUILDS:
        cold = sel(kind="memory", method=COLD_OF[m], build=b, variant="cold")
        groups = [("1 (cold start)", 1, cold)]
        mem = sel(kind="memory", method=m, build=b, variant="copies")
        for n in sorted({r["copies"] for r in mem}):
            groups.append((str(n), n, [r for r in mem if r["copies"] == n]))
        summary["memory"][f"{m}/{b}"] = {}
        for name, n, rs in groups:
            if not rs:
                continue
            g = mem_row(rs, n)
            if name.endswith("(cold start)"):
                g["memavailable_drop_mb"] = None
            summary["memory"][f"{m}/{b}"][name] = g
            md.append(f"| {label} | {b} | {name} | {fmt(g['pss_total_mb'], 'MiB')} | {fmt(g['pss_per_copy_mb'], 'MiB', 1)} | "
                      f"{fmt(g['anon_pss_per_copy_mb'], 'MiB', 1)} | {fmt(g['private_per_copy_mb'], 'MiB', 1)} | "
                      f"{fmt(g['file_total_mb'], 'MiB')} | {fmt(g['overhead_total_mb'], 'MiB')} | "
                      f"{fmt(g['memavailable_drop_mb'], 'MiB')} |")
md.append("\nThe cold-start row of the Podman + CRIU method is one `podman run` container (method 1).\n")

md.append("### At equal copy counts, and what each further copy adds\n")
md.append("PSS of the copies at copy counts both methods reached in the same series design, and the PSS each further "
          "copy adds: (PSS at the series' largest sampled count − PSS at 1 copy) / (count − 1), per series. "
          "Shared pages already held by the first copy are not counted again, so this does not depend on the "
          "number of copies.\n")
md.append("| Build | Copies | Podman + CRIU PSS total | Firecracker PSS total | CRIU / Firecracker |")
md.append("|---|---|---|---|---|")
for b in BUILDS:
    counts = {m: {r["copies"] for r in sel(kind="memory", method=m, build=b, variant="copies")} for m, _ in METHODS}
    for n in sorted(counts["criu"] & counts["microvm"]):
        c = stats([mb(r["pss_kb"]) for r in sel(kind="memory", method="criu", build=b, variant="copies", copies=n)])
        f = stats([mb(r["pss_kb"]) for r in sel(kind="memory", method="microvm", build=b, variant="copies", copies=n)])
        ratio = c["median"] / f["median"] if c and f else None
        summary["memory_equal_counts"][f"{b}/{n}"] = {"criu_pss_mb": c, "microvm_pss_mb": f, "ratio_of_medians": ratio}
        md.append(f"| {b} | {n} | {fmt(c, 'MiB')} | {fmt(f, 'MiB')} | {ratio:.2f} |")
md.append("")
md.append("| Method | Build | PSS added per further copy | Largest count sampled per series |")
md.append("|---|---|---|---|")
for m, label in METHODS:
    for b in BUILDS:
        mem = sel(kind="memory", method=m, build=b, variant="copies")
        slopes, tops = [], []
        for s in sorted({r["series"] for r in mem}):
            rs = {r["copies"]: r for r in mem if r["series"] == s}
            top = max(rs)
            if 1 in rs and top > 1:
                slopes.append(mb(rs[top]["pss_kb"] - rs[1]["pss_kb"]) / (top - 1))
                tops.append(top)
        g = stats(slopes)
        summary["memory"][f"{m}/{b}"]["pss_added_per_further_copy_mb"] = g
        md.append(f"| {label} | {b} | {fmt(g, 'MiB', 1)} | {', '.join(map(str, tops)) or 'none'} |")
md.append("")

# --- write load -----------------------------------------------------------------
wl = [r for r in sel(kind="memory") if r["variant"] in ("before_write", "after_write")]
if wl:
    dirty = config["dirty_mib"]
    md.append("## Memory after writes\n")
    md.append(f"Copies restored as in the series, then each copy is asked to write {dirty} MiB of new memory "
              f"(`POST /dirty?mib={dirty}`: the service allocates it and writes one byte in every 4 KiB page). "
              "Memory is sampled before and after; *by the writes* is after − before, per copy. Kernel memory: the "
              "rise since before the copies were restored of the kernel's page tables (PageTables, SecPageTables, "
              "which holds KVM's stage-2 tables of each guest), kernel stacks and unreclaimable slab, per copy. "
              "PSS does not include it.\n")
    md.append("| Method | Build | Copies | PSS total before → after | PSS added per copy by the writes | "
              "Private dirty added per copy by the writes | MemAvailable fall per copy by the writes | "
              "Kernel memory per copy, after |")
    md.append("|---|---|---|---|---|---|---|---|")
    KERNEL = ("PageTables", "SecPageTables", "KernelStack", "SUnreclaim")
    for m, label in METHODS:
        for b in BUILDS:
            for n in sorted({r["copies"] for r in wl if r["method"] == m and r["build"] == b}):
                pairs = []
                for s in sorted({r["series"] for r in wl if r["method"] == m and r["build"] == b and r["copies"] == n}):
                    bf = [r for r in wl if (r["method"], r["build"], r["copies"], r["series"], r["variant"]) ==
                          (m, b, n, s, "before_write")]
                    af = [r for r in wl if (r["method"], r["build"], r["copies"], r["series"], r["variant"]) ==
                          (m, b, n, s, "after_write")]
                    if bf and af:
                        pairs.append((bf[0], af[0]))
                if not pairs:
                    continue
                g = {"pss_before_mb": stats([mb(x["pss_kb"]) for x, _ in pairs]),
                     "pss_after_mb": stats([mb(y["pss_kb"]) for _, y in pairs]),
                     "pss_added_per_copy_mb": stats([mb(y["pss_kb"] - x["pss_kb"]) / n for x, y in pairs]),
                     "private_dirty_added_per_copy_mb": stats([mb(y["private_dirty_kb"] - x["private_dirty_kb"]) / n
                                                               for x, y in pairs]),
                     "memavailable_fall_per_copy_mb": stats([mb(x["memavailable_kb"] - y["memavailable_kb"]) / n
                                                             for x, y in pairs]),
                     "kernel_per_copy_after_mb": stats([mb(sum(y["meminfo_change_kb"].get(k, 0) for k in KERNEL)) / n
                                                        for _, y in pairs])}
                summary["write_load"][f"{m}/{b}/{n}"] = g
                md.append(f"| {label} | {b} | {n} | {fmt(g['pss_before_mb'], 'MiB')} → {fmt(g['pss_after_mb'], 'MiB')} | "
                          f"{fmt(g['pss_added_per_copy_mb'], 'MiB', 1)} | {fmt(g['private_dirty_added_per_copy_mb'], 'MiB', 1)} | "
                          f"{fmt(g['memavailable_fall_per_copy_mb'], 'MiB', 1)} | {fmt(g['kernel_per_copy_after_mb'], 'MiB', 2)} |")
    md.append("\nMemAvailable counts page cache as available, so it does not fall when pages of a Firecracker "
              "memory file (page cache) become mapped by a copy; it does fall when a copy writes and its pages "
              "become anonymous.\n")

# --- snapshots ----------------------------------------------------------------
md.append("## Snapshot on disk\n")
md.append("| Method | Build | Files | Apparent size | Allocated on disk | Time to create |")
md.append("|---|---|---|---|---|---|")
for m, label in METHODS:
    for b in BUILDS:
        rs = sel(kind="snapshot", method=m, build=b)
        if not rs:
            continue
        g = {"create_ms": stats(field(rs, "create_ms")),
             "apparent_mb": stats([r["apparent_bytes"] / 2**20 for r in rs]),
             "allocated_mb": stats([r["allocated_bytes"] / 2**20 for r in rs])}
        summary["snapshots"][f"{m}/{b}"] = g
        md.append(f"| {label} | {b} | {', '.join(rs[0]['files'])} | {fmt(g['apparent_mb'], 'MiB', 1)} | "
                  f"{fmt(g['allocated_mb'], 'MiB', 1)} | {fmt(g['create_ms'])} |")
md.append("")
for r in sel(kind="snapshot", method="criu"):
    socks = r.get("source_tcp_sockets_at_checkpoint")
    if socks is None:
        continue
    by_state = {}
    for line in socks:
        st = line.split()[0]
        by_state[st] = by_state.get(st, 0) + 1
    md.append(f"- CRIU {r['build']} snapshot {r['rep']}: checkpoint taken without `--tcp-established`; TCP sockets in "
              f"the source's network namespace just before it: "
              + ", ".join(f"{n} {s}" for s, n in sorted(by_state.items())) + ".")
md.append("")

# --- state ----------------------------------------------------------------------
md.append("## State kept\n")
vt = config.get("verify_timeout_s")
md.append(f"Before each snapshot the source's counter was advanced to {config['counter_target']}. A restored copy keeps "
          "its state when its first response has that counter, the source's instance id and the data set's SHA-256, "
          "the restore command exited 0, and its later /verify re-hash of the 200 MiB it holds matches. A copy that "
          f"gave no answer to /state within the probe's limit, or kept its state and then gave no answer to /verify "
          f"within {vt} s, is a failed copy: counted here and in the run's totals, kept in every table, and asked "
          "once more before it is removed. Cold starts are checked the same way with counter 0. Independence: one "
          "copy that is not a failed copy is advanced by one, and two others (the next one and the last one that are "
          "not failed copies) must still return the snapshot's counter.\n")
md.append("| Method | Build | Restores and copies keeping state | No answer to /state | Right state, no answer to /verify | "
          "Cold starts passing | Copies independent (series passing) |")
md.append("|---|---|---|---|---|---|---|")
for m, label in METHODS:
    for b in BUILDS:
        rs = [r for r in all_rows if r["kind"] in RESTORE_KINDS and r["method"] == m and r["build"] == b]
        cs = sel(kind="start", method=COLD_OF[m], build=b)
        ind = sel(kind="independence", method=m, build=b)
        st = {"restored_ok": sum(r["state_ok"] for r in rs), "restored": len(rs),
              "no_state_answer": sum(bool(r.get("no_state_answer")) for r in rs),
              "wedged": sum(bool(r.get("wedged")) for r in rs),
              "cold_ok": sum(r["state_ok"] for r in cs), "cold": len(cs),
              "independent_ok": sum(r["ok"] for r in ind), "independent": len(ind)}
        summary["state"][f"{m}/{b}"] = st
        md.append(f"| {label} | {b} | {st['restored_ok']} of {st['restored']} | {st['no_state_answer']} | "
                  f"{st['wedged']} | {st['cold_ok']} of {st['cold']} | {st['independent_ok']} of {st['independent']} |")
md.append("")


def asked_key(r):
    return r.get("method"), *neigh_trace.copy_key(r)


failed = [r for r in all_rows if r.get("failed_copy")]
asked = {asked_key(a["of"]): a for a in all_rows if a.get("kind") == "second_ask"}
consoles = neigh_trace.console_index(all_rows)
summary["failed_copies"] = [r | {"second_ask": asked.get(asked_key(r))} for r in failed]
if failed:
    md.append("### Failed copies\n")
    md.append("Every failed copy, the comparison trials' included; none is dropped from the timings. *Asked again*: "
              f"once more, just before the copy was removed, /state and then /verify, each with {vt} s to answer "
              "(*answered* / *correct*). For a Firecracker copy, the guest kernel's stall lines from its console (soft "
              "lockups, RCU stalls, hung tasks): *none* when the console holds none.\n")
    md.append("| Method | Build | Kind | Probe | Series | Copy | No answer to | First response | Restore command returned | "
              "Asked again: /state | Asked again: /verify | Guest stall lines |")
    md.append("|---|---|---|---|---|---|---|---|---|---|---|---|")
    yn = lambda a, k: "-" if a is None else ("yes" if a.get(k) else "no")
    for r in failed:
        a = asked.get(asked_key(r))
        lines = neigh_trace.stall_lines(consoles, r) if r["method"] == "microvm" else None
        md.append(f"| {r['method']} | {r['build']} | {r['kind']} | {mode(r)} | {series_of(r)} | {r['copy']} | "
                  f"{'/state' if r.get('no_state_answer') else '/verify'} | {ms(first_response(r))} | "
                  f"{ms(r.get('cmd_exit_ms'))} | {yn(a, 'state_answered')}, {yn(a, 'state_correct')} | "
                  f"{yn(a, 'verify_answered')}, {yn(a, 'verify_ok')} | {neigh_trace.stall_text(lines)} |")
    answered = sum(bool(a.get("state_answered") and a.get("verify_answered")) for a in asked.values())
    md.append(f"\nAsked again: {len(asked)} of {len(failed)} failed copies; {answered} answered both.\n")

# --- wedge comparison -------------------------------------------------------------
trials = sel(kind="wedge_trial")
if trials:
    # conntrack -E -o timestamp lines, for example
    # "[1795497192.101932]\t    [NEW] tcp      6 120 SYN_SENT src=127.0.0.1 dst=127.0.0.1 sport=43680 dport=18090 [UNREPLIED] src=..."
    EV = re.compile(r"^\[(\d+\.\d+)\]\s+\[(\w+)\]\s+tcp\s+6\s+(?:\d+\s+)?(?:([A-Z_]+)\s+)?"
                    r"src=(\S+) dst=(\S+) sport=(\d+) dport=(\d+)")
    events, backward, last_ts = [], 0, None
    ct_path = out / "conntrack-events.txt"
    if ct_path.exists():
        for line in ct_path.read_text(errors="replace").splitlines():
            m_ = EV.match(line)
            if not m_:
                continue
            ts = int(m_.group(1).replace(".", "")) * 1000  # µs -> ns (six decimals)
            if last_ts is not None and ts < last_ts:
                backward += 1
            last_ts = ts
            events.append({"ts": ts, "ev": m_.group(2), "state": m_.group(3),
                           "key": (m_.group(4), m_.group(5), m_.group(6), m_.group(7)),
                           "unreplied": "[UNREPLIED]" in line, "line": line})
    # One record per connection-tracking entry: created, destroyed, state when
    # destroyed. A client port can be used again later, so entries are matched
    # NEW to the next DESTROY of the same tuple.
    entries, live = [], {}
    for e in events:
        if e["ev"] == "NEW":
            live[e["key"]] = {"key": e["key"], "new": e["ts"], "destroy": None}
            entries.append(live[e["key"]])
        elif e["ev"] == "DESTROY" and e["key"] in live:
            live.pop(e["key"]).update(destroy=e["ts"], state=e["state"], unreplied=e["unreplied"])
    port = str(18090)
    by_start = sorted(trials, key=lambda r: r["trial_clocks"]["start"]["wall_ns"])

    def trial_entries(r):
        """Entries to the trial's port created between this trial's start and the next trial's start."""
        i = by_start.index(r)
        lo = r["trial_clocks"]["start"]["wall_ns"]
        hi = by_start[i + 1]["trial_clocks"]["start"]["wall_ns"] if i + 1 < len(by_start) else float("inf")
        return [x for x in entries if x["key"][3] == port and lo <= x["new"] < hi]

    def window(r):
        t0, ce = probe(r, "t0_wall_ns"), r.get("cmd_exit_ms")
        return (t0, t0 + ce * 1e6) if t0 and ce is not None else None

    md.append("## Probing during the restore against probing after it\n")
    md.append("One CRIU copy at a time is restored from the checkpoint, checked as above, and removed. *During*: the "
              "probe starts with `podman container restore` (as in every other table). *After*: the restore command "
              "runs to completion first and the probe starts when it has returned. Modes alternate trial by trial. "
              "`conntrack -E` recorded every connection-tracking event of this phase (`conntrack-events.txt`, wall "
              "clock). Each entry to the copy's published port is assigned to the trial in which it was created. "
              "*Restore window*: from the restore command's start to its return. *Refused*: unanswered entries "
              "removed less than 1 ms after they were created (a connection attempt refused by the kernel). Any other "
              "entry removed inside the restore window is counted as *removed by something else*. *Left unanswered*: "
              "entries that were never answered and lived 1 s or longer. Trials in which the wall clock moved by "
              "1 ms or more against the monotonic clock are left out of the conntrack columns.\n")
    md.append("| Build | Mode | Trials (clock steady) | Kept state | Wedged | First response (from probe start) | "
              "Restore command | Refused entries in the restore window | Lifetime of refused entries (median, 99th "
              "percentile, max) | Entries removed by something else in the restore window | Left unanswered (total, "
              "trials) | Their lifetime | Listen-queue overflows after the first answer |")
    md.append("|---|---|---|---|---|---|---|---|---|---|---|---|---|")
    summary["wedge_comparison"] = {"conntrack_timestamps_went_backwards": backward}
    for b in BUILDS:
        for mode_ in ("during", "after"):
            rs = sel(kind="wedge_trial", build=b, variant=mode_)
            if not rs:
                continue
            steady = [r for r in rs if r.get("clock_ok")]
            refused_in, refused_life, other_in, left, left_trials, left_life = 0, [], [], 0, 0, []
            for r in steady:
                w = window(r)
                n_left = 0
                for x in trial_entries(r):
                    if x["destroy"] is None:
                        continue
                    life = x["destroy"] - x["new"]
                    if x.get("unreplied") and life < 1e6:
                        refused_life.append(life / 1e3)
                        refused_in += bool(w and w[0] <= x["destroy"] <= w[1])
                    elif w and w[0] <= x["destroy"] <= w[1]:
                        other_in.append({"trial": r["run"], "state": x.get("state"), "lifetime_us": life / 1e3})
                    if x.get("unreplied") and life >= 1e9:
                        n_left += 1
                        left_life.append(life / 1e6)
                left += n_left
                left_trials += n_left > 0
            lc = [r.get("listen_counters_after_first_response") or {} for r in rs]
            g = {"trials": len(rs), "clock_steady": len(steady), "kept_state": sum(r["state_ok"] for r in rs),
                 "wedged": sum(bool(r.get("wedged")) for r in rs),
                 "first_response_ms": stats(field(rs, "first_response_ms")),
                 "restore_cmd_ms": stats(field(rs, "cmd_exit_ms")),
                 "refused_in_window": refused_in,
                 "refused_lifetime_us": {"median": statistics.median(refused_life) if refused_life else None,
                                         "p99": pct(refused_life, 0.99), "max": max(refused_life, default=None),
                                         "n": len(refused_life)},
                 "removed_by_something_else_in_window": other_in,
                 "left_unanswered": left, "trials_with_left_unanswered": left_trials,
                 "left_unanswered_lifetime_ms": stats(left_life),
                 "listen_overflows": stats([x.get("TcpExtListenOverflows") for x in lc]),
                 "listen_drops": stats([x.get("TcpExtListenDrops") for x in lc])}
            summary["wedge_comparison"][f"{b}/{mode_}"] = g
            rl = g["refused_lifetime_us"]
            rl_s = (f"{rl['median']:.0f}, {rl['p99']:.0f}, {rl['max']:.0f} µs (n={rl['n']})" if rl["n"] else "none")
            md.append(f"| {b} | {mode_} | {g['trials']} ({g['clock_steady']}) | {g['kept_state']} | {g['wedged']} | "
                      f"{fmt(g['first_response_ms'])} | {fmt(g['restore_cmd_ms'])} | {refused_in} | {rl_s} | "
                      f"{len(other_in)} | {left}, {left_trials} of {len(steady)} | {fmt(g['left_unanswered_lifetime_ms'])} | "
                      f"{fmt(g['listen_overflows'], '')} |")
    md.append(f"\nconntrack timestamps went backwards {backward} times in this phase.\n")
    for k, g in summary["wedge_comparison"].items():
        if isinstance(g, dict) and g.get("removed_by_something_else_in_window"):
            for x in g["removed_by_something_else_in_window"]:
                md.append(f"- {k} trial {x['trial']}: entry in state {x['state']} removed inside the restore window, "
                          f"{x['lifetime_us']:,.0f} µs after it was created.")
    md.append("")

# --- nesting ----------------------------------------------------------------------
diag = sel(kind="diag")
if diag:
    md.append("## What a cold start is made of: Lima VM against the nested microVM guest\n")
    md.append("`vm/diag.py` run in the Lima VM (page cache dropped first) and as PID 1 of a microVM guest "
              "(its own page cache empty at boot). Data: the 200 MiB data set.\n")
    parts = [("read_from_disk_ms", "read the data set from disk"),
             ("read_from_page_cache_ms", "read it again from the page cache"),
             ("sha256_ms", "SHA-256 of it in memory"),
             ("zeroed_alloc_ms", "allocate a zeroed buffer of its size"),
             ("cpu_loop_20m_ms", "CPU-only loop (sum of 20 million integers)")]
    wheres = sorted({r["where"] for r in diag})
    md.append("| Step | " + " | ".join(wheres) + " |")
    md.append("|---|" + "---|" * len(wheres))
    summary["diag"] = {}
    for key, name in parts:
        cells = []
        for w in wheres:
            s = stats([r.get(key) for r in diag if r["where"] == w])
            summary["diag"].setdefault(w, {})[key] = s
            cells.append(fmt(s))
        md.append(f"| {name} | " + " | ".join(cells) + " |")
    sha2 = {w: all(r["cpu_has_sha2"] for r in diag if r["where"] == w) for w in wheres}
    md.append("\nCPU reports SHA-2 instructions: " + ", ".join(f"{w}: {'yes' if v else 'no'}" for w, v in sha2.items()) + ".\n")
    # The same guest work after a restore: /verify re-hashes 200 MiB.
    ver = {m: stats([r.get("verify_ms") for r in rows if r["kind"] in RESTORE_KINDS and r.get("method") == m
                     and r.get("verify_ok")]) for m, _ in METHODS}
    summary["verify_after_restore_ms"] = ver
    md.append(f"`/verify` (re-hash of 200 MiB) after a restore, all restores and copies that answered it: "
              f"Podman + CRIU {fmt(ver['criu'])}, Firecracker {fmt(ver['microvm'])}.\n")


def strict(v):
    """summary.json in strict JSON: a missing answer (NO_ANSWER) is written as the string "over the limit"."""
    if isinstance(v, dict):
        return {k: strict(x) for k, x in v.items()}
    if isinstance(v, list):
        return [strict(x) for x in v]
    return num(v) if v == NO_ANSWER else v


(out / "summary.json").write_text(json.dumps(strict(summary), indent=1, allow_nan=False) + "\n")
(out / "summary.md").write_text("\n".join(md))
print("\n".join(md))
