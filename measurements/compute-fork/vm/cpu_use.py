#!/usr/bin/env python3
"""What had the VM's CPUs while one Firecracker copy was restored.

    cpu_use.py snap RUN_DIR > FILE        one reading, as JSON
    cpu_use.py diff BEFORE AFTER COPY     what changed between two readings, as JSON

A reading holds the monotonic clock, /proc/stat's CPU line (all CPUs summed,
clock ticks), and per process its name and its threads' time on a CPU (ns,
from each thread's schedstat). Firecracker processes are matched to their copy
number through the pid files RUN_DIR/fcK.pid, and keep their threads apart
(the vCPU thread "fc_vcpu 0", the VMM's event loop "firecracker", "fc_api").

The difference covers the interval between the readings (measure.sh takes the
first before the restore command and the second after the first answer, both
outside the timed interval). A process or thread is the same one in both
readings when its id and its start time match; one that started in between
(or reuses an id) counts with all its time; a process that ended in between is not in the second reading,
so its time is missing from the per-process figures: that is the part of the
machine's busy time "not in a process alive at the end" (the probe and the
restore command among them; mftool reports their CPU time itself). Steal is
time the hypervisor ran something else while this machine's vCPUs wanted to
run, and reads 0 if the hypervisor does not report it.
"""
import json
import os
import re
import sys
import time

STAT_FIELDS = ("user", "nice", "system", "idle", "iowait", "irq", "softirq", "steal")
THREADS = {"fc_vcpu 0": "vcpu", "firecracker": "vmm", "fc_api": "api"}


def _read(path):
    with open(path, encoding="utf-8", errors="replace") as f:
        return f.read()


def snap(run_dir, proc="/proc"):
    copies = {}
    for name in os.listdir(run_dir):
        m = re.fullmatch(r"fc(\d+)\.pid", name)
        if m:
            try:
                copies[_read(os.path.join(run_dir, name)).strip()] = int(m.group(1))
            except OSError:
                pass  # removed while being read
    cpu = [int(x) for x in _read(os.path.join(proc, "stat")).split("\n", 1)[0].split()[1:]]
    procs = {}
    for pid in os.listdir(proc):
        if not pid.isdigit() or int(pid) == os.getpid():
            continue  # the reading's own process is left to the residual, like the first reading's
        try:
            name = _read(os.path.join(proc, pid, "comm")).strip()
            start = _start(os.path.join(proc, pid))
            threads = {}
            for tid in os.listdir(os.path.join(proc, pid, "task")):
                t = os.path.join(proc, pid, "task", tid)
                try:
                    run_ns = int(_read(os.path.join(t, "schedstat")).split()[0])
                    threads[tid] = [_read(os.path.join(t, "comm")).strip(), run_ns, _start(t)]
                except (OSError, ValueError, IndexError):
                    pass  # the thread ended while being read
        except (OSError, ValueError, IndexError):
            continue  # the process ended while being read
        procs[pid] = {"name": name, "start": start, "copy": copies.get(pid), "threads": threads}
    return {"mono_ns": time.monotonic_ns(), "hz": os.sysconf("SC_CLK_TCK"), "cpus": os.cpu_count(),
            "cpu": cpu, "procs": procs}


def _start(task_dir):
    """The task's start time (clock ticks since boot, field 22 of stat): with the id, what tells a task apart from
    a later one that reuses the id. The name cannot: a kworker's name carries the work queue it last ran for."""
    return int(_read(os.path.join(task_dir, "stat")).rsplit(")", 1)[1].split()[19])


def _group(name):
    """Kernel threads carry their CPU or queue after a slash (kworker/1:2, ksoftirqd/0): one name per kind."""
    return name.split("/", 1)[0]


def diff(a, b, copy, top=5):
    tick_ms = 1000 / a["hz"]
    d = dict(zip(STAT_FIELDS, ((y - x) * tick_ms for x, y in zip(a["cpu"], b["cpu"]))))
    busy = sum(v for k, v in d.items() if k not in ("idle", "iowait", "steal"))

    def used(pid, p):
        """ms on a CPU between the readings, per thread role; a thread new since the first reading counts whole."""
        was = a["procs"].get(pid) or {}
        old = was.get("threads", {}) if was.get("start") == p["start"] else {}
        roles = {}
        for tid, (tname, run_ns, start) in p["threads"].items():
            prev = old[tid][1] if tid in old and old[tid][2] == start else 0
            role = THREADS.get(tname, "other") if p["name"] == "firecracker" else "all"
            roles[role] = roles.get(role, 0) + (run_ns - prev) / 1e6
        return roles

    own, others, names = None, [], {}
    for pid, p in b["procs"].items():
        roles = used(pid, p)
        total = sum(roles.values())
        if p["name"] == "firecracker":
            row = {"copy": p["copy"], "ms": round(total, 3), **{k: round(v, 3) for k, v in roles.items()}}
            if p["copy"] == copy:
                own = row
            else:
                others.append(row)
        else:
            names[_group(p["name"])] = names.get(_group(p["name"]), 0) + total
    others.sort(key=lambda r: -r["ms"])
    in_procs = sum(r["ms"] for r in others) + (own or {}).get("ms", 0) + sum(names.values())
    return {
        "interval_ms": round((b["mono_ns"] - a["mono_ns"]) / 1e6, 3),
        "cpus": b["cpus"],
        "machine_ms": {k: round(v, 1) for k, v in d.items()},
        "machine_busy_ms": round(busy, 1),
        "this_copy_ms": own,
        "other_copies": len(others),
        "other_copies_ms": round(sum(r["ms"] for r in others), 3),
        "other_copies_busy": sum(1 for r in others if r["ms"] >= 1),
        "other_copies_top": others[:top],
        "other_processes_top_ms": {k: round(v, 3) for k, v in sorted(names.items(), key=lambda x: -x[1])[:top + 3]
                                   if v > 0},
        "other_processes_ms": round(sum(names.values()), 3),
        "not_in_a_process_alive_at_the_end_ms": round(busy - in_procs, 1),
    }


def main():
    if sys.argv[1] == "snap":
        print(json.dumps(snap(sys.argv[2]), separators=(",", ":")))
        return
    with open(sys.argv[2], encoding="utf-8") as f:
        a = json.load(f)
    with open(sys.argv[3], encoding="utf-8") as f:
        b = json.load(f)
    print(json.dumps(diff(a, b, int(sys.argv[4])), separators=(",", ":")))


if __name__ == "__main__":
    main()
