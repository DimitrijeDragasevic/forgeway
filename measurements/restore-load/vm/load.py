#!/usr/bin/env python3
"""The load driver of the restore-load measurement. It runs, as an ordinary
user, in the restore VM (the in-VM arm) or in a load VM (the beside arm), and
uses only Python's standard library, so a load VM needs nothing installed.

    load.py start --dir D --cpu N [--mem-pct P]   start a load, print its record
    load.py read [--dir D]                        print one reading, as JSON
    load.py stop --dir D                          stop the load in D (idempotent)
    load.py calibrate --seconds S                 one worker's work rate alone
    load.py versions                              python, CPUs and memory
    load.py resident FILE...                      how much of each file is in the page cache
    load.py residency-check --dir D FILE...       whether resident can tell for FILE... (exits 1 when not)

A load is N CPU workers and, with --mem-pct, one memory hog:

- a worker spins in pure Python at 100% of one CPU, at normal priority, and
  counts the chunks of work it has done (its count file is rewritten every
  WRITE_EVERY_S). Its CPU time, as the VM's kernel accounts it, is in
  /proc/PID/stat; its count says how much work it got done, which is what
  the host actually gave it.
- the hog allocates P% of the MemAvailable measured just before the load
  starts, writes to every page of it, and writes to every page again each
  second. Its oom_score_adj is 1000, so if the VM runs out of memory the
  kernel kills the hog first, and the loss shows as a dead hog.

start spawns the processes, then writes D/load.json with their pids. A worker
or hog that, ORPHAN_GRACE_S after it started, is not listed in D/load.json
exits by itself, so a start that died between the two leaves nothing
running that stop cannot find.

A reading holds the monotonic clock, /proc/stat's CPU line (clock ticks),
/proc/meminfo, the pressure figures (PSI) and, when D holds a load, each of
its processes: alive or not, CPU time, count, resident memory (the hog's CPU
time too, so the restore VM's busy figure can be told apart from its load). A process is
the load's only while its command line still names this file, so a reused
pid never counts. checks.py turns two readings into achieved figures; this
file only reads."""
import argparse
import ctypes
import json
import os
import signal
import subprocess
import sys
import tempfile
import time

WRITE_EVERY_S = 0.25
CHUNK = 20_000  # loop iterations per counted chunk of work
PAGE = 4096
STAT_FIELDS = ("user", "nice", "system", "idle", "iowait", "irq", "softirq", "steal")
START_TIMEOUT_S = 120  # allocating and writing a few GiB takes seconds
# start writes load.json within a second of spawning; a load process not
# listed there this long after it started is an orphan and exits.
ORPHAN_GRACE_S = 10


# --- readers (pure: text in, values out) ---------------------------------------------------------
def parse_stat(text):
    """The aggregate CPU line of /proc/stat as {field: ticks}, and the number of CPU lines."""
    cpu, ncpu = None, 0
    for line in text.splitlines():
        f = line.split()
        if not f:
            continue
        if f[0] == "cpu":
            cpu = {name: int(v) for name, v in zip(STAT_FIELDS, f[1:])}
        elif f[0].startswith("cpu") and f[0][3:].isdigit():
            ncpu += 1
    if cpu is None or len(cpu) != len(STAT_FIELDS):
        raise ValueError("no complete cpu line in /proc/stat")
    return cpu, ncpu


def parse_meminfo(text):
    """/proc/meminfo as {name: kB}."""
    out = {}
    for line in text.splitlines():
        name, _, rest = line.partition(":")
        if rest.split():
            out[name.strip()] = int(rest.split()[0])
    return out


def parse_psi(text):
    """One /proc/pressure file as {"some": total_us, "full": total_us}."""
    out = {}
    for line in text.splitlines():
        f = line.split()
        if f and f[0] in ("some", "full"):
            out[f[0]] = int(dict(kv.split("=", 1) for kv in f[1:])["total"])
    return out


