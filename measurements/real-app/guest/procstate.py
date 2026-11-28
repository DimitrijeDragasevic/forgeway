"""How the application runs in the caller's network namespace, as one line of counts.

    python3 -I procstate.py --once USER PORT SECONDS
    python3 -I procstate.py --loop USER PORT SECONDS

writes "mfstate KEY=N ..." (STATE_KEYS). Of USER's processes in this namespace: how many
are in each state (running, sleeping, disk wait, zombie, any other), their CPU ticks
(user and system) summed (`app_ticks`), and how many of those also read the time before
did and spent ticks since then (`app_advanced`) or none (`app_still`), -1 with no read
before. Of the TCP sockets toward PORT: those of USER's processes whose peer is PORT
(`to_db_`, the application's side of a database connection), by state, and of its
ESTABLISHED ones, those with a retransmission counted (`to_db_retransmitting`) and those
with a timer on (`to_db_timer_on`); and those on PORT that do not listen (`at_db_`, the
other end in this namespace: a database's server or a forwarder), by state. Of the
machine's CPUs, all summed (/proc/stat): the ticks spent waiting on disk (`cpu_iowait`)
and taken by the machine under it (`cpu_steal`) since the read before, -1 with no read
before. --once reads twice, SECONDS apart, and writes the second read; --loop writes one line every
SECONDS, each against the one before, with `seq` counting them. Stage B runs --once in a
copy's or a source's namespace when a sign-in fails (stage_b.failure_state); fc-init.sh
runs the loop in a quick run's microVMs, whose console keeps the lines. Counts only: no
command line, address, process number or name is read out.
"""
from __future__ import annotations

import collections
import os
import pwd
import sys
import time

PREFIX = "mfstate"
APP_STATES = {"R": "running", "S": "sleeping", "D": "disk_wait", "Z": "zombie"}
TCP_STATES = {"01": "ESTABLISHED", "02": "SYN_SENT", "08": "CLOSE_WAIT"}
LISTEN = "0A"
ESTABLISHED = "01"
STATE_KEYS = (tuple(f"app_{s}" for s in APP_STATES.values()) + ("app_other", "app_ticks", "app_advanced", "app_still")
              + tuple(f"to_db_{s}" for s in (*TCP_STATES.values(), "other"))
              + ("to_db_retransmitting", "to_db_timer_on")
              + tuple(f"at_db_{s}" for s in (*TCP_STATES.values(), "other"))
              + ("cpu_iowait", "cpu_steal"))


def tcp_counts(texts, port, own=None):
    """The to_db_ and at_db_ counts from the text of /proc/net/tcp and /proc/net/tcp6:
    to_db_ over the sockets whose inode is in own (every one when own is None)."""
    out = collections.Counter()
    for text in texts:
        for line in text.splitlines()[1:]:
            f = line.split()
            if len(f) < 4:
                continue
            try:
                local, peer = int(f[1].rsplit(":", 1)[1], 16), int(f[2].rsplit(":", 1)[1], 16)
            except (IndexError, ValueError):
                continue
            st = f[3].upper()
            name = TCP_STATES.get(st, "other")
            if peer == port:
                if own is not None and (len(f) < 10 or f[9] not in own):
                    continue
                out[f"to_db_{name}"] += 1
                if st == ESTABLISHED and len(f) >= 7:
                    try:
                        retransmits, timer = int(f[6], 16), f[5].split(":", 1)[0]
                    except ValueError:
                        continue
                    if retransmits > 0:
                        out["to_db_retransmitting"] += 1
                    if timer != "00":
                        out["to_db_timer_on"] += 1
            elif local == port and st != LISTEN:
                out[f"at_db_{name}"] += 1
    return out


def app_counts(procs, uid, net, before=None):
    """The app_ counts from (uid, network namespace, state letter, pid, ticks) of each
    process: the ones of uid in namespace net, against before ({pid: ticks} of an earlier
    read, or None)."""
    out = collections.Counter(app_ticks=0, app_advanced=-1 if before is None else 0,
                              app_still=-1 if before is None else 0)
    for p_uid, p_net, state, pid, ticks in procs:
        if uid is None or p_uid != uid or p_net != net:
            continue
        out[f"app_{APP_STATES[state]}" if state in APP_STATES else "app_other"] += 1
        out["app_ticks"] += ticks
        if before is not None and pid in before:
            out["app_advanced" if ticks > before[pid] else "app_still"] += 1
    return out


