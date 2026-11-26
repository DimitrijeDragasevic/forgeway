"""Checks on the raw records of the restore-load measurement: samples.jsonl
(measure.sh, in the restore VM) and load.jsonl (run.sh, on the host).

analyse(records) sorts what it finds into these kinds:

- failed checks: something that makes the run untrustworthy (a load that
  missed its step while it ran alone, a load process that died, a VM busy
  with work that is not its load, another machine running beside the
  measurement, a cold page cache before a series, a calibration that drifted,
  host cores that changed, a timed window that does not hold what it claims,
  a copy that answers with the wrong state, a step whose copies' vCPU wait is
  missing too often, a missing record). summarize.py exits 1 when there is
  one, and run.sh then rejects the run.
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
  vCPU thread at its first answer, a pressure figure, a worker's work count,
  the host's busy share or core kinds). Counted and listed, never failed.
- notes: facts the reader must have to read the plot (the beside arm's
  measured demand against the host's cores; a quick run's machine findings).

The load of a step is judged twice, from load.py readings taken at three
moments (load.jsonl load_read records): "start" (just after the load
started), "settled" (LOAD_SETTLE_S later, the load alone) and "end" (after the
series). The start-to-settled window is the load alone and must hit its
target within the tolerance below, or the run fails: a step that did not
apply its load says nothing about that load. In that window every VM of the
arm must also be idle apart from its load. The settled-to-end window holds
the series; a figure off target there is counted (off target).

The guest's figures cannot show contention for the host's cores: a vCPU
thread that macOS holds off is neither busy nor waiting in the guest's
accounting (vz reports no steal). The host's own busy share and load average
over each series (host_cpu records) are the beside arm's contention measure.
The work rate against each load VM's calibration gives the host cores the
load's work came to: a measured outcome that falls with contention, clock
speed and efficiency-core placement alike, not the host share the load got.

Every duration is a difference of CLOCK_MONOTONIC readings in ns: mftool's
for the copies, load.py's (the reading VM's clock) for the load."""
import statistics
from collections import Counter, defaultdict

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
# Every VM of a step must be idle apart from its load while the load runs
# alone: at most this many busy vCPUs of other work. Above it, the step's
# load is not the only load.
IDLE_MAX_VCPUS = 0.25
# A load VM's work rate alone, calibrated at the start and at the end of the
# beside arm (the median of the plan's calibrate_samples at each end), may
# move by at most this share of the start rate. A larger drift means the
# host's clock or core placement changed under the arm, and the work rate no
# longer converts to host cores.
CAL_DRIFT_MAX_FRAC = 0.10
# Before each series measure.sh reads the snapshot files and the rootfs once
# through; each must then be at least this share resident in the page cache,
# so no series starts with a cache the step before left cold. In a memory
# step the load itself may evict them; there the share is noted, not failed.
RESIDENT_MIN_FRAC = 0.99
# The vCPU thread's wait is read right after the first answer. A reading that
# began more than this long after the answer holds wait from after it, so it
# is counted as missing rather than used. The probe reads within a fraction
# of a millisecond, so 2 ms leaves it room without letting much later wait in.
VCPU_READ_LAG_MAX_MS = 2.0
# A step whose answered copies miss their vCPU wait more often than this share
# (over all its repeats) fails: its wait figures would stand on the copies
# that happened to be read in time, not on the step.
VCPU_MISSING_MAX_FRAC = 0.10
# The vCPU wait shares summarize.py reports per step, in ms.
WAIT_LINES_MS = (1, 10, 100)
# /proc/stat's fields that count a CPU as busy. steal is time the hypervisor
# gave to someone else, so it is reported apart (Apple's vz reports none).
BUSY_FIELDS = ("user", "nice", "system", "irq", "softirq")
VCPU_THREAD = "fc_vcpu 0"
HOST_CORES = ("ncpu", "perflevel0_logicalcpu", "perflevel1_logicalcpu")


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


