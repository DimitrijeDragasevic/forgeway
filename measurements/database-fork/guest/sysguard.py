"""The guest system must not change under a run: no reboot, no package change, no restart of a service the subjects
depend on. Ubuntu's apt-daily-upgrade.timer runs unattended-upgrade, which upgrades packages and, through needrestart,
restarts services (postgres, docker) in the middle of a measurement. run.sh masks the timers in provisioning; this
module proves, per subject, that nothing of the kind happened anyway (README.md "Guest system").

  sysguard.py snap FILE     write a snapshot of the guest system to FILE (JSON)
  sysguard.py start FILE    the reasons the snapshot in FILE is no place to start a run (an apt or dpkg process
                            running), one per line; exit 1 when there is one
  sysguard.py compare A B   the reasons snapshot B (end) differs from A (start), one per line; exit 1 when there is one

A snapshot holds the boot id, the sha256 of /var/lib/dpkg/status, the state, start time and invocation id of each
systemd unit in UNITS and each postgresql* unit, the start time of each postgres server (a postgres process whose
parent is not postgres), the start time of each running container, and the apt and dpkg processes running (not the
unattended-upgrade-shutdown helper, which always runs). A value
that could not be read is None, and compare names it as a reason: a guard that cannot see is not a pass.
Standard library only: run.sh runs it before and after the guest's own code."""
import hashlib
import json
import os
import subprocess
import sys

# the units needrestart would restart under a run, and the one the run reads its oom-kills from
UNITS = ("containerd.service", "docker.service", "postgresql.service", "systemd-journald.service")
PKG_PROCS = {"apt", "apt-get", "aptitude", "dpkg", "dpkg-deb", "unattended-upgr", "apt.systemd.dai", "needrestart"}
# unattended-upgrades.service keeps this helper running at all times (it only waits for a shutdown, masked or not), and
# its process name is unattended-upgr too: it is told apart by its command line and is no upgrade
SHUTDOWN_HELPER = "unattended-upgrade-shutdown"
FIELDS = (("boot_id", "the boot id"), ("dpkg_status_sha256", "the dpkg status hash"), ("units", "the systemd units"),
          ("postgres", "the postgres servers"), ("containers", "the running containers"),
          ("pkg_procs", "the apt and dpkg processes"))


def _read(path):
    with open(path) as f:
        return f.read()


def _run(cmd):
    return subprocess.run(cmd, capture_output=True, text=True, check=True, timeout=120).stdout


def _pids():
    return [p for p in os.listdir("/proc") if p.isdigit()]


def _sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def _stat(read, pid):
    """(comm, ppid, start time in clock ticks since boot) from /proc/PID/stat; comm may hold spaces and parentheses."""
    s = read(f"/proc/{pid}/stat")
    comm, rest = s[s.index("(") + 1:s.rindex(")")], s[s.rindex(")") + 2:].split()
    return comm, rest[1], rest[19]


def _upgrading(read, pid, comm):
    """Whether the process is an apt or dpkg process; one whose command line cannot be read counts as one."""
    if comm not in PKG_PROCS:
        return False
    try:
        args = read(f"/proc/{pid}/cmdline").split("\0")
    except (OSError, ValueError):
        return True
    return not any(os.path.basename(a) == SHUTDOWN_HELPER for a in args)


def _units(run):
    listed = [line.split()[0] for line in run(["systemctl", "list-units", "--all", "--plain", "--no-legend",
                                              "postgresql*"]).splitlines() if line.strip()]
    names = sorted(set(UNITS) | set(listed))
    out = run(["systemctl", "show", "--timestamp=unix", "-p", "Id,ActiveState,ActiveEnterTimestamp,InvocationID",
               *names])
    units = {}
    for block in out.split("\n\n"):
        kv = dict(line.split("=", 1) for line in block.splitlines() if "=" in line)
        if kv.get("Id"):
            units[kv.pop("Id")] = kv
    return units


def _containers(run, read):
    ids = run(["docker", "ps", "-q"]).split()
    if not ids:
        return {}
    out = {}
    for line in run(["docker", "inspect", "-f", "{{.Name}} {{.State.Pid}} {{.RestartCount}}", *ids]).splitlines():
        if line:
            name, pid, restarts = line.split()
            out[name.lstrip("/")] = f"pid {pid} started {_stat(read, pid)[2]}, restarts {restarts}"
    return out


def containers(run=_run, read=_read):
    """Name -> the start of each running container: its main process's pid and start time (clock ticks since boot)
    and docker's restart count. A restart, by docker's restart policy or by hand, changes it. None when docker could
    not be asked or a container's process could not be read."""
    try:
        return _containers(run, read)
    except Exception:
        return None


