"""The guest system must not change under a run: no reboot, no package change, no restart of a service the subjects
depend on. Ubuntu's apt-daily-upgrade.timer runs unattended-upgrade, which upgrades packages and, through needrestart,
restarts services (postgres, docker) in the middle of a measurement. run.sh masks the timers in provisioning and holds
snap refreshes; this module proves, per subject, that nothing of the kind happened anyway (README.md "Guest system").

  sysguard.py clean         stop what an interrupted run left: this user's postgres servers and pgbench clients, and
                            every container (a Neon stack's services come back on their own: restart: always)
  sysguard.py snap FILE     write a snapshot of the guest system to FILE (JSON)
  sysguard.py start FILE    the reasons the snapshot in FILE is no place to start a run, one per line; exit 1 when
                            there is one
  sysguard.py compare A B   the reasons snapshot B (end) differs from A (start), one per line; exit 1 when there is one

A snapshot holds the time it was taken, the boot id, the sha256 of /var/lib/dpkg/status, the state, start time and
invocation id of each systemd unit in UNITS, APT_SERVICES and each postgresql* unit, the size and modification time of
the apt, dpkg and unattended-upgrades logs and of the apt periodic stamps, a hash of the installed snaps, the start
time of each postgres server (a postgres process whose parent is not postgres), the start of each running container,
and the apt and dpkg processes running (not the unattended-upgrade-shutdown helper). A value that could not be read is
None, and start and compare name it as a reason (compare only for the values it compares, FIELDS): a guard that cannot
see is not a pass. A run starts only from a snapshot with every value read, no apt or dpkg process, no postgres server
and no container (start_problems): run.sh runs clean first, so what is still there was not left by a run and would
change under it, and the run's own servers and containers are not compared at its end. compare also counts the journal lines of APT_JOURNAL_UNITS since the
start snapshot was taken: a oneshot service that ran and was unloaded again leaves no trace in its unit state, but its
lines stay in the journal.
Standard library only: run.sh runs it before and after the guest's own code."""
import hashlib
import json
import os
import shutil
import subprocess
import sys
import time

# the units needrestart would restart under a run, and the one the run reads its oom-kills from
UNITS = ("containerd.service", "docker.service", "postgresql.service", "systemd-journald.service")
# the services apt-daily.timer and apt-daily-upgrade.timer start: a new invocation id means one ran
APT_SERVICES = ("apt-daily.service", "apt-daily-upgrade.service")
# the units whose journal lines since the start mean an apt job ran (unattended-upgrades.service runs the shutdown
# helper, which writes a line only when it starts or at a shutdown)
APT_JOURNAL_UNITS = APT_SERVICES + ("unattended-upgrades.service",)
PKG_PROCS = {"apt", "apt-get", "aptitude", "apt-helper", "dpkg", "dpkg-deb", "unattended-upgr", "apt.systemd.dai",
             "needrestart"}
# unattended-upgrades.service starts this helper, under the process name unattended-upgr too, and it waits for a
# shutdown; it runs only until the first VM stop after run.sh masked the service. It is told apart by its command line
# and is no upgrade.
SHUTDOWN_HELPER = "unattended-upgrade-shutdown"
# what an upgrade writes: apt's and dpkg's logs, unattended-upgrade's, and the stamps of apt's periodic jobs (the glob
# is expanded in the guest, as root)
APT_LOGS = ("/var/log/apt/history.log", "/var/log/apt/term.log", "/var/log/dpkg.log",
            "/var/log/unattended-upgrades/unattended-upgrades.log",
            "/var/log/unattended-upgrades/unattended-upgrades-dpkg.log")
APT_STAMPS = "/var/lib/apt/periodic/*"
# one line per path: "PATH SIZE MTIME" (stat's %y, to the nanosecond, with its UTC offset), or "PATH absent"
STAT_SH = (f'for p in "$@" {APT_STAMPS}; do if [ -e "$p" ]; then stat -c "%n %s %y" -- "$p" || exit 1; '
           'else echo "$p absent"; fi; done')
# the fields compare reads at both ends; the start needs the postgres servers and containers read too (none may run),
# but the end does not: those at the end are the run's own, and nothing compares them
FIELDS = (("boot_id", "the boot id"), ("dpkg_status_sha256", "the dpkg status hash"), ("units", "the systemd units"),
          ("apt_files", "the apt and dpkg logs and stamps"), ("snaps", "the installed snaps"),
          ("pkg_procs", "the apt and dpkg processes"))