def _num(v):
    return isinstance(v, (int, float)) and not isinstance(v, bool)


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
    """The VMs read at each step: the restore VM, and in the beside arm every load VM."""
    return [plan["restore_vm"]] + ([] if arm == "invm" else list(plan["load_vm_names"]))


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


def hog_vcpus(a, b):
    """The memory hog's CPU time between a and b in vCPUs: 0 without a hog,
    None when it was not alive and readable in both."""
    ha, hb = a.get("hog"), b.get("hog")
    if ha is None and hb is None:
        return 0.0
    if not (ha and hb and ha.get("alive") and hb.get("alive") and isinstance(ha.get("cpu_ticks"), int)
            and isinstance(hb.get("cpu_ticks"), int)):
        return None
    return (hb["cpu_ticks"] - ha["cpu_ticks"]) / a["clk_tck"] / _dt_s(a, b)


def other_vcpus(a, b):
    """A VM's busy vCPUs between a and b that are not its load's processes,
    or None when the load's own CPU time could not be read."""
    lv, hv = load_vcpus(a, b), hog_vcpus(a, b)
    if lv is None or hv is None:
        return None
    return busy_vcpus(a, b) - lv - hv


def work_cores(a, b, rate):
    """The work the workers did between a and b over one worker's calibrated
    rate alone: the host cores the load's work came to, a measured outcome
    that falls with contention, clock speed and core kind alike (the guest's
    own accounting sees none of them). None without a rate or a count."""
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


def mean_of(*values):
    """The mean of values, or None when one is missing."""
    return None if any(v is None for v in values) else sum(values) / len(values)


def cpu_on_target(achieved, n):
    return achieved is not None and abs(achieved - n) <= CPU_TOL_FRAC * n


def mem_on_target(mib, target):
    return mib is not None and bool(target) and abs(mib - target) <= MEM_TOL_FRAC * target


# --- machines ----------------------------------------------------------------------------------------
def running_machines(lines):
    """From run.sh's machine lines: the mf-* machines that are Running, how
    many other Lima machines (not named) are Running, and how many VM
    processes run on the host that Lima does not list (None: not counted)."""
    named, others, host_vms = set(), 0, None
    for line in lines:
        f = line.split()
        if line.startswith("other Lima machines"):
            others = int(f[-2])
        elif line.startswith("VM processes on the host"):
            host_vms = int(line.split(": ", 1)[1].split(",")[0])
        elif len(f) >= 2 and f[1] == "Running":
            named.add(f[0])
    return named, others, host_vms


def check_machines(rep, plan, r, strict):
    """A step's machine list: nothing outside the slice may run (a Lima
    machine, or a VM process Lima does not list), the load VMs must be stopped
    in the in-VM arm, and the step's target VMs must run in the beside arm.
    strict (a full run): a foreign machine fails; a quick run notes it, since
    quick runs may overlap other slices' quick runs."""
    w, lines = where(r), r.get("lines")

    def finding(msg):
        if strict:
            rep.fail(w, msg)
        else:
            rep.notes.append(f"{w}: {msg}")

    if lines is None:
        finding("the machine list (Lima's list and the host's VM processes) could not be read")
        return
    named, others, host_vms = running_machines(lines)
    foreign = sorted(named - {plan["restore_vm"], *plan["load_vm_names"]})
    if others:
        foreign.append(f"{others} Lima machines not named mf-*")
    if host_vms:
        foreign.append(f"{host_vms} VM processes Lima does not list")
    if foreign:
        finding(f"other machines were running: {foreign}")
    if host_vms is None:
        finding("the host's VM processes were not counted")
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


