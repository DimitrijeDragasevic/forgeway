"""Checks on the raw records of the restore-load measurement: samples.jsonl
(measure.sh, in the restore VM) and load.jsonl (run.sh, on the host).

analyse(records) sorts what it finds into these kinds:

- failed checks: something that makes the run untrustworthy (a load that
  missed its step while it ran alone, a load process that died, a step that
  should have no load but has one, another machine running beside the
  measurement, a timed window that does not hold what it claims, a copy that
  answers with the wrong state, a missing record). summarize.py exits 1 when
  there is one, and run.sh then rejects the run.
- failed copies: a restore that did not answer. Counted and listed with what
  it answered when asked once more at its series' end; the run stands.
- slow copies: a restore whose first answer took SLOW_MS or more, or that did
  not answer. Counted and listed; they are what the measurement looks for.
- off target: a load figure that was on target while the load ran alone but
  off target while the copies were restored beside it. That shortfall is the
  contention being measured, so it is counted and reported, never failed;
  the plot uses the achieved figure either way.
- lost pins: a copy whose pinned neighbour entry for the guest was gone at
  its first answer (compute-fork's finding). Counted and listed.
- missing readings: a reading that should be there and is not (a copy's
  Firecracker threads, the restore VM's pressure figures). Counted and listed.
- notes: facts the reader must have to read the plot (the top step cannot
  oversubscribe the host; a quick run's machine findings).

The load of a step is judged twice, from load.py readings taken at three
moments (load.jsonl load_read records): "start" (just after the load
started), "settled" (LOAD_SETTLE_S later, the load alone) and "end" (after the
series). The start-to-settled window is the load alone and must hit its
target within the tolerance below, or the run fails: a step that did not
apply its load says nothing about that load. The settled-to-end window holds
the series; a figure off target there is counted (off target).

Every duration is a difference of CLOCK_MONOTONIC readings in ns: mftool's
for the copies, load.py's (the reading VM's clock) for the load."""
from collections import Counter

# The steps of a copy's network setup, in order: vm/lib.sh net_steps writes
# them (test_lib.py holds the two together).
REQUIRED_STEPS = ("netns_add", "lo_up", "tap_add", "tap_mac", "tap_addr", "tap_up", "neigh_pin", "veth_add",
                  "veth_host_addr", "veth_host_up", "veth_ns_addr", "veth_ns_up", "ip_forward", "dnat")
ARMS = ("invm", "beside")
# A copy is slow when its first answer took this long or longer (or never came).
SLOW_MS = 1000
# A CPU step of N busy vCPUs is on target when its achieved figure is within
# CPU_TOL_FRAC * N vCPUs of N. 10% leaves room for the VM's own background
# work (the SSH session that reads it, the guest agent) while a worker that
# ran at half speed, or one worker short, still fails.
CPU_TOL_FRAC = 0.10
# A memory step is on target when the hog's resident memory is within
# MEM_TOL_FRAC of its target (P% of MemAvailable before the load). The hog
# writes every page each second, so anything below that was reclaimed.
MEM_TOL_FRAC = 0.05
# A load VM that holds no load in a step must be idle: at most this many busy
# vCPUs while the load runs alone.
IDLE_MAX_VCPUS = 0.25
# /proc/stat's fields that count a CPU as busy. steal is time the hypervisor
# gave to someone else, so it is reported apart (Apple's vz reports none).
BUSY_FIELDS = ("user", "nice", "system", "irq", "softirq")
VCPU_THREAD = "fc_vcpu 0"


class Report:
    def __init__(self):
        self.failed, self.failed_copies, self.slow_copies, self.off_target = [], [], [], []
        self.missing, self.lost_pins, self.notes = [], [], []

    def fail(self, where, msg):
        self.failed.append(f"{where}: {msg}")

    def miss(self, where, msg):
        self.missing.append(f"{where}: {msg}")


def where(r):
    parts = [r.get("kind", "?")]
    for key in ("arm", "step", "rep", "copy", "vm", "at"):
        if r.get(key) not in (None, ""):
            parts.append(f"{key}={r[key]}")
    return " ".join(parts)


