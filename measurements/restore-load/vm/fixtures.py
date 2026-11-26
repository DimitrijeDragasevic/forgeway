"""Builders for the records measure.sh (samples.jsonl) and run.sh (load.jsonl)
write, shaped as a complete, valid run that passes every check. Tests change
one field to make the bad case."""
import copy
import itertools

import checks

STATE = {"counter": 3, "instance": "a1b2c3"}
MS = 1_000_000
TCK = 100  # clock ticks per second
RESTORE_VM, LOAD_VMS = "mf-restore-load", ["mf-restore-load-1", "mf-restore-load-2"]
RATE = 1000.0  # one worker's chunks per second alone


class Clock:
    def __init__(self):
        self.t = 1_000 * MS

    def __call__(self, ms=1.0):
        self.t += int(ms * MS)
        return self.t


def entry_steps(clock):
    out = []
    for name in checks.REQUIRED_STEPS:
        s = clock(0.1)
        out.append({"name": name, "start_ns": s, "end_ns": clock(0.4), "rc": 0})
    return out


SEQ = itertools.count(1)


def restore(arm="invm", step="none", rep=1, copy_=1, total_ms=20.0, clock=None):
    """One pool-mode restore record whose first answer comes about total_ms after t0."""
    clock = clock or Clock()
    st = clock()
    entry = {"start_ns": st, "steps": entry_steps(clock), "end_ns": clock(0.1)}
    settle = {"start_ns": clock(0.5), "end_ns": clock(2000)}
    t0 = clock(5)
    times = {"start_ns": clock(0.05), "claim": {"start_ns": clock(0.01), "end_ns": clock(0.02)}}
    probe_start = clock(0.05)
    times |= {"fc_start_ns": clock(0.5), "socket_ns": clock(6), "loaded_ns": clock(9), "end_ns": clock(0.1)}
    first = t0 + int(total_ms * MS)
    clock.t = max(clock.t, first)
    probe = {"ok": True, "t0_mono_ns": t0, "probe_start_mono_ns": probe_start, "first_response_mono_ns": first,
             "first_response_from_cmd_start_ms": total_ms, "body": dict(STATE, listener_protocol=6)}
    threads = [{"thread": "firecracker", "on_cpu_ms": 4.0, "runqueue_wait_ms": 0.1, "timeslices": 9},
               {"thread": "fc_api", "on_cpu_ms": 1.0, "runqueue_wait_ms": 0.0, "timeslices": 3},
               {"thread": "fc_vcpu 0", "on_cpu_ms": 8.0, "runqueue_wait_ms": 0.5, "timeslices": 20}]
    return {"seq": next(SEQ), "kind": "restore", "arm": arm, "step": step, "rep": rep, "copy": copy_,
            "settle": settle, "probe": probe, "times": times, "pool_entry": entry, "pin_held": True,
            "threads": threads, "want": dict(STATE)}


def unanswered(r, asked_again=True, body=None):
    """Turns restore record r into a copy that did not answer, and returns the
    second_ask record measure.sh's ask_again writes for it (None: not asked)."""
    r["probe"] = {"ok": False, "error": "no answer within 30s", "t0_mono_ns": r["probe"]["t0_mono_ns"]}
    if not asked_again:
        return None
    return {"kind": "second_ask", "of": r["seq"], "timeout_s": 10, "answered": body is not None,
            "curl_rc": 0 if body is not None else 28, "body": body}


def reading(t_s, busy_s=0.0, ncpu=4, load=None, workers=(), hog=None, mem_avail_kb=3_000_000):
    """A load.py reading taken t_s seconds into a step: the VM's CPUs were
    busy for busy_s CPU-seconds since t=0; workers: one (CPU-seconds, count)
    per worker since t=0; hog: its resident MiB, or None for no hog."""
    busy = int(round(busy_s * TCK))
    stat = {f: 0 for f in checks.BUSY_FIELDS + ("idle", "iowait", "steal")}
    stat["user"] = busy
    stat["idle"] = int(ncpu * t_s * TCK) - busy
    out = {"mono_ns": int(t_s * 1e9) + 10**12, "clk_tck": TCK, "stat": stat, "ncpu": ncpu,
           "meminfo": {"MemTotal": 4_000_000, "MemAvailable": mem_avail_kb, "MemFree": mem_avail_kb,
                       "Cached": 100_000, "SwapTotal": 0},
           "psi": {r: {"some": int(t_s * 1e4), "full": 0} for r in ("cpu", "memory", "io")},
           "load": load, "workers": [], "hog": None}
    for i, (cpu_s, count) in enumerate(workers):
        out["workers"].append({"index": i, "pid": 100 + i, "alive": True, "cpu_ticks": int(round(cpu_s * TCK)),
                               "count": int(count)})
    if hog is not None:
        out["hog"] = {"pid": 200, "alive": True, "rss_kb": int(hog * 1024), "passes": int(t_s)}
    return out


def load_json(cpu=0, mem_pct=0, target_mib=0):
    return {"cpu": cpu, "mem_pct": mem_pct, "mem_available_before_kb": 3_000_000, "mem_target_mib": target_mib,
            "workers": [100 + i for i in range(cpu)], "hog": 200 if mem_pct else None}


