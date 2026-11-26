"""Summarizes a restore-load run: OUT/samples.jsonl (measure.sh) and
OUT/load.jsonl (run.sh) -> OUT/summary.json, OUT/summary.md and
OUT/first-answer-vs-load.svg.

    python3 summarize.py OUT

Every figure is given as median [min-max] (n). The checks are checks.py's;
this exits 1 when one failed (run.sh then rejects the run) and 0 otherwise.
Failed, slow and off-target items, lost pins and missing readings are
counted and listed but do not fail; notes are listed."""
import json
import statistics
import sys
from collections import defaultdict
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import checks  # noqa: E402
import plot  # noqa: E402

PLOT = "first-answer-vs-load.svg"
# Per step, in this order: (key, label). "achieved" is the plotted figure.
STEP_COLUMNS = (("achieved", "achieved load (plotted)"), ("work_cores", "host cores the load got (work rate)"),
                ("total_ms", "first answer, ms"), ("vcpu_wait_ms", "vCPU run-queue wait to first answer, ms"),
                ("to_answer_ms", "snapshot loaded to first answer, ms"),
                ("vm_busy_vcpus", "restore VM busy vCPUs during series"),
                ("vm_steal_vcpus", "restore VM stolen vCPUs during series"),
                ("psi_cpu", "restore VM CPU pressure (some), %"), ("psi_memory", "restore VM memory pressure (some), %"))


def stats(values):
    v = sorted(x for x in values if isinstance(x, (int, float)))
    if not v:
        return None
    return {"median": statistics.median(v), "min": v[0], "max": v[-1], "n": len(v)}


def fmt(s):
    if not s:
        return "-"
    return f"{s['median']:.2f} [{s['min']:.2f}-{s['max']:.2f}] ({s['n']})"


def load(path, name):
    records, bad = [], []
    if not path.exists():
        return records, [f"{name}: missing"]
    for i, line in enumerate(path.read_text().splitlines(), 1):
        if not line.strip():
            continue
        try:
            records.append(json.loads(line))
        except json.JSONDecodeError:
            bad.append(f"{name} line {i}: not JSON")
    return records, bad


def summarize(records):
    rep, rows = checks.analyse(records)
    plan = next((r for r in records if r.get("kind") == "plan"), {})
    steps = defaultdict(lambda: defaultdict(list))
    counts = defaultdict(lambda: {"copies": 0, "failed_copies": 0, "slow_copies": 0})
    for (arm, step, _), (figs, ser) in (rows.get("steps") or {}).items():
        s = steps[(arm, step)]
        if figs:
            s["achieved"].append(figs.get("x"))
            s["work_cores"].append(figs.get("work_cores"))
        if ser:
            s["vm_busy_vcpus"].append(ser["busy_vcpus"])
            s["vm_steal_vcpus"].append(ser["steal_vcpus"])
            s["psi_cpu"].append(ser["psi_cpu_some_pct"])
            s["psi_memory"].append(ser["psi_memory_some_pct"])
    for r, d, _ in rows.get("restore") or []:
        key = (r.get("arm"), r.get("step"))
        if key[0] == "warmup":
            continue
        c = counts[key]
        c["copies"] += 1
        if not (r.get("probe") or {}).get("ok"):
            c["failed_copies"] += 1
            c["slow_copies"] += 1
        elif d is not None:
            for k in ("total_ms", "vcpu_wait_ms", "to_answer_ms"):
                steps[key][k].append(d.get(k))
            c["slow_copies"] += d["total_ms"] >= checks.SLOW_MS
    out = {"plan": {k: plan.get(k) for k in ("quick", "reps", "copies", "load_vms", "load_vm_cpus", "steps", "host")},
           "steps": {}, "snapshot": None}
    for arm in checks.ARMS:
        for step in (plan.get("steps") or {}).get(arm) or []:
            s = steps.get((arm, step), {})
            out["steps"][f"{arm} {step}"] = {k: stats(s.get(k, [])) for k, _ in STEP_COLUMNS} | \
                dict(counts.get((arm, step), {"copies": 0, "failed_copies": 0, "slow_copies": 0}))
    snap = rows.get("snapshot") or []
    if snap:
        out["snapshot"] = {"create_ms": snap[0].get("create_ms"), "memory_file_bytes": snap[0].get("memory_file_bytes")}
    out["counts"] = {"failed_checks": len(rep.failed), "missing_readings": len(rep.missing),
                     "failed_copies": sum(1 for x in rep.failed_copies if " arm=warmup" not in x),
                     "slow_copies": len(rep.slow_copies), "off_target": len(rep.off_target),
                     "lost_pins": len(rep.lost_pins)}
    for k in ("failed", "missing", "failed_copies", "slow_copies", "off_target", "lost_pins", "notes"):
        out[{"failed": "failed_checks", "missing": "missing_readings"}.get(k, k)] = getattr(rep, k)
    pts = plot.points_from(rows.get("restore") or [])
    return out, pts


