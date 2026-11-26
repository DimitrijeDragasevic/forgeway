"""Summarizes a restore-network run: OUT/samples.jsonl -> OUT/summary.json and
OUT/summary.md.

    python3 summarize.py OUT

Every timing is given as median [min-max] (n). The checks are checks.py's;
this exits 1 when one failed (run.sh then rejects the run) and 0 otherwise.
Failed copies, lost pins and missing readings are counted and listed but do
not fail; notes are listed."""
import json
import statistics
import sys
from collections import Counter, defaultdict
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import checks  # noqa: E402

WINDOW_PARTS = (("total_ms", "restore command start to first answer"),
                ("network_ms", "network: setup steps (cold) or claim (pool)"),
                ("to_fc_start_ms", "command start to Firecracker start"),
                ("fc_to_socket_ms", "Firecracker start to API socket"),
                ("load_ms", "snapshot load (PUT /snapshot/load, resumed)"),
                ("to_answer_ms", "snapshot loaded to first answer"))


def stats(values):
    v = sorted(x for x in values if isinstance(x, (int, float)))
    if not v:
        return None
    return {"median": statistics.median(v), "min": v[0], "max": v[-1], "n": len(v)}


def fmt(s):
    if not s:
        return "-"
    return f"{s['median']:.2f} [{s['min']:.2f}-{s['max']:.2f}] ({s['n']})"


def load(path):
    records, bad = [], []
    for i, line in enumerate(path.read_text().splitlines(), 1):
        if not line.strip():
            continue
        try:
            records.append(json.loads(line))
        except json.JSONDecodeError:
            bad.append(f"samples.jsonl line {i}: not JSON")
    return records, bad


def summarize(records):
    rep, rows = checks.analyse(records)
    out = {"network": {}, "cold_steps_ms": {}, "pool_entry_setup_ms": None, "tcp": {}, "independence": None,
           "mptcp": {}, "teardown_ms": stats(rows.get("teardown", [])), "snapshots": {}}
    # A copy that did not answer has no window, so its mode's timings come
    # from the copies that did; the row says how many did not, and how many of
    # those answered when asked again at their series' end.
    asks = {r.get("of"): r for r in records if r.get("kind") == "second_ask"}
    by, failed = defaultdict(list), defaultdict(lambda: {"failed_copies": 0, "answered_when_asked_again": 0})
    for r, d in rows.get("restore", []):
        if r.get("group") not in ("single", "series"):
            continue
        key = (r["group"], r.get("mode"))
        if not (r.get("probe") or {}).get("ok"):
            failed[key]["failed_copies"] += 1
            failed[key]["answered_when_asked_again"] += bool((asks.get(r.get("seq")) or {}).get("answered"))
        elif d is not None:
            by[key].append((r, d))
    for group, mode in sorted(set(by) | set(failed)):
        items = by.get((group, mode), [])
        entry = {k: stats(d.get(k) for _, d in items) for k, _ in WINDOW_PARTS}
        entry |= failed[(group, mode)]
        if group == "series" and items:
            last = max(r.get("copy", 0) for r, _ in items)
            entry["first_copy_total_ms"] = stats(d["total_ms"] for r, d in items if r.get("copy") == 1)
            entry["last_copy_total_ms"] = stats(d["total_ms"] for r, d in items if r.get("copy") == last)
            entry["copies_alive_at_last"] = last
        out["network"][f"{group} {mode}"] = entry
    cold = [d for (g, m), items in by.items() if m == "cold" for _, d in items]
    for name in checks.REQUIRED_STEPS:
        out["cold_steps_ms"][name] = stats(d.get("steps_ms", {}).get(name) for d in cold)
    out["pool_entry_setup_ms"] = stats(d.get("pool_entry_setup_ms") for (g, m), items in by.items() if m == "pool"
                                       for _, d in items)
    tcp = defaultdict(lambda: {"outcomes": Counter(), "restore_total_ms": [], "call_ms": []})
    for r, d, outcome in rows.get("tcp", []):
        t = tcp[f"{r.get('case')} {r.get('variant')}"]
        t["outcomes"][outcome or "not judged"] += 1
        if d:
            t["restore_total_ms"].append(d["total_ms"])
        if r.get("call"):
            t["call_ms"].append(r["call"].get("total_ms"))
    for k, t in sorted(tcp.items()):
        out["tcp"][k] = {"outcomes": dict(t["outcomes"]), "restore_total_ms": stats(t["restore_total_ms"]),
                         "call_ms": stats(t["call_ms"])}
    ind = rows.get("independence") or []
    out["independence"] = ind[0][1] if ind else None
    mp = defaultdict(lambda: {"outcomes": Counter(), "protocols": Counter(), "notes": set(), "dump_ms": [],
                              "dump_errors": []})
    for r, outcome, note in rows.get("mptcp", []):
        m = mp[r.get("variant")]
        m["outcomes"][outcome or "not judged"] += 1
        m["protocols"][str(r.get("listener_protocol"))] += 1
        if note:
            m["notes"].add(note)
        m["dump_ms"].append((r.get("dump") or {}).get("ms"))
        m["dump_errors"] += [e for e in (r.get("dump") or {}).get("errors") or [] if e not in m["dump_errors"]][:3]
    for v, m in sorted(mp.items()):
        out["mptcp"][v] = {"outcomes": dict(m["outcomes"]), "listener_protocols": dict(m["protocols"]),
                           "notes": sorted(m["notes"]), "dump_ms": stats(m["dump_ms"]),
                           "dump_errors": m["dump_errors"][:5]}
    for r in rows.get("snapshot", []):
        out["snapshots"][r.get("mode")] = {"create_ms": r.get("create_ms"),
                                           "memory_file_bytes": r.get("memory_file_bytes")}
    out["counts"] = {"failed_checks": len(rep.failed), "missing_readings": len(rep.missing),
                     "failed_copies": len(rep.failed_copies), "lost_pins": len(rep.lost_pins)}
    out["failed_checks"], out["missing_readings"], out["failed_copies"] = rep.failed, rep.missing, rep.failed_copies
    out["lost_pins"], out["notes"] = rep.lost_pins, rep.notes
    return out