def parse_pid_stat(text):
    """/proc/PID/stat: the state letter and utime + stime in ticks. The name in
    parentheses may hold spaces, so the fields are counted from its end."""
    f = text[text.rindex(")") + 2:].split()
    return f[0], int(f[11]) + int(f[12])


def parse_rss_kb(status_text):
    for line in status_text.splitlines():
        if line.startswith("VmRSS:"):
            return int(line.split()[1])
    return None


def mem_target_mib(pct, mem_available_kb):
    """The hog's size for a memory step: pct% of MemAvailable before the load."""
    return int(round(pct / 100 * mem_available_kb / 1024))


# --- the process table -------------------------------------------------------------------------
def _read(path, binary=False):
    with open(path, "rb" if binary else "r") as f:
        return f.read()


def ours(pid, proc="/proc"):
    """True when pid is alive (not a zombie) and its command line names this file."""
    try:
        state, _ = parse_pid_stat(_read(f"{proc}/{pid}/stat"))
        cmdline = _read(f"{proc}/{pid}/cmdline", binary=True)
    except (OSError, ValueError):
        return False
    return state not in ("Z", "X") and b"load.py" in cmdline


def _count(path):
    try:
        return int(_read(path).strip())
    except (OSError, ValueError):
        return None


def read(d=None, proc="/proc", now=time.monotonic_ns):
    """One reading of the machine, and of the load in d when there is one."""
    cpu, ncpu = parse_stat(_read(f"{proc}/stat"))
    mem = parse_meminfo(_read(f"{proc}/meminfo"))
    psi = {}
    for r in ("cpu", "memory", "io"):
        try:
            psi[r] = parse_psi(_read(f"{proc}/pressure/{r}"))
        except OSError:
            psi[r] = None
    out = {"mono_ns": now(), "clk_tck": os.sysconf("SC_CLK_TCK"), "stat": cpu, "ncpu": ncpu,
           "meminfo": {k: mem.get(k) for k in ("MemTotal", "MemAvailable", "MemFree", "Cached", "SwapTotal")},
           "psi": psi, "load": None, "workers": [], "hog": None}
    if not d:
        return out
    try:
        load = json.loads(_read(f"{d}/load.json"))
    except (OSError, ValueError):
        return out
    out["load"] = load
    for i, pid in enumerate(load.get("workers") or []):
        w = {"index": i, "pid": pid, "alive": ours(pid, proc), "cpu_ticks": None,
             "count": _count(f"{d}/worker-{i}.count")}
        if w["alive"]:
            try:
                w["cpu_ticks"] = parse_pid_stat(_read(f"{proc}/{pid}/stat"))[1]
            except (OSError, ValueError):
                w["alive"] = False
        out["workers"].append(w)
    if load.get("hog"):
        pid = load["hog"]
        h = {"pid": pid, "alive": ours(pid, proc), "cpu_ticks": None, "rss_kb": None,
             "passes": _count(f"{d}/hog.passes")}
        if h["alive"]:
            try:
                h["cpu_ticks"] = parse_pid_stat(_read(f"{proc}/{pid}/stat"))[1]
                h["rss_kb"] = parse_rss_kb(_read(f"{proc}/{pid}/status"))
            except (OSError, ValueError):
                h["alive"] = False
        out["hog"] = h
    return out


# --- the load ------------------------------------------------------------------------------------
def work_chunk():
    x = 0
    for i in range(CHUNK):
        x += i * i
    return x


def _write_atomic(path, text):
    tmp = f"{path}.tmp"
    with open(tmp, "w") as f:
        f.write(text)
    os.replace(tmp, path)


def spin(write, stop=lambda count: False, now=time.monotonic):
    """Does chunks of work until stop(count) is true (never, in a worker), and
    calls write(count) at most every WRITE_EVERY_S and once at the end."""
    count, last = 0, now()
    while not stop(count):
        work_chunk()
        count += 1
        t = now()
        if t - last >= WRITE_EVERY_S:
            write(count)
            last = t
    write(count)
    return count