def vcpu_wait(rep, r, w):
    """The copy's vCPU run-queue wait up to its first answer, from the probe's
    thread reading at the first answer: (wait ms, read lag ms). A reading
    taken before the first answer or after the probe ended fails (it is not
    the first answer's); one without the vCPU thread, or that began more than
    VCPU_READ_LAG_MAX_MS after the answer, is a missing reading (None)."""
    p = r.get("probe") or {}
    t = p.get("threads_at_first_answer")
    if not isinstance(t, dict):
        rep.miss(w, f"the copy's {VCPU_THREAD!r} thread was not read at its first answer")
        return None, None
    first, end = p.get("first_response_mono_ns"), p.get("end_mono_ns")
    rs, re_ = t.get("read_start_mono_ns"), t.get("read_end_mono_ns")
    if not all(isinstance(v, int) for v in (first, end, rs, re_)):
        rep.fail(w, "the thread reading at the first answer has no time")
        return None, None
    if rs < first or re_ > end or re_ < rs:
        rep.fail(w, f"the thread reading ({rs}..{re_}) is not between the first answer ({first}) and the probe's "
                    f"end ({end})")
        return None, None
    lag = ms(first, rs)
    vcpu = next((x for x in t.get("threads") or [] if x.get("thread") == VCPU_THREAD), None)
    if t.get("error") or vcpu is None or not _num(vcpu.get("runqueue_wait_ms")):
        why = t.get("error") or f"no {VCPU_THREAD!r} thread"
        rep.miss(w, f"the copy's {VCPU_THREAD!r} thread was not read at its first answer ({why})")
        return None, lag
    if lag > VCPU_READ_LAG_MAX_MS:
        rep.miss(w, f"the copy's {VCPU_THREAD!r} thread was read {lag:.1f} ms after its first answer, more than "
                    f"{VCPU_READ_LAG_MAX_MS} ms")
        return None, lag
    return vcpu["runqueue_wait_ms"], lag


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
    d["vcpu_wait_ms"], d["vcpu_read_lag_ms"] = vcpu_wait(rep, r, w)
    if d["total_ms"] >= SLOW_MS and r.get("arm") != "warmup":
        rep.slow_copies.append(f"{w}: first answer after {d['total_ms']:.0f} ms")
    return d


# --- the load of one step ----------------------------------------------------------------------------
def check_step(rep, plan, arm, step, rep_n, reads, starts, stops, rates):
    """Judges the load of one (arm, step, repeat) and returns its achieved
    figures: {"x": the plotted figure, ...}, or None when it cannot be told.
    reads: {(at, vm): load.py reading}; starts and stops: {vm: load.py output};
    rates: {load VM: one worker's calibrated work rate alone}."""
    w = f"load arm={arm} step={step} rep={rep_n}"
    kind, n = parse_step(step)
    tg = targets(plan, arm, step)
    rv = plan["restore_vm"]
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
    # Every VM of the arm, alone: busy with nothing but its load.
    others = {}
    for vm in readers(plan, arm):
        a, s = reads[("start", vm)], reads[("settled", vm)]
        other = other_vcpus(a, s)
        others[vm] = other
        if other is None:
            if vm in tg:
                rep.miss(w, f"{vm}'s load processes' CPU time was not read, so its other work is not known")
            continue
        if other > IDLE_MAX_VCPUS:
            what = "holds no load but" if vm not in tg else "besides its load,"
            rep.fail(w, f"{vm} {what} kept {other:.2f} vCPUs busy while the load ran alone (at most "
                        f"{IDLE_MAX_VCPUS})")
    # The figure each target VM achieved, alone and beside the series.
    for vm in tg:
        a, s, e = (reads[(at, vm)] for at in ("start", "settled", "end"))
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
    out["restore_other_vcpus"] = others.get(rv)
    if arm == "invm":
        s, e = reads[("settled", rv)], reads[("end", rv)]
        out["load_vcpus"] = 0.0 if kind != "cpu" else load_vcpus(s, e)
        # Memory is read over the series: the mean of the settled and end readings.
        out["mem_used_pct"] = mean_of(mem_used_pct(s), mem_used_pct(e))
        out["hog_mib"] = mean_of(hog_mib(s), hog_mib(e)) if kind == "mem" else None
        # The CPU panel's figure is everything but the copies: the load's
        # workers over the series plus the VM's other work measured alone, so
        # the none step stands at what the VM did without a load.
        cpu_x = None if out["load_vcpus"] is None or others.get(rv) is None else out["load_vcpus"] + others[rv]
        out["x"] = out["mem_used_pct"] if kind == "mem" else cpu_x
        out["panel"] = "invm-mem" if kind == "mem" else "invm-cpu"
    else:
        # The beside arm's x is the load's achieved demand: the busy vCPUs
        # the load VMs' guests counted over the series. Each target VM's work
        # rate over its own calibrated rate is the host cores the load's work
        # came to, a measured outcome that falls with contention, clock speed
        # and efficiency-core placement alike.
        busy = [busy_vcpus(reads[("settled", vm)], reads[("end", vm)]) for vm in plan["load_vm_names"]]
        cores = []
        for vm in tg:
            c = work_cores(reads[("settled", vm)], reads[("end", vm)], rates.get(vm))
            if c is None and rates.get(vm):
                rep.miss(w, f"{vm}'s workers' work count was not read")
            cores.append(c)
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


