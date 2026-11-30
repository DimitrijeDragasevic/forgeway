"""Keeps Ubuntu's automatic package jobs out of a measurement, and proves the guest's package state did not change
under it (README.md here, "guest-quiet"). Runs in the guest as root, standard library only; guest-quiet.sh pipes it in
on standard input (python3 -I -B - STEP ...), so no slice has to copy it.

  quiet      mask apt-daily.timer, apt-daily-upgrade.timer and unattended-upgrades.service and stop the two timers
             (each exit code checked); wait, killing nothing, up to WAIT_S for an upgrade that runs to end and for
             both timers to be inactive, stopping them again; finish a package change that was cut off (dpkg
             --configure -a, with every service start denied); then require the three units masked, both timers
             inactive, no upgrade running and dpkg's audit empty.
  start ID   wait up to START_WAIT_S for an upgrade that runs to end and for both timers to be inactive; then take
             the start snapshot of run ID and keep it in the guest (STATE/ID.start.json); refuse when a unit is not
             masked, a timer is not inactive, an upgrade is running or a value could not be read.
  end ID     take the end snapshot and compare it with run ID's start snapshot.

Each step prints the reasons it refuses for, one per line, each a fixed identifier and at most a unit name, a path
under /var or a count, and exits 1 when there is one; it prints nothing and exits 0 when there is none. Notes (how
long quiet waited, a package change it finished) go to standard error. A command's error output (systemctl mask's,
say) is passed on to standard error, never dropped.

A snapshot holds the boot id, the sha256 of /var/lib/dpkg/status, the size and modification time of apt's and dpkg's
logs, of unattended-upgrades' logs and of apt's periodic stamps, the state and invocation id of apt-daily.service and
apt-daily-upgrade.service, the unit file state of the three masked units, the ActiveState of the two timers, and the
number of upgrades running. end also
counts the journal lines the two apt services wrote since the start snapshot was taken: a oneshot service that ran and
was unloaded leaves no trace in its unit state, but its lines stay in the journal. A value that could not be read is
None, and it is a reason: a check that cannot see is no pass.

An upgrade is a process whose program or first argument is apt, apt-get, dpkg, unattended-upgrade or apt.systemd.daily
(unattended-upgrade-shutdown, the helper that waits for a shutdown, is none), or one of the two apt services not
inactive.

MF_GUEST_QUIET_ROOT (default /) is the root every path is read under, and MF_GUEST_QUIET_WAIT_S (seconds) replaces
both waits; the offline tests point the root at a scratch folder, shorten the waits and put the stand-ins of
guest-quiet-standins/ first on PATH. In a guest neither is set: sudo and limactl shell pass no environment from the
host.
"""
import glob
import hashlib
import json
import os
import re
import subprocess
import sys
import time

ROOT = os.environ.get("MF_GUEST_QUIET_ROOT") or "/"
UNITS = ("apt-daily.timer", "apt-daily-upgrade.timer", "unattended-upgrades.service")
TIMERS = UNITS[:2]
SERVICES = ("apt-daily.service", "apt-daily-upgrade.service")
UPGRADERS = {"apt", "apt-get", "dpkg", "unattended-upgrade", "apt.systemd.daily"}
BUSY_STATES = {"active", "activating", "deactivating", "reloading"}
# What an upgrade writes: apt's and dpkg's logs, unattended-upgrade's, and the stamps of apt's periodic jobs.
LOGS = ("var/log/apt/history.log", "var/log/apt/term.log", "var/log/dpkg.log",
        "var/log/unattended-upgrades/unattended-upgrades.log",
        "var/log/unattended-upgrades/unattended-upgrades-dpkg.log")
STAMPS = "var/lib/apt/periodic/*"
POLICY = "usr/sbin/policy-rc.d"
STATE = "var/lib/mf-guest-quiet"
RUN_ID = re.compile(r"^[A-Za-z0-9._-]{1,80}$")
WAIT_S = 1800        # how long quiet waits for an upgrade to end and the timers to stop
START_WAIT_S = 300   # how long start waits for the same
if os.environ.get("MF_GUEST_QUIET_WAIT_S"):
    WAIT_S = START_WAIT_S = float(os.environ["MF_GUEST_QUIET_WAIT_S"])
POLL_S = 5


def path(rel):
    return os.path.join(ROOT, rel)


def command(cmd, env=None):
    """(exit, standard output) of cmd, its error output passed on; 127 when it cannot run."""
    try:
        p = subprocess.run(cmd, stdout=subprocess.PIPE, universal_newlines=True, env=env, stdin=subprocess.DEVNULL)
    except OSError as e:
        print(f"guest-quiet: {cmd[0]}: {e.strerror}", file=sys.stderr)
        return 127, ""
    return p.returncode, p.stdout


def processes():
    """(name, arguments) of each process; one that ends while it is read is left out."""
    procs = []
    try:
        pids = [n for n in os.listdir(path("proc")) if n.isdigit()]
    except OSError:
        return procs
    for pid in pids:
        try:
            with open(path(f"proc/{pid}/cmdline"), "rb") as f:
                argv = [a.decode(errors="replace") for a in f.read().split(b"\0") if a]
        except OSError:
            continue
        procs.append(argv)
    return procs