def listed(d, pid):
    """True when d's load.json names pid as one of its processes."""
    try:
        return pid in pids_of(json.loads(_read(f"{d}/load.json")))
    except (OSError, ValueError, AttributeError):
        return False


def orphan_check(d, pid=None, now=time.monotonic, every=1.0):
    """A check for a load process to call often: it exits the process
    (SystemExit) once ORPHAN_GRACE_S have passed since this call and d's
    load.json does not list pid (start died before writing it, or the load
    was stopped and its files removed). It reads load.json at most every
    `every` s."""
    pid = pid or os.getpid()
    t0 = now()
    last = [t0]

    def check():
        t = now()
        if t - t0 < ORPHAN_GRACE_S or t - last[0] < every:
            return
        last[0] = t
        if not listed(d, pid):
            raise SystemExit(f"load.py: process {pid} is not in {d}/load.json; exiting")
    return check


def worker(d, index, now=time.monotonic, pid=None):
    path = f"{d}/worker-{index}.count"
    check = orphan_check(d, pid, now)
    _write_atomic(path, "0\n")

    def write(c):
        check()
        _write_atomic(path, f"{c}\n")
    spin(write, now=now)


def hog(d, mib):
    with open("/proc/self/oom_score_adj", "w") as f:
        f.write("1000\n")
    check = orphan_check(d)
    buf = bytearray(mib << 20)
    passes, v = 0, 1
    while True:
        check()
        for off in range(0, len(buf), PAGE):
            buf[off] = v
        passes += 1
        v = v % 255 + 1
        _write_atomic(f"{d}/hog.passes", f"{passes}\n")
        time.sleep(1)


def _spawn(*args):
    return subprocess.Popen([sys.executable, "-I", os.path.abspath(__file__), *args], start_new_session=True,
                            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).pid


def pids_of(load):
    return list(load.get("workers") or []) + ([load["hog"]] if load.get("hog") else [])


def stop(d, proc="/proc", kill=os.kill, sleep=time.sleep):
    """Kills every process of the load in d that is still the load's, waits until
    each has gone (or is a zombie, for init to reap) and removes d's files."""
    try:
        load = json.loads(_read(f"{d}/load.json"))
    except (OSError, ValueError):
        load = {}
    alive = [p for p in pids_of(load) if ours(p, proc)]
    for p in alive:
        try:
            kill(p, signal.SIGKILL)
        except ProcessLookupError:
            pass
    for _ in range(1000):
        if not any(ours(p, proc) for p in alive):
            break
        sleep(0.01)
    left = [p for p in alive if ours(p, proc)]
    if os.path.isdir(d):
        for name in os.listdir(d):
            os.remove(os.path.join(d, name))
        os.rmdir(d)
    return {"stopped": alive, "still_alive": left}


def start(d, cpu, mem_pct, proc="/proc", spawn=_spawn, kill=os.kill, sleep=time.sleep, now=time.monotonic):
    """Starts the load in d and returns its record once it runs. A load still
    running in d is refused; one that does not start is stopped again."""
    if os.path.exists(f"{d}/load.json"):
        load = json.loads(_read(f"{d}/load.json"))
        if any(ours(p, proc) for p in pids_of(load)):
            raise SystemExit(f"load.py: a load is already running in {d}")
    if os.path.isdir(d):
        stop(d, proc, kill, sleep)
    os.makedirs(d)
    avail = parse_meminfo(_read(f"{proc}/meminfo"))["MemAvailable"]
    mib = mem_target_mib(mem_pct, avail) if mem_pct else 0
    load = {"cpu": cpu, "mem_pct": mem_pct, "mem_available_before_kb": avail, "mem_target_mib": mib,
            "workers": [spawn("worker", "--dir", d, "--index", str(i)) for i in range(cpu)],
            "hog": spawn("hog", "--dir", d, "--mib", str(mib)) if mib else None}
    _write_atomic(f"{d}/load.json", json.dumps(load) + "\n")
    # Running means every worker has written its first count and the hog has
    # written to all its pages once.
    t0, dead, ready = now(), [], False
    while now() - t0 < START_TIMEOUT_S:
        dead = [p for p in pids_of(load) if not ours(p, proc)]
        ready = all(os.path.exists(f"{d}/worker-{i}.count") for i in range(cpu)) and \
            (not mib or (_count(f"{d}/hog.passes") or 0) >= 1)
        if dead or ready:
            break
        sleep(0.1)
    if dead or not ready:
        stop(d, proc, kill, sleep)
        why = f"processes {dead} exited" if dead else f"not running after {START_TIMEOUT_S} s"
        raise SystemExit(f"load.py: the load did not start: {why}")
    return load