def markdown(s):
    lines = ["# restore-network summary", "",
             "Timings in ms, median [min-max] (n). Every window starts just before the restore command and ends "
             "at the first 200 from GET /state.", "", "## Restores with their network", "",
             "| part | " + " | ".join(s["network"]) + " |", "|---|" + "---|" * len(s["network"])]
    for k, label in WINDOW_PARTS:
        lines.append(f"| {label} | " + " | ".join(fmt(e.get(k)) for e in s["network"].values()) + " |")
    for k in ("first_copy_total_ms", "last_copy_total_ms"):
        lines.append(f"| {k.replace('_', ' ')} | " + " | ".join(fmt(e.get(k)) for e in s["network"].values()) + " |")
    lines.append("| failed copies (no answer; answered when asked again) | " +
                 " | ".join(f"{e['failed_copies']} ({e['answered_when_asked_again']})" for e in s["network"].values())
                 + " |")
    lines += ["", f"Pool entry setup, done before the window: {fmt(s['pool_entry_setup_ms'])}. "
                  f"Teardown, outside every window: {fmt(s['teardown_ms'])}.", "",
              "### Cold setup steps", "", "| step | ms |", "|---|---|"]
    lines += [f"| {n} | {fmt(v)} |" for n, v in s["cold_steps_ms"].items()]
    lines += ["", "## Held database connection", "", "| case variant | outcomes | restore total | call |",
              "|---|---|---|---|"]
    for k, t in s["tcp"].items():
        oc = ", ".join(f"{o} x{n}" for o, n in sorted(t["outcomes"].items()))
        lines.append(f"| {k} | {oc} | {fmt(t['restore_total_ms'])} | {fmt(t['call_ms'])} |")
    ind = {True: "each copy counted from the snapshot", False: "the copies shared a database",
           None: "not judged"}[s["independence"]]
    lines += ["", f"Two dbin copies alive at once: {ind}.", "", "## MPTCP under CRIU", "",
              "| variant | listener protocol | outcomes | dump | notes |", "|---|---|---|---|---|"]
    for v, m in s["mptcp"].items():
        pr = ", ".join(f"{p} x{n}" for p, n in m["listener_protocols"].items())
        oc = ", ".join(f"{o} x{n}" for o, n in sorted(m["outcomes"].items()))
        lines.append(f"| {v} | {pr} | {oc} | {fmt(m['dump_ms'])} | {'; '.join(m['notes']) or '-'} |")
    for v, m in s["mptcp"].items():
        for e in m["dump_errors"]:
            lines.append(f"- {v} dump error: `{e}`")
    c = s["counts"]
    lines += ["", "## Checks", "", f"Failed checks: {c['failed_checks']}. Missing readings: "
                                   f"{c['missing_readings']}. Failed copies: {c['failed_copies']}. "
                                   f"Lost pins: {c['lost_pins']}.", ""]
    for title, key in (("Failed checks", "failed_checks"), ("Missing readings", "missing_readings"),
                       ("Failed copies", "failed_copies"), ("Lost pins", "lost_pins"), ("Notes", "notes")):
        if s[key]:
            lines += [f"### {title}", ""] + [f"- {x}" for x in s[key]] + [""]
    return "\n".join(lines) + "\n"


def main(argv):
    if len(argv) != 2:
        print("usage: summarize.py OUT", file=sys.stderr)
        return 2
    out = Path(argv[1])
    records, bad = load(out / "samples.jsonl")
    s = summarize(records)
    if bad:
        s["failed_checks"] = bad + s["failed_checks"]
        s["counts"]["failed_checks"] = len(s["failed_checks"])
    (out / "summary.json").write_text(json.dumps(s, indent=2, sort_keys=True) + "\n")
    (out / "summary.md").write_text(markdown(s))
    c = s["counts"]
    print(f"failed checks {c['failed_checks']}, missing readings {c['missing_readings']}, "
          f"failed copies {c['failed_copies']}, lost pins {c['lost_pins']}")
    for x in s["failed_checks"]:
        print(f"FAILED: {x}", file=sys.stderr)
    return 1 if c["failed_checks"] else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