def upgrades():
    """How many upgrades run: processes and apt's two daily services; None when a service's state cannot be read."""
    n = sum(1 for argv in processes() if any(os.path.basename(a) in UPGRADERS for a in argv[:2]))
    for s in SERVICES:
        rc, out = command(["systemctl", "show", "--property=ActiveState", "--value", s])
        if rc != 0 or not out.strip():
            return None
        n += out.strip() in BUSY_STATES
    return n


def unit_file_states():
    """Unit -> its unit file state (masked, enabled, ...), read one unit at a time, so that a unit systemctl does not
    know cannot shift another's answer; None when one cannot be read."""
    states = {}
    for u in UNITS:
        rc, out = command(["systemctl", "show", "--property=UnitFileState", "--value", u])
        if rc != 0:
            return None
        states[u] = out.strip() or "unknown"
    return states


def timer_states():
    """Timer -> its ActiveState, read one timer at a time; None when one cannot be read."""
    states = {}
    for t in TIMERS:
        rc, out = command(["systemctl", "show", "--property=ActiveState", "--value", t])
        if rc != 0 or not out.strip():
            return None
        states[t] = out.strip()
    return states


def timers_active(states):
    return [f"timer_active {t}" for t in TIMERS if states.get(t) != "inactive"]


def stop_timers():
    rc, _ = command(["systemctl", "stop", *TIMERS])
    if rc != 0:
        print(f"guest-quiet: systemctl stop exited {rc}", file=sys.stderr)


def busy():
    """Whether an upgrade runs or a timer is not inactive; what cannot be read is left to the step's own check."""
    states = timer_states()
    return bool(upgrades() or (states is not None and timers_active(states)))


def wait_quiet(limit, stop):
    """Wait, killing nothing, up to limit seconds while busy(); stop the timers again on each poll when stop is set.
    Returns the seconds waited."""
    start = time.monotonic()
    while busy() and time.monotonic() - start < limit:
        time.sleep(max(0, min(POLL_S, limit - (time.monotonic() - start))))
        if stop:
            stop_timers()
    return round(time.monotonic() - start)


def dpkg_unfinished():
    """Whether a package change is left unfinished: dpkg's audit names a package (or cannot run), or its journal of
    updates holds a file."""
    rc, out = command(["dpkg", "--audit"])
    try:
        updates = os.listdir(path("var/lib/dpkg/updates"))
    except FileNotFoundError:
        updates = []
    return rc != 0 or bool(out.strip()) or bool(updates)


def finish_dpkg():
    """dpkg --configure -a, keeping each changed configuration file as it is, with every service start denied
    (policy-rc.d); a policy-rc.d already there stays as it is."""
    policy = path(POLICY)
    made = not os.path.exists(policy)
    if made:
        with open(policy, "w") as f:
            f.write("#!/bin/sh\nexit 101\n")
        os.chmod(policy, 0o755)
    try:
        env = dict(os.environ, DEBIAN_FRONTEND="noninteractive")
        command(["dpkg", "--configure", "-a", "--force-confdef", "--force-confold"], env=env)
    finally:
        if made:
            os.remove(policy)


def not_masked(states):
    return [f"not_masked {u}" for u in UNITS if states.get(u) != "masked"]


def quiet():
    rc, _ = command(["systemctl", "mask", *UNITS])
    if rc != 0:
        print(f"guest-quiet: systemctl mask exited {rc}", file=sys.stderr)
    stop_timers()
    waited = wait_quiet(WAIT_S, stop=True)
    if waited:
        print(f"guest-quiet: waited {waited} s for an upgrade to end and the timers to stop", file=sys.stderr)
    if upgrades() == 0 and dpkg_unfinished():
        finish_dpkg()
        print("guest-quiet: finished a package change that was cut off (dpkg --configure -a)", file=sys.stderr)
    states = unit_file_states()
    reasons = ["unreadable unit_file_states"] if states is None else not_masked(states)
    timers = timer_states()
    reasons += ["unreadable timers"] if timers is None else timers_active(timers)
    n = upgrades()
    if n is None:
        reasons.append("unreadable upgrades")
    elif n:
        reasons.append("apt_busy")
    if dpkg_unfinished():
        reasons.append("dpkg_unfinished")
    return reasons