def calibrate(seconds, now=time.monotonic):
    t0 = now()
    c0 = time.process_time()
    count = spin(lambda c: None, stop=lambda c: now() - t0 >= seconds, now=now)
    dt = now() - t0
    return {"seconds": dt, "chunks": count, "rate": count / dt, "cpu_s": time.process_time() - c0}


PROT_READ, MAP_SHARED, MINCORE_INCORE = 1, 1, 1


def _libc():
    libc = ctypes.CDLL(None, use_errno=True)
    libc.mmap.restype = ctypes.c_void_p
    libc.mmap.argtypes = (ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_long)
    libc.munmap.argtypes = (ctypes.c_void_p, ctypes.c_size_t)
    libc.mincore.argtypes = (ctypes.c_void_p, ctypes.c_size_t, ctypes.c_void_p)
    return libc


def pages_resident(path):
    """(pages, pages in the page cache) of the file at path, from mincore(2)
    over a read-only shared mapping of it, which reads no page in."""
    size = os.path.getsize(path)
    page = os.sysconf("SC_PAGE_SIZE")
    pages = (size + page - 1) // page
    if not pages:
        return 0, 0
    libc = _libc()
    fd = os.open(path, os.O_RDONLY)
    try:
        addr = libc.mmap(None, size, PROT_READ, MAP_SHARED, fd, 0)
        if addr in (None, ctypes.c_void_p(-1).value):
            raise OSError(ctypes.get_errno(), f"mmap {path}")
        try:
            vec = (ctypes.c_ubyte * pages)()
            if libc.mincore(addr, size, vec) != 0:
                raise OSError(ctypes.get_errno(), f"mincore {path}")
            return pages, sum(b & MINCORE_INCORE for b in vec)
        finally:
            libc.munmap(addr, size)
    finally:
        os.close(fd)


def resident(paths, count=pages_resident):
    """Per file: its pages and the share of them in the page cache, or the
    error that kept it from being read."""
    out = []
    for p in paths:
        try:
            pages, res = count(p)
            out.append({"path": p, "pages": pages, "resident_pages": res,
                        "resident_frac": res / pages if pages else None})
        except OSError as e:
            out.append({"path": p, "error": str(e)})
    return out


# residency_check's file: this many pages, and after its pages are dropped
# at most this share of them may still read as resident.
RESIDENCY_CHECK_PAGES = 256
RESIDENCY_DROP_MAX_FRAC = 0.10


def drop_pages(path):
    """Asks the kernel to drop the file's clean pages from the page cache."""
    fd = os.open(path, os.O_RDONLY)
    try:
        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
    finally:
        os.close(fd)


def without_standing(paths, euid=None, stat=os.stat, access=os.access):
    """The paths whose true residency Linux's mincore would not show this
    caller, each with why: it shows it only to root (CAP_FOWNER), the file's
    owner, or a caller that may open the file for writing; to anyone else it
    reports every page resident (since 5.2; 5.0 and 5.1 counted only mapped
    pages)."""
    euid = os.geteuid() if euid is None else euid
    if euid == 0:
        return []
    out = []
    for p in paths:
        try:
            owner = stat(p).st_uid
        except OSError as e:
            out.append({"path": p, "why": str(e)})
            continue
        if owner != euid and not access(p, os.W_OK, effective_ids=access in os.supports_effective_ids):
            out.append({"path": p, "why": f"owned by uid {owner}, not writable by uid {euid}"})
    return out