START_FIELDS = FIELDS + (("postgres", "the postgres servers"), ("containers", "the running containers"))
CLEAN_WAIT_S = 60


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
    names = sorted(set(UNITS) | set(APT_SERVICES) | set(listed))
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
    for line in run(["docker", "inspect", "-f", "{{.Name}} {{.State.Status}} {{.State.Pid}} {{.RestartCount}}",
                     *ids]).splitlines():
        if line:
            name, status, pid, restarts = line.split()
            # between a crash and its restart (restart: always) docker has no process for it: pid 0
            out[name.lstrip("/")] = (f"restarting, restarts {restarts}" if status == "restarting" else
                                     f"pid {pid} started {_stat(read, pid)[2]}, restarts {restarts}")
    return out


def _apt_files(run):
    """Path -> "SIZE MTIME" or "absent", for APT_LOGS and each apt periodic stamp; read as root, since an upgrade's
    logs may be readable by root and adm only."""
    out = run(["sudo", "-n", "sh", "-c", STAT_SH, "sh", *APT_LOGS])
    files = {}
    for line in out.splitlines():
        path, rest = line.split(" ", 1)
        files[path] = rest
    if not all(p in files for p in APT_LOGS):
        raise ValueError("a log is missing from stat's answer")
    return files


def _snaps(run, which):
    """sha256 of `snap list` (each snap's version and revision: a refresh changes it), or "absent" without snapd."""
    if which("snap") is None:
        return "absent"
    return hashlib.sha256(run(["snap", "list"]).encode()).hexdigest()


def containers(run=_run, read=_read):
    """Name -> the start of each running container: its main process's pid and start time (clock ticks since boot)
    and docker's restart count. A restart, by docker's restart policy or by hand, changes it. None when docker could
    not be asked or a container's process could not be read."""
    try:
        return _containers(run, read)
    except Exception:
        return None


def container_ids(run=_run):
    """Name -> full id of each running container (an oom-kill's task_memcg names the id); None when docker could not
    be asked."""
    try:
        ids = run(["docker", "ps", "-q", "--no-trunc"]).split()
        if not ids:
            return {}
        return {name.lstrip("/"): cid for name, cid in
                (line.split() for line in run(["docker", "inspect", "-f", "{{.Name}} {{.Id}}", *ids]).splitlines() if line)}
    except Exception:
        return None


def apt_journal_lines(since, run=_run):
    """The number of journal lines APT_JOURNAL_UNITS wrote from `since` (whole seconds since the epoch, the start
    snapshot's time) on; None when the journal could not be read or there is no start time. Read as root."""
    if not isinstance(since, int):
        return None
    try:
        out = run(["sudo", "-n", "journalctl", "-q", "--no-pager", "-o", "cat", f"--since=@{since}",
                   *[a for u in APT_JOURNAL_UNITS for a in ("-u", u)]])
    except Exception:
        return None
    return len([line for line in out.splitlines() if line.strip()])


def snapshot(read=_read, run=_run, pids=_pids, sha256=_sha256, which=shutil.which, now=time.time):
    s = {"time": int(now())}

    def take(key, fn):
        try:
            s[key] = fn()
        except Exception:
            s[key] = None
    take("boot_id", lambda: read("/proc/sys/kernel/random/boot_id").strip())
    take("dpkg_status_sha256", lambda: sha256("/var/lib/dpkg/status"))
    take("units", lambda: _units(run))
    take("apt_files", lambda: _apt_files(run))
    take("snaps", lambda: _snaps(run, which))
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
    """A reason for each field compare reads (FIELDS) that could not be read at the start or at the end."""
    out = []
    for key, label in FIELDS:
        ends = [end for end, s in (("start", a), ("end", b)) if s.get(key) is None]
        if ends:
            out.append(f"{label} could not be read at the {' and the '.join(ends)}")
    return out


def compare_containers(a, b):
    """A line for each container in a that is gone or restarted in b (neon.py's check of its stack)."""
    out = []
    for name, started in sorted(a.items()):
        if name not in b:
            out.append(f"container {name} running at the start is gone at the end")
        elif b[name] != started:
            out.append(f"container {name} restarted during the run (started {started}, then {b[name]})")
    return out