def host_figures(rep, plan, key, r):
    """The host's figures over one series (its host_cpu record): busy share
    (mean and max of top's one-second samples) and load averages. The host's
    cores must be those of the plan."""
    w = "step arm={} step={} rep={}".format(*key)
    if r is None:
        rep.fail(w, "no host_cpu record")
        return None
    out = {}
    cores, host = r.get("cores") or {}, plan.get("host") or {}
    if any(cores.get(k) != host.get(k) for k in HOST_CORES):
        rep.fail(w, f"the host's cores read {cores} at this step, {host} at the start")
    busy = r.get("busy_pct")
    if not busy or not all(_num(b) for b in busy):
        rep.miss(w, "the host's CPU busy share was not read during the series")
    else:
        out["host_busy_pct"] = statistics.fmean(busy)
        out["host_busy_pct_max"] = max(busy)
        if isinstance(host.get("ncpu"), int):
            out["host_busy_cores"] = out["host_busy_pct"] / 100 * host["ncpu"]
    for at in ("before", "after"):
        la = r.get(f"loadavg_{at}")
        if isinstance(la, list) and la and _num(la[0]):
            out[f"loadavg_1m_{at}"] = la[0]
        else:
            rep.miss(w, f"the host's load average was not read {at} the series")
    return out


def cache_figures(rep, key, r):
    """A series' page-cache residency (its cache record): the smallest
    resident share of the snapshot files and the rootfs."""
    w = "step arm={} step={} rep={}".format(*key)
    if r is None:
        rep.fail(w, "no cache record")
        return None
    files = r.get("files")
    if not isinstance(files, list) or not files or any(not _num(f.get("resident_frac")) for f in files):
        rep.miss(w, "the page-cache residency of the snapshot files was not read")
        return None
    low = min(files, key=lambda f: f["resident_frac"])
    if low["resident_frac"] < RESIDENT_MIN_FRAC:
        msg = (f"{low.get('path')} was {low['resident_frac'] * 100:.1f}% in the page cache before the series, "
               f"under {RESIDENT_MIN_FRAC * 100:g}%")
        if (parse_step(key[1]) or ("",))[0] == "mem":
            rep.notes.append(f"{w}: {msg} (the memory load evicts it)")
        else:
            rep.fail(w, msg)
    return {"cache_min_frac": low["resident_frac"]}