def app_ticks(procs, uid, net):
    """{pid: ticks} of uid's processes in namespace net."""
    return {pid: ticks for p_uid, p_net, _, pid, ticks in procs if uid is not None and p_uid == uid and p_net == net}


def read_procs(proc="/proc"):
    """(uid, network namespace, state letter, pid, user and system ticks) of every
    process that can be read."""
    out = []
    try:
        names = os.listdir(proc)
    except OSError:
        return out
    for d in names:
        if not d.isdigit():
            continue
        try:
            with open(f"{proc}/{d}/stat") as f:
                rest = f.read().rsplit(")", 1)[1].split()
            # After the command: state (field 3), ..., utime (14), stime (15).
            out.append((os.stat(f"{proc}/{d}").st_uid, os.readlink(f"{proc}/{d}/ns/net"), rest[0], int(d),
                        int(rest[11]) + int(rest[12])))
        except (OSError, IndexError, ValueError):
            pass
    return out


def cpu_ticks(text):
    """(iowait, steal) ticks of all CPUs from the text of /proc/stat, or None."""
    for line in text.splitlines():
        f = line.split()
        if f[:1] == ["cpu"]:
            try:
                return int(f[5]), int(f[8])   # after "cpu": user nice system idle iowait irq softirq steal
            except (IndexError, ValueError):
                return None
    return None


def cpu_counts(now, before):
    """cpu_iowait and cpu_steal: the ticks from before to now (each an (iowait, steal)
    pair), -1 when either is None."""
    if now is None or before is None:
        return {"cpu_iowait": -1, "cpu_steal": -1}
    return {"cpu_iowait": now[0] - before[0], "cpu_steal": now[1] - before[1]}


def read_cpu(path="/proc/stat"):
    try:
        with open(path) as f:
            return cpu_ticks(f.read())
    except OSError:
        return None


def socket_inodes(pids, proc="/proc"):
    """The inodes of the sockets the processes pids hold open."""
    out = set()
    for pid in pids:
        try:
            fds = os.listdir(f"{proc}/{pid}/fd")
        except OSError:
            continue
        for fd in fds:
            try:
                target = os.readlink(f"{proc}/{pid}/fd/{fd}")
            except OSError:
                continue
            if target.startswith("socket:["):
                out.add(target[8:-1])
    return out


def read_tcp():
    texts = []
    for path in ("/proc/net/tcp", "/proc/net/tcp6"):
        try:
            with open(path) as f:
                texts.append(f.read())
        except OSError:
            pass
    return texts


def user_uid(user):
    try:
        return pwd.getpwnam(user).pw_uid
    except KeyError:
        return None


def state_line(user, port, seq=None, before=None):
    """The line of one read and ({pid: ticks}, the CPUs' (iowait, steal)) of it, for the
    next read's before."""
    uid, net = user_uid(user), os.readlink("/proc/self/ns/net")
    procs, cpu = read_procs(), read_cpu()
    ticks = app_ticks(procs, uid, net)
    counts = app_counts(procs, uid, net, before[0] if before else None)
    counts.update(tcp_counts(read_tcp(), port, socket_inodes(ticks)))   # adds, and keeps app_'s -1
    counts.update(cpu_counts(cpu, before[1] if before else None))
    line = " ".join([PREFIX] + [f"{k}={counts.get(k, 0)}" for k in STATE_KEYS]
                    + ([f"seq={seq}"] if seq is not None else []))
    return line, (ticks, cpu)


def parse_state_line(text):
    """The last whole line state_line wrote in text, as {key: int} over STATE_KEYS (and
    `seq` when it has one), or None. A torn last line (one still being written) gives
    the whole one before it."""
    for line in reversed(text.splitlines()):
        parts = line.strip().split()
        if parts[:1] != [PREFIX]:
            continue
        try:
            kv = {k: int(v) for k, v in (p.split("=", 1) for p in parts[1:])}
        except ValueError:
            continue
        if not all(k in kv for k in STATE_KEYS):
            continue
        return {k: kv[k] for k in (*STATE_KEYS, "seq") if k in kv}
    return None


def main(argv):
    if len(argv) == 5 and argv[1] in ("--once", "--loop"):
        user, port, every = argv[2], int(argv[3]), float(argv[4])
        if argv[1] == "--once":
            _, before = state_line(user, port)
            time.sleep(every)
            print(state_line(user, port, before=before)[0], flush=True)
            return 0
        seq, before = 0, None
        while True:
            seq += 1
            line, before = state_line(user, port, seq, before)
            print(line, flush=True)
            time.sleep(every)
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
