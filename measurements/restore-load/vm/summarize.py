"""Summarizes a restore-load run: OUT/samples.jsonl (measure.sh) and
OUT/load.jsonl (run.sh) -> OUT/summary.json, OUT/summary.md and the two
plots in PLOTS.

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

PLOTS = {"first": "first-answer-vs-load.svg", "wait": "vcpu-wait-vs-load.svg"}
# Per step, in this order: (key, label). "achieved" is the plotted figure;
# BESIDE_LABELS renames a row in the beside arm, BESIDE_ONLY rows are left
# out of the in-VM table.
STEP_COLUMNS = (("achieved", "achieved load (plotted)"),
                ("work_cores", "host cores the load's work came to (work rate; a measured outcome)"),
                ("restore_other_vcpus", "restore VM busy vCPUs besides any load in it, while the load ran alone"),
                ("total_ms", "first answer, ms"),
                ("vcpu_wait_ms", "vCPU run-queue wait to first answer, in the guest, ms"),
                ("vcpu_read_lag_ms", "vCPU thread read after the first answer, ms"),
                ("to_answer_ms", "snapshot loaded to first answer, ms"),
                ("vm_busy_vcpus", "restore VM busy vCPUs during series"),
                ("vm_steal_vcpus", "restore VM stolen vCPUs during series"),
                ("psi_cpu", "restore VM CPU pressure (some), %"), ("psi_memory", "restore VM memory pressure (some), %"),
                ("host_busy_pct", "host CPUs busy during series (top), mean %"),
                ("host_busy_pct_max", "host CPUs busy during series (top), busiest sample %"),
                ("host_busy_cores", "host cores busy during series (top)"),
                ("loadavg_1m_after", "host 1-minute load average after series"),
                ("cache_min_frac", "snapshot files' lowest page-cache share before series"))
BESIDE_LABELS = {"achieved": "achieved demand: load VMs' busy vCPUs (plotted)"}
BESIDE_ONLY = {"work_cores"}
STEP_FIGS = ("work_cores", "restore_other_vcpus")
HOST_FIGS = ("host_busy_pct", "host_busy_pct_max", "host_busy_cores", "loadavg_1m_after", "cache_min_frac")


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


def new_counts():
    return {"copies": 0, "failed_copies": 0, "slow_copies": 0, "wait_read": 0} | \
        {f"wait_over_{t}ms": 0 for t in checks.WAIT_LINES_MS}


def summarize(records):
    rep, rows = checks.analyse(records)
    plan = next((r for r in records if r.get("kind") == "plan"), {})
    steps = defaultdict(lambda: defaultdict(list))
    counts = defaultdict(new_counts)
    for (arm, step, _), (figs, ser, extra) in (rows.get("steps") or {}).items():
        s = steps[(arm, step)]
        if figs:
            s["achieved"].append(figs.get("x"))
            for k in STEP_FIGS:
                s[k].append(figs.get(k))
        if ser:
            s["vm_busy_vcpus"].append(ser["busy_vcpus"])
            s["vm_steal_vcpus"].append(ser["steal_vcpus"])
            s["psi_cpu"].append(ser["psi_cpu_some_pct"])
            s["psi_memory"].append(ser["psi_memory_some_pct"])
        for k in HOST_FIGS:
            s[k].append((extra or {}).get(k))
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
            for k in ("total_ms", "vcpu_wait_ms", "vcpu_read_lag_ms", "to_answer_ms"):
                steps[key][k].append(d.get(k))
            c["slow_copies"] += d["total_ms"] >= checks.SLOW_MS
            w = d.get("vcpu_wait_ms")
            if w is not None:
                c["wait_read"] += 1
                for t in checks.WAIT_LINES_MS:
                    c[f"wait_over_{t}ms"] += w > t
    out = {"plan": {k: plan.get(k) for k in ("quick", "reps", "copies", "load_vms", "load_vm_cpus", "steps", "host",
                                             "order_seed", "cool_s", "boot_settle_s")},
           "steps": {}, "snapshot": None,
           "calibration": {vm: {"rate": rows.get("calibration_rate", {}).get(vm), "drift": d}
                           for vm, d in (rows.get("calibration_drift") or {}).items()}}
    for arm in checks.ARMS:
        for step in (plan.get("steps") or {}).get(arm) or []:
            s, c = steps.get((arm, step), {}), dict(counts.get((arm, step)) or new_counts())
            for t in checks.WAIT_LINES_MS:
                c[f"wait_over_{t}ms_share"] = c[f"wait_over_{t}ms"] / c["wait_read"] if c["wait_read"] else None
            out["steps"][f"{arm} {step}"] = {k: stats(s.get(k, [])) for k, _ in STEP_COLUMNS} | c
    snap = rows.get("snapshot") or []
    if snap:
        out["snapshot"] = {"create_ms": snap[0].get("create_ms"), "memory_file_bytes": snap[0].get("memory_file_bytes")}
    out["counts"] = {"failed_checks": len(rep.failed), "missing_readings": len(rep.missing),
                     "failed_copies": sum(1 for x in rep.failed_copies if " arm=warmup" not in x),
                     "slow_copies": len(rep.slow_copies), "off_target": len(rep.off_target),
                     "lost_pins": len(rep.lost_pins)}
    for k in ("failed", "missing", "failed_copies", "slow_copies", "off_target", "lost_pins", "notes"):
        out[{"failed": "failed_checks", "missing": "missing_readings"}.get(k, k)] = getattr(rep, k)
    pts = {fig: plot.points_from(rows.get("restore") or [], fig) for fig in PLOTS}
    return out, pts


def share(n, of):
    return f"{n} ({n / of:.0%})" if of else f"{n} (-)"


def markdown(s):
    p = s["plan"]
    host = p.get("host") or {}
    lines = ["# restore-load summary", "",
             f"{'Quick' if p.get('quick') else 'Full'} run: {p.get('reps')} series per arm and step, "
             f"{p.get('copies')} copies each; {p.get('load_vms')} load VMs of {p.get('load_vm_cpus')} vCPUs. "
             f"Host: {host.get('ncpu')} cores, {host.get('perflevel0_logicalcpu')} performance and "
             f"{host.get('perflevel1_logicalcpu')} efficiency (hw.ncpu, hw.perflevel0/1.logicalcpu). "
             f"Steps ran in a shuffled order per repeat (seed {p.get('order_seed')} plus the arm and repeat), "
             f"with {p.get('cool_s')} s of rest after each CPU step.", "",
             "Figures are median [min-max] (n). A first answer is timed from just before the restore command to "
             "the first 200 from GET /state. The achieved load is measured over each series (from the settled "
             "reading to the end reading). The vCPU wait is the guest's own count and cannot show the host "
             "holding a vCPU off a core; the host rows (top and the load average) are the beside arm's measure "
             "of contention. See the README for each figure's source.", "",
             f"![first answer against achieved load]({PLOTS['first']})", "",
             f"![vCPU wait against achieved load]({PLOTS['wait']})", ""]
    for arm, title in (("invm", "Load in the restore VM"), ("beside", "Load in VMs beside the restore VM")):
        keys = [k for k in s["steps"] if k.startswith(arm + " ")]
        if not keys:
            continue
        lines += [f"## {title}", "", "| figure | " + " | ".join(k.split(" ", 1)[1] for k in keys) + " |",
                  "|---|" + "---|" * len(keys)]
        for k, label in STEP_COLUMNS:
            if arm == "invm" and k in BESIDE_ONLY:
                continue
            label = BESIDE_LABELS.get(k, label) if arm == "beside" else label
            lines.append(f"| {label} | " + " | ".join(fmt(s["steps"][x].get(k)) for x in keys) + " |")
        for k, label in (("copies", "copies"), ("slow_copies", f"slow copies (>= {checks.SLOW_MS} ms or no answer)"),
                         ("failed_copies", "failed copies (no answer)")):
            lines.append(f"| {label} | " + " | ".join(str(s["steps"][x][k]) for x in keys) + " |")
        for t in checks.WAIT_LINES_MS:
            lines.append(f"| copies with a vCPU wait over {t} ms (share of those read) | " +
                         " | ".join(share(s["steps"][x][f"wait_over_{t}ms"], s["steps"][x]["wait_read"])
                                    for x in keys) + " |")
        lines.append("")
    if s.get("calibration"):
        lines += ["## Load VM calibration", "",
                  "One worker's work rate alone in each load VM, at the start and the end of the beside arm: "
                  + "; ".join(f"{vm} {c['rate']:.0f} chunks/s mean, drift {c['drift'] * 100:.1f}%"
                              for vm, c in sorted(s["calibration"].items())) + ".", ""]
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
    sub = f"{'quick' if p.get('quick') else 'full'} run, {p.get('reps')} series of {p.get('copies')} copies per step"
    (out / PLOTS["first"]).write_text(plot.svg(pts["first"], f"{sub}; cross: no answer", "first"))
    (out / PLOTS["wait"]).write_text(plot.svg(pts["wait"], f"{sub}; answered copies with a wait reading.", "wait"))
    c = s["counts"]
    print(f"failed checks {c['failed_checks']}, missing readings {c['missing_readings']}, "
          f"failed copies {c['failed_copies']}, slow copies {c['slow_copies']}, off target {c['off_target']}, "
          f"lost pins {c['lost_pins']}")
    for x in s["failed_checks"]:
        print(f"FAILED: {x}", file=sys.stderr)
    return 1 if c["failed_checks"] else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