def calibrations(rep, plan, records):
    """Each load VM's work rate alone: the plan's calibrate_samples of it at
    the start and at the end of the beside arm, each end judged by its median,
    so one disturbed sample moves nothing; the drift between the two medians
    may be at most CAL_DRIFT_MAX_FRAC. Returns ({vm: mean of the two
    medians}, {vm: drift})."""
    n = plan.get("calibrate_samples")
    if not isinstance(n, int) or isinstance(n, bool) or n < 1:
        rep.fail("plan", f"calibrate_samples is {n!r}, not a count")
        return {}, {}
    found = {}
    for r in records:
        if r.get("kind") == "calibration":
            rate = (r.get("out") or {}).get("rate")
            found.setdefault((r.get("vm"), r.get("at")), []).append(rate)
    rates, drifts = {}, {}
    for vm in plan["load_vm_names"]:
        med = {}
        for at in ("start", "end"):
            got = found.get((vm, at), [])
            ok = [v for v in got if _num(v) and v > 0]
            if len(got) != n or len(ok) != n:
                rep.fail("calibration", f"{len(ok)} of {n} work rates of one worker alone read in {vm} at the "
                                        f"{at} of the beside arm ({len(got)} recorded)")
            else:
                med[at] = statistics.median(ok)
        if len(med) < 2:
            continue
        a, b = med["start"], med["end"]
        drifts[vm] = abs(b - a) / a
        rates[vm] = (a + b) / 2
        if drifts[vm] > CAL_DRIFT_MAX_FRAC:
            rep.fail("calibration", f"{vm}'s work rate alone moved {drifts[vm] * 100:.1f}% from the start of the "
                                    f"beside arm to its end ({a:.0f} to {b:.0f}), more than "
                                    f"{CAL_DRIFT_MAX_FRAC * 100:g}%")
    return rates, drifts


def check_orders(rep, plan, records):
    """Each repeat of each arm ran its steps in a recorded order that holds
    every step of the plan once."""
    orders = {(r.get("arm"), r.get("rep")): r for r in records if r.get("kind") == "order"}
    for arm in ARMS:
        steps = plan["steps"].get(arm) or []
        if not steps:
            continue
        for n in range(1, plan["reps"] + 1):
            o = orders.get((arm, n))
            if o is None:
                rep.fail("order", f"no step order recorded for arm={arm} rep={n}")
            elif sorted(o.get("steps") or []) != sorted(steps) or not isinstance(o.get("seed"), int):
                rep.fail("order", f"arm={arm} rep={n} ran {o.get('steps')} (seed {o.get('seed')}), not the plan's "
                                  f"steps {steps} once each")


def host_notes(rep, plan, steps):
    """States the beside arm's largest measured demand on the host (the load
    VMs' busy vCPUs plus the restore VM's over the same series) against the
    host's cores, with the host's own busy share over that series beside it.
    The claims stop at what those figures show."""
    host = plan.get("host") or {}
    ncpu, perf, eff = (host.get(k) for k in HOST_CORES)
    if not isinstance(ncpu, int):
        rep.miss("plan", "the host's core count (hw.ncpu) was not read")
    if not isinstance(perf, int) or not isinstance(eff, int):
        rep.miss("plan", "the host's performance and efficiency core counts (hw.perflevel0/1.logicalcpu) were "
                         "not read")
    top = None
    for key, (figs, ser, hostf) in steps.items():
        if key[0] != "beside" or not figs or not ser or figs.get("load_vm_busy_vcpus") is None:
            continue
        d = figs["load_vm_busy_vcpus"] + ser["busy_vcpus"]
        if top is None or d > top[0]:
            top = (d, key, figs["load_vm_busy_vcpus"], ser["busy_vcpus"], hostf or {})
    if top is None or not isinstance(ncpu, int):
        return
    d, key, load, own, hostf = top
    kinds = f"{perf} performance and {eff} efficiency" if isinstance(perf, int) and isinstance(eff, int) else \
        "of unread kinds"
    hb = hostf.get("host_busy_pct")
    hs = (f"; over that series top showed the host's CPUs {hb:.0f}% busy, about {hostf['host_busy_cores']:.1f} of "
          f"its cores" if hb is not None and "host_busy_cores" in hostf else
          "; the host's busy share over that series was not read")
    msg = (f"the beside arm's largest measured demand was {d:.2f} busy vCPUs (the load VMs' {load:.2f} plus the "
           f"restore VM's {own:.2f}, step {key[1]} rep {key[2]}) on a host with {ncpu} cores ({kinds}){hs}")
    if d > ncpu:
        rep.notes.append(f"{msg}. The guests counted more busy vCPUs than the host has cores, so some vCPUs were "
                         f"held off a core part of the time they counted as busy")
    else:
        rep.notes.append(f"{msg}. It stayed within the host's cores; that alone does not show that no vCPU "
                         f"waited for a core, since macOS places the threads and other host work shares the cores")
    if isinstance(perf, int) and d > perf:
        rep.notes.append(f"that demand exceeds the {perf} performance cores, so on average some busy vCPUs ran on "
                         f"efficiency cores or shared a core; the run cannot pin them or tell which, and work rate "
                         f"also falls with a core's kind and clock")