def snapshot(read=_read, run=_run, pids=_pids, sha256=_sha256):
    s = {}

    def take(key, fn):
        try:
            s[key] = fn()
        except Exception:
            s[key] = None
    take("boot_id", lambda: read("/proc/sys/kernel/random/boot_id").strip())
    take("dpkg_status_sha256", lambda: sha256("/var/lib/dpkg/status"))
    take("units", lambda: _units(run))
    s["containers"] = containers(run, read)

    def procs():
        table = {}
        for pid in pids():
            try:
                table[pid] = _stat(read, pid)
            except (OSError, ValueError, IndexError):     # gone between the listing and the read
                pass
        return table
    take("procs", procs)
    table = s.pop("procs")
    if table is None:
        s["postgres"] = s["pkg_procs"] = None
    else:
        s["postgres"] = {pid: start for pid, (comm, ppid, start) in table.items()
                         if comm == "postgres" and table.get(ppid, ("",))[0] != "postgres"}
        s["pkg_procs"] = sorted({comm for pid, (comm, _, _) in table.items() if _upgrading(read, pid, comm)})
    return s


def unreadable(a, b):
    """A reason for each field that could not be read at the start or at the end."""
    out = []
    for key, label in FIELDS:
        ends = [end for end, s in (("start", a), ("end", b)) if s.get(key) is None]
        if ends:
            out.append(f"{label} could not be read at the {' and the '.join(ends)}")
    return out


def compare_containers(a, b):
    out = []
    for name, started in sorted(a.items()):
        if name not in b:
            out.append(f"container {name} running at the start is gone at the end")
        elif b[name] != started:
            out.append(f"container {name} restarted during the run (started {started}, then {b[name]})")
    return out


def compare(a, b):
    """The reasons the guest system at the end (b) is not the one at the start (a); [] when it is the same."""
    out = unreadable(a, b)
    bad = {key for key, _ in FIELDS if a.get(key) is None or b.get(key) is None}
    if "boot_id" not in bad and a["boot_id"] != b["boot_id"]:
        out.append("the guest rebooted during the run (boot id changed)")
    if "dpkg_status_sha256" not in bad and a["dpkg_status_sha256"] != b["dpkg_status_sha256"]:
        out.append("the dpkg status changed during the run (a package was installed, removed or upgraded)")
    if "units" not in bad:
        ua, ub = a["units"], b["units"]
        for u in sorted(set(ua) | set(ub)):
            if u not in ub:
                out.append(f"systemd unit {u} is gone at the end")
            elif u not in ua:
                out.append(f"systemd unit {u} appeared during the run ({ub[u].get('ActiveState')})")
            elif ua[u].get("ActiveState") != ub[u].get("ActiveState"):
                out.append(f"systemd unit {u} went from {ua[u].get('ActiveState')} to {ub[u].get('ActiveState')} "
                           "during the run")
            elif (ua[u].get("InvocationID"), ua[u].get("ActiveEnterTimestamp")) != \
                    (ub[u].get("InvocationID"), ub[u].get("ActiveEnterTimestamp")):
                out.append(f"systemd unit {u} restarted during the run (active since "
                           f"{ua[u].get('ActiveEnterTimestamp')}, then {ub[u].get('ActiveEnterTimestamp')})")
    if "postgres" not in bad:
        for pid, started in sorted(a["postgres"].items()):
            if pid not in b["postgres"]:
                out.append(f"postgres server pid {pid} running at the start is gone at the end")
            elif b["postgres"][pid] != started:
                out.append(f"postgres server pid {pid} restarted during the run (a new process with the same pid)")
    if "containers" not in bad:
        out += compare_containers(a["containers"], b["containers"])
    if "pkg_procs" not in bad and b["pkg_procs"]:
        out.append(f"an apt or dpkg process is running at the end: {', '.join(b['pkg_procs'])}")
    return out


def start_problems(s):
    if s.get("pkg_procs") is None:
        return ["the apt and dpkg processes could not be read at the start"]
    if s["pkg_procs"]:
        return [f"an apt or dpkg process is running at the start: {', '.join(s['pkg_procs'])}"]
    return []


def _load(path):
    try:
        with open(path) as f:
            return json.load(f)
    except (OSError, ValueError):
        return None


def main(argv):
    if len(argv) == 3 and argv[1] == "snap":
        with open(argv[2], "w") as f:
            json.dump(snapshot(), f, indent=1, sort_keys=True)
        return 0
    if len(argv) == 3 and argv[1] == "start":
        s = _load(argv[2])
        reasons = start_problems(s) if s is not None else ["the start snapshot could not be read"]
    elif len(argv) == 4 and argv[1] == "compare":
        a, b = _load(argv[2]), _load(argv[3])
        reasons = [f"the {end} snapshot could not be read" for end, s in (("start", a), ("end", b)) if s is None] \
            or compare(a, b)
    else:
        print(__doc__.split("\n\n")[1], file=sys.stderr)
        return 2
    for r in reasons:
        print(r)
    return 1 if reasons else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