def residency_check(d, files=(), count=pages_resident, drop=drop_pages, npages=RESIDENCY_CHECK_PAGES,
                    standing=without_standing):
    """Whether resident() can tell cached pages from dropped ones for files:
    the caller must have the standing mincore asks for on each of them
    (without_standing), and mincore must then report true residency here.
    The second part writes a file of npages in d (the snapshot's filesystem),
    syncs it and reads it back, so all its pages must read resident; drops
    them (posix_fadvise DONTNEED), so at most RESIDENCY_DROP_MAX_FRAC of them
    may. That file is the caller's own, so it shows mincore working for a
    file the caller owns; the standing check is what carries that over to the
    files resident() reads."""
    lacking = standing(files)
    fd, path = tempfile.mkstemp(dir=d, prefix=".residency-check.")
    try:
        with os.fdopen(fd, "wb") as f:
            f.write(os.urandom(npages * os.sysconf("SC_PAGE_SIZE")))
            f.flush()
            os.fsync(f.fileno())
        with open(path, "rb") as f:
            while f.read(1 << 20):
                pass
        pages, after_read = count(path)
        drop(path)
        _, after_drop = count(path)
    finally:
        os.unlink(path)
    ok = pages > 0 and after_read == pages and after_drop <= RESIDENCY_DROP_MAX_FRAC * pages and not lacking
    return {"pages": pages, "resident_after_read": after_read, "resident_after_drop": after_drop,
            "files": list(files), "without_standing": lacking, "ok": ok}


def versions(proc="/proc"):
    mem = parse_meminfo(_read(f"{proc}/meminfo"))
    return {"python": sys.version.split()[0], "nproc": os.cpu_count(), "kernel": os.uname().release,
            "memtotal_kb": mem.get("MemTotal"), "swap_total_kb": mem.get("SwapTotal")}


def main(argv):
    p = argparse.ArgumentParser(prog="load.py")
    sub = p.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("start")
    s.add_argument("--dir", required=True)
    s.add_argument("--cpu", type=int, required=True)
    s.add_argument("--mem-pct", type=int, default=0)
    r = sub.add_parser("read")
    r.add_argument("--dir")
    for name in ("stop",):
        sub.add_parser(name).add_argument("--dir", required=True)
    sub.add_parser("calibrate").add_argument("--seconds", type=float, required=True)
    sub.add_parser("versions")
    sub.add_parser("resident").add_argument("paths", nargs="+")
    c = sub.add_parser("residency-check")
    c.add_argument("--dir", required=True)
    c.add_argument("files", nargs="*")
    w = sub.add_parser("worker")
    w.add_argument("--dir", required=True)
    w.add_argument("--index", type=int, required=True)
    h = sub.add_parser("hog")
    h.add_argument("--dir", required=True)
    h.add_argument("--mib", type=int, required=True)
    a = p.parse_args(argv)
    if a.cmd == "worker":
        return worker(a.dir, a.index)
    if a.cmd == "hog":
        return hog(a.dir, a.mib)
    if a.cmd == "start":
        out = start(a.dir, a.cpu, a.mem_pct)
    elif a.cmd == "read":
        out = read(a.dir)
    elif a.cmd == "stop":
        out = stop(a.dir)
    elif a.cmd == "calibrate":
        out = calibrate(a.seconds)
    elif a.cmd == "resident":
        out = resident(a.paths)
    elif a.cmd == "residency-check":
        out = residency_check(a.dir, a.files)
    else:
        out = versions()
    print(json.dumps(out))
    if a.cmd == "residency-check" and not out["ok"]:
        sys.exit("residency unreadable: mincore would not tell cached pages from dropped ones for these files")


if __name__ == "__main__":
    main(sys.argv[1:])