def markdown(s):
    p = s["plan"]
    host = p.get("host") or {}
    lines = ["# restore-load summary", "",
             f"{'Quick' if p.get('quick') else 'Full'} run: {p.get('reps')} series per arm and step, "
             f"{p.get('copies')} copies each; {p.get('load_vms')} load VMs of {p.get('load_vm_cpus')} vCPUs. "
             f"Host: {host.get('ncpu')} cores, {host.get('perflevel0_logicalcpu')} performance and "
             f"{host.get('perflevel1_logicalcpu')} efficiency (hw.ncpu, hw.perflevel0/1.logicalcpu).", "",
             "Figures are median [min-max] (n). A first answer is timed from just before the restore command to "
             "the first 200 from GET /state. The achieved load is measured over each series (from the settled "
             "reading to the end reading); see the README for each figure's source.", "",
             f"![first answer against achieved load]({PLOT})", ""]
    for arm, title in (("invm", "Load in the restore VM"), ("beside", "Load in VMs beside the restore VM")):
        keys = [k for k in s["steps"] if k.startswith(arm + " ")]
        if not keys:
            continue
        lines += [f"## {title}", "", "| figure | " + " | ".join(k.split(" ", 1)[1] for k in keys) + " |",
                  "|---|" + "---|" * len(keys)]
        for k, label in STEP_COLUMNS:
            if arm == "invm" and k == "work_cores":
                continue
            lines.append(f"| {label} | " + " | ".join(fmt(s["steps"][x].get(k)) for x in keys) + " |")
        for k, label in (("copies", "copies"), ("slow_copies", f"slow copies (>= {checks.SLOW_MS} ms or no answer)"),
                         ("failed_copies", "failed copies (no answer)")):
            lines.append(f"| {label} | " + " | ".join(str(s["steps"][x][k]) for x in keys) + " |")
        lines.append("")
    c = s["counts"]
    lines += ["## Checks", "", f"Failed checks: {c['failed_checks']}. Missing readings: {c['missing_readings']}. "
                               f"Failed copies: {c['failed_copies']}. Slow copies: {c['slow_copies']}. "
                               f"Off-target load readings during series: {c['off_target']}. "
                               f"Lost pins: {c['lost_pins']}.", ""]
    for title, key in (("Failed checks", "failed_checks"), ("Missing readings", "missing_readings"),
                       ("Failed copies", "failed_copies"), ("Slow copies", "slow_copies"),
                       ("Off target during series", "off_target"), ("Lost pins", "lost_pins"), ("Notes", "notes")):
        if s[key]:
            lines += [f"### {title}", ""] + [f"- {x}" for x in s[key]] + [""]
    return "\n".join(lines) + "\n"


def main(argv):
    if len(argv) != 2:
        print("usage: summarize.py OUT", file=sys.stderr)
        return 2
    out = Path(argv[1])
    records, bad = load(out / "samples.jsonl", "samples.jsonl")
    more, bad2 = load(out / "load.jsonl", "load.jsonl")
    s, pts = summarize(records + more)
    if bad + bad2:
        s["failed_checks"] = bad + bad2 + s["failed_checks"]
        s["counts"]["failed_checks"] = len(s["failed_checks"])
    (out / "summary.json").write_text(json.dumps(s, indent=2, sort_keys=True) + "\n")
    (out / "summary.md").write_text(markdown(s))
    p = s["plan"]
    (out / PLOT).write_text(plot.svg(pts, f"{'quick' if p.get('quick') else 'full'} run, {p.get('reps')} series of "
                                          f"{p.get('copies')} copies per step; cross: no answer"))
    c = s["counts"]
    print(f"failed checks {c['failed_checks']}, missing readings {c['missing_readings']}, "
          f"failed copies {c['failed_copies']}, slow copies {c['slow_copies']}, off target {c['off_target']}, "
          f"lost pins {c['lost_pins']}")
    for x in s["failed_checks"]:
        print(f"FAILED: {x}", file=sys.stderr)
    return 1 if c["failed_checks"] else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