def compare(a, b, journal):
    """The reasons the guest system at the end (b) is not the one at the start (a); [] when it is the same. journal:
    apt_journal_lines since the start (None when it could not be read). The postgres servers and containers are not
    compared: the start has none (start_problems), and those at the end are the run's own."""
    out = unreadable(a, b)
    if journal is None:
        out.append("the journal of the apt services could not be read")
    elif journal:
        out.append(f"the apt services ({', '.join(APT_JOURNAL_UNITS)}) wrote {journal} journal line(s) during the "
                   "run: one of them ran")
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
                    (ub[u].get("InvocationID"), ub[u].get("ActiveEnterTimestamp")) and u in APT_SERVICES:
                out.append(f"systemd unit {u} ran during the run (invocation id changed)")
            elif (ua[u].get("InvocationID"), ua[u].get("ActiveEnterTimestamp")) != \
                    (ub[u].get("InvocationID"), ub[u].get("ActiveEnterTimestamp")):
                out.append(f"systemd unit {u} restarted during the run (active since "
                           f"{ua[u].get('ActiveEnterTimestamp')}, then {ub[u].get('ActiveEnterTimestamp')})")
    if "apt_files" not in bad:
        fa, fb = a["apt_files"], b["apt_files"]
        for p in sorted(set(fa) | set(fb)):
            was, now = fa.get(p, "absent"), fb.get(p, "absent")
            # logrotate moves a log away (apt's are not made again until apt writes) or leaves it empty: a log rotated
            # and not written since is no change; one written since is
            rotated = p.startswith("/var/log/") and was != "absent" and (now == "absent" or now.startswith("0 "))
            if was != now and not rotated:
                out.append(f"{p} changed during the run ({was}, then {now})")
    if "snaps" not in bad and a["snaps"] != b["snaps"]:
        out.append("the installed snaps changed during the run (a snap was refreshed, installed or removed)")
    if "pkg_procs" not in bad and b["pkg_procs"]:
        out.append(f"an apt or dpkg process is running at the end: {', '.join(b['pkg_procs'])}")
    return out


def start_problems(s):
    """The reasons a run cannot start from snapshot s: a value it could not read, an apt or dpkg process, or a postgres
    server or container still running after run.sh's clean (README.md "Guest system")."""
    out = [f"{label} could not be read at the start" for key, label in START_FIELDS if s.get(key) is None]
    if s.get("pkg_procs"):
        out.append(f"an apt or dpkg process is running at the start: {', '.join(s['pkg_procs'])}")
    if s.get("postgres"):
        out.append(f"a postgres server is running at the start: pid {', '.join(sorted(s['postgres']))}")
    if s.get("containers"):
        out.append(f"a container is running at the start: {', '.join(sorted(s['containers']))}")
    return out


def _call(cmd):
    r = subprocess.run(cmd, capture_output=True, text=True, timeout=120)
    return r.returncode, r.stdout


def leftovers(call=_call):
    """This user's postgres and pgbench processes and every container, one line per kind found; [] when none."""
    out = []
    for name in ("postgres", "pgbench"):
        rc, got = call(["pgrep", "-u", str(os.getuid()), "-x", name])
        if rc not in (0, 1):
            raise RuntimeError(f"pgrep {name} failed (exit {rc})")
        if got.split():
            out.append(f"{len(got.split())} {name} process(es)")
    rc, got = call(["sudo", "-n", "docker", "ps", "-aq"])
    if rc != 0:
        raise RuntimeError(f"docker ps failed (exit {rc})")
    if got.split():
        out.append(f"{len(got.split())} container(s)")
    return out


def clean(call=_call, sleep=time.sleep, wait_s=CLEAN_WAIT_S):
    """Stop what a run leaves behind: this user's postgres servers (fast shutdown) and pgbench clients, and every
    container, then wait up to wait_s for them to be gone. Returns what is still there ([] when nothing is)."""
    call(["pkill", "-INT", "-u", str(os.getuid()), "-x", "postgres"])
    call(["pkill", "-u", str(os.getuid()), "-x", "pgbench"])
    ids = call(["sudo", "-n", "docker", "ps", "-aq"])[1].split()
    if ids:
        call(["sudo", "-n", "docker", "rm", "-f", *ids])
    for _ in range(wait_s):
        left = leftovers(call)
        if not left:
            return []
        sleep(1)
    return leftovers(call)


def _load(path):
    try:
        with open(path) as f:
            return json.load(f)
    except (OSError, ValueError):
        return None


def main(argv):
    if len(argv) == 2 and argv[1] == "clean":
        try:
            left = clean()
        except Exception as e:
            left = [f"{type(e).__name__}: {e}"]
        for r in left:
            print(f"still there after the clean: {r}")
        return 1 if left else 0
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
            or compare(a, b, apt_journal_lines(a.get("time")))
    else:
        print(__doc__.split("\n\n")[1], file=sys.stderr)
        return 2
    for r in reasons:
        print(r)
    return 1 if reasons else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