AT_S = {"start": 1.0, "settled": 11.0, "end": 41.0}


def step_records(plan, arm, step, rep, during=None):
    """run.sh's load.jsonl records of one step, with every load on target alone
    and (unless during says otherwise) during the series. during: achieved
    busy vCPUs per worker while the series ran (in-VM CPU steps)."""
    kind, n = checks.parse_step(step)
    tg = checks.targets(plan, arm, step)
    recs = [{"kind": "machines", "arm": arm, "step": step, "rep": rep, "at": "before",
             "lines": machine_lines(RESTORE_VM, *([] if arm == "invm" else plan["load_vm_names"]))}]
    for vm in checks.readers(plan, arm):
        loaded = vm in tg
        cpu = (n if arm == "invm" else plan["load_vm_cpus"]) if kind == "cpu" and loaded else 0
        mem = n if kind == "mem" and loaded else 0
        target = int(30 * mem) if mem else 0  # MiB: 30 MiB per % of the fixture's MemAvailable
        lj = load_json(cpu, mem, target) if loaded else None
        if loaded:
            recs.append({"kind": "load_start", "arm": arm, "step": step, "rep": rep, "vm": vm, "out": lj})
        per = during if during is not None else 1.0
        for at, t in AT_S.items():
            # Each worker runs at one vCPU alone, at `per` during the series
            # (from settled to end); an unloaded VM idles at 0.02 vCPUs.
            run_s = t if at != "end" else AT_S["settled"] + (t - AT_S["settled"]) * per
            w = [(run_s, RATE * run_s)] * cpu
            r = reading(t, busy_s=cpu * run_s if cpu else 0.02 * t, load=lj, workers=w, hog=target if mem else None)
            recs.append({"kind": "load_read", "arm": arm, "step": step, "rep": rep, "at": at, "vm": vm, "out": r})
    recs.append({"kind": "machines", "arm": arm, "step": step, "rep": rep, "at": "after",
                 "lines": machine_lines(RESTORE_VM, *([] if arm == "invm" else plan["load_vm_names"]))})
    for vm in tg:
        recs.append({"kind": "load_stop", "arm": arm, "step": step, "rep": rep, "vm": vm,
                     "out": {"stopped": [100], "still_alive": []}})
    return recs


def machine_lines(*running, others=0, others_running=0, stopped=()):
    lines = [f"{n} Running vz aarch64 cpus=4 memory=4GiB" for n in running]
    lines += [f"{n} Stopped vz aarch64 cpus=4 memory=1GiB" for n in stopped]
    return lines + [f"other Lima machines (not named mf-*): {others}, of which {others_running} Running"]


def series_record(arm, step, rep, copies):
    a, b = reading(0.0), reading(30.0, busy_s=30.0)
    return {"kind": "series", "arm": arm, "step": step, "rep": rep, "copies": copies, "before": a, "after": b}


def plan_record(reps=1, copies=2, load_vms=2, quick=False, ncpu=14, perf=10, eff=4):
    names = LOAD_VMS[:load_vms]
    return {"kind": "plan", "quick": quick, "reps": reps, "copies": copies, "load_vms": load_vms, "load_vm_cpus": 4,
            "load_settle_s": 10, "restore_vm": RESTORE_VM, "load_vm_names": names,
            "steps": {"invm": ["none", "cpu-1", "cpu-4", "mem-40"],
                      "beside": ["none"] + [f"cpu-{4 * i}" for i in range(1, load_vms + 1)]},
            "host": {"ncpu": ncpu, "perflevel0_logicalcpu": perf, "perflevel1_logicalcpu": eff}}


def run(reps=1, copies=2, load_vms=2, quick=False):
    """A complete run with the given sizes: both arms, every step of the plan."""
    plan = plan_record(reps, copies, load_vms, quick)
    recs = [{"kind": "config", "quick": quick, "copies": copies, "counter_target": 3, "guest_mem_mib": 256,
             "guest_vcpus": 1, "settle_s": 2, "restore_vm_cpus": 4},
            {"kind": "snapshot", "create_ms": 300.0, "source_state": dict(STATE), "memory_file_bytes": 256 << 20},
            restore("warmup", "none", 0), plan,
            {"kind": "calibration", "vm": LOAD_VMS[0], "out": {"seconds": 5.0, "chunks": 5000, "rate": RATE,
                                                               "cpu_s": 5.0}}]
    for arm, step, rep in checks.planned(plan):
        recs += step_records(plan, arm, step, rep)
        clock = Clock()
        recs += [restore(arm, step, rep, k, clock=clock) for k in range(1, copies + 1)]
        recs.append(series_record(arm, step, rep, copies))
    recs.append({"kind": "end", "finished": "2026-11-26T00:00:00Z"})
    return recs


def find(recs, **match):
    """The first record whose fields equal match."""
    return next(r for r in recs if all(r.get(k) == v for k, v in match.items()))


def clone(recs):
    return copy.deepcopy(recs)
