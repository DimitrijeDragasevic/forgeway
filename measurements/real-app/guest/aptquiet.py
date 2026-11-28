"""Keeps Ubuntu's own package upgrades out of a run, and reads the guest's state that
run.sh compares between the stage's start and its end (README, "Ubuntu's own upgrades").

  aptquiet.py quiet   masks apt-daily.timer, apt-daily-upgrade.timer and
                      unattended-upgrades.service and stops the two timers; waits, killing
                      nothing, up to WAIT_S for an upgrade that runs to end; finishes a
                      package change that was cut off (dpkg --configure -a, with services'
                      starts denied); then requires the three units masked, no upgrade
                      running and dpkg's audit empty. Prints one line of counts, then each
                      reason it fails for, one per line (not_masked, apt_busy,
                      dpkg_unfinished), and exits 1 if there is one.
  aptquiet.py guard   prints the guest's state, one fact per line: "boot ID", "dpkg HASH"
                      (sha256 of dpkg's status file), "apt N" (upgrades running) and
                      "postgres PID:START" for each PostgreSQL postmaster (START in clock
                      ticks after boot); a fact it cannot read is "unreadable".

An upgrade is a process whose program or first argument is apt, apt-get, dpkg,
unattended-upgrade or apt.systemd.daily (unattended-upgrade-shutdown, the helper that
waits for the shutdown, is none), or apt-daily.service or apt-daily-upgrade.service not
inactive.
"""
import hashlib
import os
import subprocess
import sys
import time

ROOT = "/"   # the machine's root; the tests point it at a scratch folder
UNITS = ("apt-daily.timer", "apt-daily-upgrade.timer", "unattended-upgrades.service")
TIMERS = UNITS[:2]
SERVICES = ("apt-daily.service", "apt-daily-upgrade.service")
UPGRADERS = {"apt", "apt-get", "dpkg", "unattended-upgrade", "apt.systemd.daily"}
BUSY_STATES = {"active", "activating", "deactivating", "reloading"}
POLICY = "usr/sbin/policy-rc.d"
WAIT_S = 1800   # how long quiet waits for an upgrade to end
POLL_S = 5


def path(rel):
    return os.path.join(ROOT, rel)


def command(cmd, env=None):
    """(exit, standard output) of cmd; 127 when it cannot run."""
    try:
        p = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                           universal_newlines=True, env=env)
    except OSError:
        return 127, ""
    return p.returncode, p.stdout


def processes():
    """(pid, name, parent pid, start ticks, arguments) of each process; one that ends
    while it is read is left out."""
    procs = []
    try:
        pids = [n for n in os.listdir(path("proc")) if n.isdigit()]
    except OSError:
        return procs
    for pid in pids:
        try:
            with open(path(f"proc/{pid}/stat")) as f:
                stat = f.read()
            with open(path(f"proc/{pid}/cmdline"), "rb") as f:
                argv = [a.decode(errors="replace") for a in f.read().split(b"\0") if a]
        except OSError:
            continue
        # The name is in parentheses and may hold any character; the fields after it
        # are the stat's from its third (state) on, so the parent's is [1], the start [19].
        fields = stat[stat.rindex(")") + 2:].split()
        procs.append((int(pid), stat[stat.index("(") + 1:stat.rindex(")")], int(fields[1]), fields[19], argv))
    return procs


def upgrades(procs=None):
    """How many upgrades run: processes and apt's two daily services."""
    procs = processes() if procs is None else procs
    n = sum(1 for p in procs if any(os.path.basename(a) in UPGRADERS for a in p[4][:2]))
    for s in SERVICES:
        n += command(["systemctl", "is-active", s])[1].strip() in BUSY_STATES
    return n


def dpkg_unfinished():
    """Whether a package change is left unfinished: dpkg's audit names a package (or
    cannot run), or its journal of updates holds a file."""
    rc, out = command(["dpkg", "--audit"])
    try:
        updates = os.listdir(path("var/lib/dpkg/updates"))
    except FileNotFoundError:
        updates = []
    return rc != 0 or bool(out.strip()) or bool(updates)


def finish_dpkg():
    """dpkg --configure -a, keeping each changed configuration file as it is, with every
    service start denied (policy-rc.d, as setup.sh does); a policy-rc.d already there
    stays as it is."""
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


def quiet():
    command(["systemctl", "mask", *UNITS])
    command(["systemctl", "stop", *TIMERS])
    start = time.monotonic()
    while upgrades() and time.monotonic() - start < WAIT_S:
        time.sleep(POLL_S)
    waited = round(time.monotonic() - start)
    finished = 0
    if not upgrades() and dpkg_unfinished():
        finish_dpkg()
        finished = 1
    masked = sum(command(["systemctl", "show", "--property=UnitFileState", "--value", u])[1].strip() == "masked"
                 for u in UNITS)
    reasons = []
    if masked < len(UNITS):
        reasons.append("not_masked")
    if upgrades():
        reasons.append("apt_busy")
    if dpkg_unfinished():
        reasons.append("dpkg_unfinished")
    print(f"upgrades: units masked {masked} of {len(UNITS)}, waited {waited} s, dpkg finished {finished}")
    for r in reasons:
        print(r)
    return 1 if reasons else 0


def read_text(rel):
    try:
        with open(path(rel)) as f:
            return f.read().strip() or "unreadable"
    except OSError:
        return "unreadable"


def guard():
    procs = processes()
    print("boot", read_text("proc/sys/kernel/random/boot_id"))
    try:
        with open(path("var/lib/dpkg/status"), "rb") as f:
            print("dpkg", hashlib.sha256(f.read()).hexdigest())
    except OSError:
        print("dpkg unreadable")
    print("apt", upgrades(procs))
    # A postmaster is a postgres process whose parent is not one; its backends are.
    names = {p[0]: p[1] for p in procs}
    for pid, name, ppid, start, _ in sorted(procs):
        if name == "postgres" and names.get(ppid) != "postgres":
            print("postgres", f"{pid}:{start}")
    return 0


def main(argv):
    if argv[1:] == ["quiet"]:
        return quiet()
    if argv[1:] == ["guard"]:
        return guard()
    print("usage: aptquiet.py quiet|guard", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