def ms(a, b):
    return (b - a) / 1e6


# --- steps -----------------------------------------------------------------------------------------
def parse_step(step):
    """'none' -> ('none', 0); 'cpu-N' -> ('cpu', N); 'mem-P' -> ('mem', P); else None."""
    if step == "none":
        return "none", 0
    kind, _, n = (step or "").partition("-")
    if kind in ("cpu", "mem") and n.isdigit() and int(n) > 0:
        return kind, int(n)
    return None


def targets(plan, arm, step):
    """The VMs a step loads, or None when the step cannot be made in that arm."""
    p = parse_step(step)
    if p is None:
        return None
    kind, n = p
    if kind == "none":
        return []
    if arm == "invm":
        return [plan["restore_vm"]]
    per, names = plan["load_vm_cpus"], plan["load_vm_names"]
    if kind != "cpu" or n % per or n // per > len(names):
        return None
    return names[:n // per]


def readers(plan, arm):
    return [plan["restore_vm"]] if arm == "invm" else list(plan["load_vm_names"])


# --- achieved figures from two readings -----------------------------------------------------------
def _dt_s(a, b):
    return (b["mono_ns"] - a["mono_ns"]) / 1e9


def busy_vcpus(a, b):
    """CPUs kept busy between readings a and b, from the VM's /proc/stat."""
    dt = _dt_s(a, b)
    return sum(b["stat"][f] - a["stat"][f] for f in BUSY_FIELDS) / a["clk_tck"] / dt


def steal_vcpus(a, b):
    return (b["stat"]["steal"] - a["stat"]["steal"]) / a["clk_tck"] / _dt_s(a, b)


def load_vcpus(a, b):
    """The load's workers' CPU time between a and b in vCPUs, or None when a
    worker was not alive and readable in both."""
    wa, wb = a.get("workers") or [], b.get("workers") or []
    if len(wa) != len(wb) or any(not w.get("alive") or not isinstance(w.get("cpu_ticks"), int) for w in wa + wb):
        return None
    return sum(y["cpu_ticks"] - x["cpu_ticks"] for x, y in zip(wa, wb)) / a["clk_tck"] / _dt_s(a, b)


def work_cores(a, b, rate):
    """The work the workers did between a and b over one worker's calibrated
    rate alone: the host's cores the load actually got, which the guest's own
    accounting cannot see. None without a rate or a count."""
    wa, wb = a.get("workers") or [], b.get("workers") or []
    if not rate or len(wa) != len(wb) or any(not isinstance(w.get("count"), int) for w in wa + wb):
        return None
    return sum(y["count"] - x["count"] for x, y in zip(wa, wb)) / _dt_s(a, b) / rate


def psi_pct(a, b, res, line="some"):
    """The share of the time between a and b that some task stalled on res (PSI), in %."""
    try:
        return (b["psi"][res][line] - a["psi"][res][line]) / (_dt_s(a, b) * 1e6) * 100
    except (KeyError, TypeError):
        return None


def mem_used_pct(r):
    m = r.get("meminfo") or {}
    if not m.get("MemTotal") or m.get("MemAvailable") is None:
        return None
    return (m["MemTotal"] - m["MemAvailable"]) / m["MemTotal"] * 100


def hog_mib(r):
    h = r.get("hog") or {}
    return h["rss_kb"] / 1024 if h.get("alive") and isinstance(h.get("rss_kb"), int) else None


def cpu_on_target(achieved, n):
    return achieved is not None and abs(achieved - n) <= CPU_TOL_FRAC * n


def mem_on_target(mib, target):
    return mib is not None and bool(target) and abs(mib - target) <= MEM_TOL_FRAC * target


# --- machines ----------------------------------------------------------------------------------------
def running_machines(lines):
    """From run.sh's machine lines: the mf-* machines that are Running, and how
    many other machines (not named) are Running."""
    named, others = set(), 0
    for line in lines:
        f = line.split()
        if line.startswith("other Lima machines"):
            others = int(f[-2])
        elif len(f) >= 2 and f[1] == "Running":
            named.add(f[0])
    return named, others


def check_machines(rep, plan, r, strict):
    """A step's machine list: nothing outside the slice may run, the load VMs
    must be stopped in the in-VM arm, and the step's target VMs must run in
    the beside arm. strict (a full run): a foreign machine fails; a quick run
    notes it, since quick runs may overlap other slices' quick runs."""
    w, lines = where(r), r.get("lines")

    def finding(msg):
        if strict:
            rep.fail(w, msg)
        else:
            rep.notes.append(f"{w}: {msg}")

    if lines is None:
        finding("Lima's machine list could not be read")
        return
    named, others = running_machines(lines)
    foreign = sorted(named - {plan["restore_vm"], *plan["load_vm_names"]})
    if foreign or others:
        finding(f"other Lima machines were running: {foreign + ([f'{others} not named mf-*'] if others else [])}")
    loads = sorted(named & set(plan["load_vm_names"]))
    if r.get("arm") == "invm" and loads:
        finding(f"load VMs {loads} were running during the in-VM arm")
    if r.get("arm") == "beside":
        down = sorted(set(targets(plan, "beside", r.get("step")) or []) - named)
        if down:
            rep.fail(w, f"the step's load VMs {down} were not running")


# --- the copies ------------------------------------------------------------------------------------
def window(r):
    """The problems with a restore's timed window, and its durations in ms.

    restore-network's pool-mode window: the copy's pool entry is set up, then
    the settle (SETTLE_S of waiting), then t0 (just before the restore command
    starts), the claim of the entry, Firecracker's start, its API socket and
    the loaded snapshot, in that order, before the first answer; and the
    probe's first request goes out only after the claim."""
    p, t, st = r.get("probe") or {}, r.get("times") or {}, r.get("settle") or {}
    entry, claim = r.get("pool_entry") or {}, t.get("claim")
    problems, d = [], {}
    if t.get("steps"):
        problems.append("a pool restore ran setup steps in its window")
    if tuple(s.get("name") for s in entry.get("steps") or []) != REQUIRED_STEPS or entry.get("error"):
        problems.append("its pool entry was not fully set up")
    if not claim:
        problems.append("a pool restore has no claim")
        return problems, None
    chain = [("pool entry set up", entry.get("end_ns")), ("settle start", st.get("start_ns")),
             ("settle end", st.get("end_ns")), ("t0", p.get("t0_mono_ns")),
             ("claim start", claim.get("start_ns")), ("claim end", claim.get("end_ns")),
             ("Firecracker start", t.get("fc_start_ns")), ("API socket", t.get("socket_ns")),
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
    if probe_start < claim["end_ns"]:
        problems.append(f"the probe's first request ({probe_start}) went out before the copy's network was "
                        f"claimed ({claim['end_ns']})")
    if problems:
        return problems, None
    t0, first = p["t0_mono_ns"], p["first_response_mono_ns"]
    d |= {"total_ms": ms(t0, first), "to_fc_start_ms": ms(t0, t["fc_start_ns"]),
          "fc_to_socket_ms": ms(t["fc_start_ns"], t["socket_ns"]), "load_ms": ms(t["socket_ns"], t["loaded_ns"]),
          "to_answer_ms": ms(t["loaded_ns"], first)}
    return [], d


def wrong_state(body, want):
    return not isinstance(body, dict) or body.get("counter") != want.get("counter") \
        or body.get("instance") != want.get("instance")


def check_restore(rep, r, asks):
    """A restore's answer, window and vCPU wait. Returns its durations, or None
    when it did not answer or its window is not valid. asks: the second_ask
    records by the seq of the copy they asked again."""
    p, w, want = r.get("probe") or {}, where(r), r.get("want") or {}
    if not p.get("ok"):
        err = p.get("error") or "no answer"
        ask = asks.get(r.get("seq"))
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
        rep.failed_copies.append(f"{w}: {err}; {again}")
        if r.get("arm") != "warmup":
            rep.slow_copies.append(f"{w}: no answer")
        return None
    if wrong_state(p.get("body"), want):
        rep.fail(w, f"answered with state {p.get('body')!r}, not the snapshot's {want!r}")
    if r.get("pin_held") is False:
        rep.lost_pins.append(f"{w}: the guest's pinned neighbour entry was gone at the first answer")
    elif r.get("pin_held") is not True:
        rep.miss(w, "the guest's pinned neighbour entry was not read")
    problems, d = window(r)
    for msg in problems:
        rep.fail(w, msg)
    if d is None:
        return None
    vcpu = next((t for t in r.get("threads") or [] if t.get("thread") == VCPU_THREAD), None)
    if vcpu is None or not isinstance(vcpu.get("runqueue_wait_ms"), (int, float)):
        rep.miss(w, f"the copy's {VCPU_THREAD!r} thread was not read")
        d["vcpu_wait_ms"] = None
    else:
        d["vcpu_wait_ms"] = vcpu["runqueue_wait_ms"]
    if d["total_ms"] >= SLOW_MS and r.get("arm") != "warmup":
        rep.slow_copies.append(f"{w}: first answer after {d['total_ms']:.0f} ms")
    return d


# --- the load of one step ----------------------------------------------------------------------------
def check_step(rep, plan, arm, step, rep_n, reads, starts, stops, rate):
    """Judges the load of one (arm, step, repeat) and returns its achieved
    figures: {"x": the plotted figure, ...}, or None when it cannot be told.
    reads: {(at, vm): load.py reading}; starts and stops: {vm: load.py output}."""
    w = f"load arm={arm} step={step} rep={rep_n}"
    kind, n = parse_step(step)
    tg = targets(plan, arm, step)
    # (workers, memory %) each target VM's load.json must hold for this step.
    want_load = (0, n) if kind == "mem" else (n, 0) if arm == "invm" else (plan["load_vm_cpus"], 0)
    out = {}
    for vm in readers(plan, arm):
        for at in ("start", "settled", "end"):
            if (at, vm) not in reads:
                rep.fail(w, f"no {at} reading of {vm}")
    if any((at, vm) not in reads for vm in readers(plan, arm) for at in ("start", "settled", "end")):
        return None
    for vm in tg:
        if vm not in starts:
            rep.fail(w, f"no record of the load starting in {vm}")
        st = stops.get(vm)
        if st is None:
            rep.fail(w, f"no record of the load stopping in {vm}")
        elif st.get("still_alive"):
            rep.fail(w, f"load processes {st['still_alive']} in {vm} outlived load.py stop")
    for vm in readers(plan, arm):
        for at in ("start", "settled", "end"):
            r = reads[(at, vm)]
            load = r.get("load")
            if vm not in tg:
                if load is not None:
                    rep.fail(w, f"{vm} holds a load at {at}, which this step does not start")
                continue
            if load is None:
                rep.fail(w, f"{vm} holds no load at {at}")
                continue
            if (load.get("cpu"), load.get("mem_pct")) != want_load:
                rep.fail(w, f"{vm}'s load is {load.get('cpu')} workers and {load.get('mem_pct')}% memory, "
                            f"not step {step}")
            if at != "start":
                dead = [x["pid"] for x in r.get("workers") or [] if not x.get("alive")]
                if r.get("hog") is not None and not r["hog"].get("alive"):
                    dead.append(r["hog"]["pid"])
                if dead:
                    rep.fail(w, f"load processes {dead} in {vm} were dead at {at}")
    # The figure each target VM achieved, alone and beside the series.
    for vm in readers(plan, arm):
        a, s, e = (reads[(at, vm)] for at in ("start", "settled", "end"))
        if vm not in tg:
            if arm == "beside":
                idle = busy_vcpus(a, s)
                if idle > IDLE_MAX_VCPUS:
                    rep.fail(w, f"{vm} holds no load but kept {idle:.2f} vCPUs busy while the load ran alone")
            continue
        if kind == "cpu":
            # In the restore VM the workers' own CPU time is the load (the
            # copies' share is the measured thing); in a load VM, its
            # /proc/stat over everything, as nothing else runs there.
            fig = load_vcpus if arm == "invm" else busy_vcpus
            want = n if arm == "invm" else plan["load_vm_cpus"]
            alone, during = fig(a, s), fig(s, e)
            if not cpu_on_target(alone, want):
                rep.fail(w, f"{vm} achieved {_f(alone)} busy vCPUs alone, not {want} within the tolerance")
            elif not cpu_on_target(during, want):
                rep.off_target.append(f"{w}: {vm} achieved {_f(during)} busy vCPUs during the series, not {want}")
        else:
            target = (s.get("load") or {}).get("mem_target_mib")
            for at, r in (("settled", s), ("end", e)):
                mib = hog_mib(r)
                if mem_on_target(mib, target):
                    continue
                msg = f"{vm}'s hog held {_f(mib)} MiB at {at}, not {target} MiB within the tolerance"
                rep.fail(w, msg) if at == "settled" else rep.off_target.append(f"{w}: {msg}")
    rv = plan["restore_vm"]
    if arm == "invm":
        s, e = reads[("settled", rv)], reads[("end", rv)]
        out["load_vcpus"] = 0.0 if kind != "cpu" else load_vcpus(s, e)
        out["mem_used_pct"] = mem_used_pct(s)
        out["hog_mib"] = hog_mib(s) if kind == "mem" else None
        out["x"] = out["mem_used_pct"] if kind == "mem" else out["load_vcpus"]
        out["panel"] = "invm-mem" if kind == "mem" else "invm-cpu"
    else:
        busy = [busy_vcpus(reads[("settled", vm)], reads[("end", vm)]) for vm in readers(plan, arm)]
        cores = [work_cores(reads[("settled", vm)], reads[("end", vm)], rate) for vm in tg]
        out["load_vm_busy_vcpus"] = sum(busy)
        out["work_cores"] = sum(cores) if None not in cores else None
        out["x"] = out["load_vm_busy_vcpus"]
        out["panel"] = "beside-cpu"
    return out


def _f(v):
    return "none" if v is None else f"{v:.2f}"


def series_figures(rep, r):
    """The restore VM's own figures over a series (its series record's two
    readings): busy and stolen vCPUs, and the pressure shares."""
    a, b = r.get("before"), r.get("after")
    try:
        out = {"busy_vcpus": busy_vcpus(a, b), "steal_vcpus": steal_vcpus(a, b)}
    except (KeyError, TypeError, ZeroDivisionError):
        rep.fail(where(r), "the series record's /proc/stat readings are missing or malformed")
        return None
    for res in ("cpu", "memory", "io"):
        out[f"psi_{res}_some_pct"] = psi_pct(a, b, res)
        if out[f"psi_{res}_some_pct"] is None:
            rep.miss(where(r), f"the restore VM's {res} pressure was not read")
    return out


def host_notes(rep, plan, cfg):
    """States the top step's demand against the host's cores; a quick run, or
    a top step that fits the host, cannot oversubscribe it."""
    host = plan.get("host") or {}
    ncpu, perf, eff = host.get("ncpu"), host.get("perflevel0_logicalcpu"), host.get("perflevel1_logicalcpu")
    if not isinstance(ncpu, int):
        rep.miss("plan", "the host's core count (hw.ncpu) was not read")
        return
    top = max((parse_step(s) or ("", 0))[1] for s in plan["steps"].get("beside") or ["none"])
    vm_cpus = cfg.get("restore_vm_cpus")
    demand = top + (vm_cpus if isinstance(vm_cpus, int) else 0)
    kinds = f"{perf} performance and {eff} efficiency cores" if isinstance(perf, int) else "cores of unknown kind"
    msg = (f"the top beside step asks for {top} load vCPUs plus the restore VM's {vm_cpus}, {demand} in all, "
           f"on a host with {ncpu} cores ({kinds})")
    if demand <= ncpu:
        rep.notes.append(f"{msg}: it cannot oversubscribe the host, so the beside arm shows sharing, not a "
                         f"shortage of cores")
    else:
        rep.notes.append(f"{msg}: it oversubscribes the host by {demand - ncpu}")
    if isinstance(perf, int) and demand > perf:
        rep.notes.append(f"the top step's {demand} vCPUs exceed the {perf} performance cores; macOS places vCPU "
                         f"threads and the run cannot pin them, so some may have run on efficiency cores")


# --- the run -----------------------------------------------------------------------------------------
def planned(plan):
    """Every (arm, step, repeat) the plan makes."""
    return [(arm, step, n) for arm in ARMS for step in plan["steps"].get(arm) or []
            for n in range(1, plan["reps"] + 1)]


def analyse(records):
    """Runs every check over the records; returns the report and the rows
    summarize.py tabulates: per copy (record, durations, step figures), per
    step (key, figures, series figures), and the snapshot records."""
    rep = Report()
    cfg = next((r for r in records if r.get("kind") == "config"), None)
    plan = next((r for r in records if r.get("kind") == "plan"), None)
    if cfg is None or plan is None:
        rep.fail("run", f"no {'config' if cfg is None else 'plan'} record")
        return rep, {}
    if not any(r.get("kind") == "end" for r in records):
        rep.fail("run", "no end record: measure.sh did not finish")
    if not any(r.get("kind") == "snapshot" for r in records):
        rep.fail("run", "no snapshot record")
    strict = not plan.get("quick")
    if cfg.get("copies") != plan.get("copies"):
        rep.fail("run", f"measure.sh made {cfg.get('copies')} copies per series, the plan {plan.get('copies')}")
    keys = planned(plan)
    for arm, step, _ in keys:
        if targets(plan, arm, step) is None:
            rep.fail("plan", f"step {step} cannot be made in the {arm} arm")
            return rep, {}
    has_beside = any(arm == "beside" for arm, _, _ in keys)
    cal = next((r for r in records if r.get("kind") == "calibration"), None)
    rate = ((cal or {}).get("out") or {}).get("rate")
    if has_beside and not (isinstance(rate, (int, float)) and rate > 0):
        rep.fail("calibration", "no work rate of one worker alone")
        rate = None
    host_notes(rep, plan, cfg)

    reads, starts, stops, machines = {}, {}, {}, Counter()
    for r in records:
        k, key = r.get("kind"), (r.get("arm"), r.get("step"), r.get("rep"))
        if k == "load_read":
            reads.setdefault(key, {})[(r.get("at"), r.get("vm"))] = r.get("out") or {}
        elif k == "load_start":
            starts.setdefault(key, {})[r.get("vm")] = r.get("out") or {}
        elif k == "load_stop":
            stops.setdefault(key, {})[r.get("vm")] = r.get("out") or {}
        elif k == "machines":
            machines[key + (r.get("at"),)] += 1
            check_machines(rep, plan, r, strict)

    asks = {r.get("of"): r for r in records if r.get("kind") == "second_ask"}
    series = {(r.get("arm"), r.get("step"), r.get("rep")): r for r in records if r.get("kind") == "series"}
    copies = Counter()
    steps = {}
    for key in keys:
        w = "step arm={} step={} rep={}".format(*key)
        for at in ("before", "after"):
            if machines[key + (at,)] != 1:
                rep.fail(w, f"{machines[key + (at,)]} machine lists {at} the step, 1 expected")
        figs = check_step(rep, plan, *key, reads.get(key, {}), starts.get(key, {}), stops.get(key, {}), rate)
        s = series.get(key)
        if s is None:
            rep.fail(w, "no series record")
        steps[key] = (figs, series_figures(rep, s) if s else None)
    rows = {"restore": [], "steps": steps, "snapshot": [r for r in records if r.get("kind") == "snapshot"]}
    for r in records:
        if r.get("kind") != "restore":
            continue
        key = (r.get("arm"), r.get("step"), r.get("rep"))
        if r.get("arm") != "warmup":
            copies[key] += 1
            if key not in steps:
                rep.fail(where(r), "a copy of a step the plan does not make")
        d = check_restore(rep, r, asks)
        rows["restore"].append((r, d, (steps.get(key) or (None,))[0]))
    for key in keys:
        if copies[key] != plan["copies"]:
            rep.fail("step arm={} step={} rep={}".format(*key), f"{copies[key]} copies, {plan['copies']} expected")
    return rep, rows