# --- the run -----------------------------------------------------------------------------------------
def planned(plan):
    """Every (arm, step, repeat) the plan makes."""
    return [(arm, step, n) for arm in ARMS for step in plan["steps"].get(arm) or []
            for n in range(1, plan["reps"] + 1)]


def analyse(records):
    """Runs every check over the records; returns the report and the rows
    summarize.py tabulates: per copy (record, durations, step figures), per
    step (key: (load figures, series figures, host and cache figures)), the
    load VMs' mean calibrated rates and their drifts, and the snapshot
    records."""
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
    rates, drifts = calibrations(rep, plan, records) if has_beside else ({}, {})
    check_orders(rep, plan, records)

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

    def by_key(kind):
        return {(r.get("arm"), r.get("step"), r.get("rep")): r for r in records if r.get("kind") == kind}

    asks = {r.get("of"): r for r in records if r.get("kind") == "second_ask"}
    series, host_cpu, cache = by_key("series"), by_key("host_cpu"), by_key("cache")
    copies = Counter()
    waits = defaultdict(list)  # (arm, step): per answered copy, whether its vCPU wait is missing
    steps = {}
    for key in keys:
        w = "step arm={} step={} rep={}".format(*key)
        for at in ("before", "after"):
            if machines[key + (at,)] != 1:
                rep.fail(w, f"{machines[key + (at,)]} machine lists {at} the step, 1 expected")
        figs = check_step(rep, plan, *key, reads.get(key, {}), starts.get(key, {}), stops.get(key, {}), rates)
        s = series.get(key)
        if s is None:
            rep.fail(w, "no series record")
        extra = (host_figures(rep, plan, key, host_cpu.get(key)) or {}) | (cache_figures(rep, key, cache.get(key))
                                                                            or {})
        steps[key] = (figs, series_figures(rep, s) if s else None, extra)
    host_notes(rep, plan, steps)
    rows = {"restore": [], "steps": steps, "calibration_rate": rates, "calibration_drift": drifts,
            "snapshot": [r for r in records if r.get("kind") == "snapshot"]}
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
        if d is not None and r.get("arm") != "warmup":
            waits[key[:2]].append(d["vcpu_wait_ms"] is None)
    for key in keys:
        if copies[key] != plan["copies"]:
            rep.fail("step arm={} step={} rep={}".format(*key), f"{copies[key]} copies, {plan['copies']} expected")
    for (arm, step), missed in waits.items():
        if sum(missed) > VCPU_MISSING_MAX_FRAC * len(missed):
            rep.fail(f"step arm={arm} step={step}", f"the vCPU wait is missing for {sum(missed)} of its "
                                                    f"{len(missed)} answered copies, more than "
                                                    f"{VCPU_MISSING_MAX_FRAC * 100:g}%")
    return rep, rows