def sha256(rel):
    h = hashlib.sha256()
    with open(path(rel), "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def apt_files():
    """/-rooted path -> "SIZE MTIME_NS" or "absent", for LOGS and each apt periodic stamp."""
    rels = list(LOGS) + sorted(os.path.relpath(p, ROOT) for p in glob.glob(path(STAMPS)))
    files = {}
    for rel in rels:
        try:
            st = os.stat(path(rel))
            files["/" + rel] = f"{st.st_size} {st.st_mtime_ns}"
        except FileNotFoundError:
            files["/" + rel] = "absent"
    return files


def services():
    """Service -> "STATE INVOCATION_ID ACTIVE_ENTER" of the two apt services; a new invocation id means one ran."""
    out = {}
    for s in SERVICES:
        rc, text = command(["systemctl", "show", "-p", "ActiveState,InvocationID,ActiveEnterTimestampMonotonic", s])
        if rc != 0:
            raise RuntimeError(f"systemctl show {s} exited {rc}")
        kv = dict(line.split("=", 1) for line in text.splitlines() if "=" in line)
        out[s] = " ".join(kv.get(k) or "-" for k in ("ActiveState", "InvocationID", "ActiveEnterTimestampMonotonic"))
    return out


def snapshot():
    s = {"time": int(time.time())}

    def take(key, fn):
        try:
            s[key] = fn()
        except Exception:
            s[key] = None
    take("boot_id", lambda: open(path("proc/sys/kernel/random/boot_id")).read().strip() or None)
    take("dpkg_status_sha256", lambda: sha256("var/lib/dpkg/status"))
    take("apt_files", apt_files)
    take("services", services)
    s["unit_file_states"] = unit_file_states()
    s["timers"] = timer_states()
    s["upgrades"] = upgrades()
    return s


FIELDS = ("boot_id", "dpkg_status_sha256", "apt_files", "services", "unit_file_states", "timers", "upgrades")


def snapshot_problems(s):
    """The reasons a snapshot is no state to measure in: a value not read, a unit not masked, a timer not inactive,
    an upgrade running."""
    out = [f"unreadable {k}" for k in FIELDS if s.get(k) is None]
    if s.get("unit_file_states") is not None:
        out += not_masked(s["unit_file_states"])
    if s.get("timers") is not None:
        out += timers_active(s["timers"])
    if s.get("upgrades"):
        out.append("apt_running")
    return out


def journal_lines(since):
    """The journal lines the two apt services wrote from `since` (whole seconds since the epoch) on; None when the
    journal could not be read."""
    rc, out = command(["journalctl", "-q", "--no-pager", "-o", "cat", f"--since=@{since}",
                       *[a for s in SERVICES for a in ("-u", s)]])
    if rc != 0:
        return None
    return len([line for line in out.splitlines() if line.strip()])


def compare(a, b, journal):
    """The reasons the end snapshot b is not the guest of the start snapshot a; [] when the package state is the
    same. journal: journal_lines since a's time."""
    out = snapshot_problems(b)
    if journal is None:
        out.append("unreadable journal")
    elif journal:
        out.append(f"apt_journal {journal}")
    bad = {k for k in FIELDS if a.get(k) is None or b.get(k) is None}
    if "dpkg_status_sha256" not in bad and a["dpkg_status_sha256"] != b["dpkg_status_sha256"]:
        out.append("packages_changed")
    if "apt_files" not in bad:
        fa, fb = a["apt_files"], b["apt_files"]
        for p in sorted(set(fa) | set(fb)):
            was, now = fa.get(p, "absent"), fb.get(p, "absent")
            # logrotate moves a log away or leaves it empty: a log rotated and not written since is no change
            rotated = p.startswith("/var/log/") and was != "absent" and (now == "absent" or now.startswith("0 "))
            if was != now and not rotated:
                out.append(f"apt_log_changed {p}")
    # after a reboot every service has a new invocation id or none; the journal still shows a run
    same_boot = "boot_id" not in bad and a["boot_id"] == b["boot_id"]
    if same_boot and "services" not in bad:
        for s in SERVICES:
            if a["services"].get(s, "").split()[1:2] != b["services"].get(s, "").split()[1:2]:
                out.append(f"apt_job_ran {s}")
    return out


def state_file(run_id):
    return path(f"{STATE}/{run_id}.start.json")


def start(run_id):
    waited = wait_quiet(START_WAIT_S, stop=False)
    if waited:
        print(f"guest-quiet: waited {waited} s for an upgrade to end and the timers to stop", file=sys.stderr)
    s = snapshot()
    os.makedirs(path(STATE), exist_ok=True)
    with open(state_file(run_id), "w") as f:
        json.dump(s, f, indent=1, sort_keys=True)
    return snapshot_problems(s)


def end(run_id):
    try:
        with open(state_file(run_id)) as f:
            a = json.load(f)
    except (OSError, ValueError):
        return ["no_start_snapshot"]
    b = snapshot()
    try:
        with open(path(f"{STATE}/{run_id}.end.json"), "w") as f:
            json.dump(b, f, indent=1, sort_keys=True)
    except OSError:
        pass
    return compare(a, b, journal_lines(a.get("time")) if isinstance(a.get("time"), int) else None)


def main(argv):
    args = argv[1:]
    if args == ["quiet"]:
        reasons = quiet()
    elif len(args) == 2 and args[0] in ("start", "end") and RUN_ID.match(args[1]):
        reasons = start(args[1]) if args[0] == "start" else end(args[1])
    else:
        print("usage: guest-quiet.py quiet | start ID | end ID (ID: letters, digits, . _ -)", file=sys.stderr)
        return 2
    for r in reasons:
        print(r)
    return 1 if reasons else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
