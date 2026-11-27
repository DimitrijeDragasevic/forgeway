"""How the application runs in the caller's network namespace, as one line of counts.

    python3 -I procstate.py --once USER PORT
    python3 -I procstate.py --loop USER PORT SECONDS

writes "mfstate KEY=N ..." (STATE_KEYS): the states of USER's processes in this
namespace (running, sleeping, disk wait, zombie, any other), and of its TCP sockets toward PORT: those whose peer
is PORT (`to_db_`, the application's side of a database connection) and those on PORT
that do not listen (`at_db_`, the database's or a forwarder's side), each as ESTABLISHED,
SYN_SENT, CLOSE_WAIT or any other state. --loop writes one line every SECONDS, with
`seq` counting them. Stage B runs it in a copy's or a source's namespace when a sign-in
fails (stage_b.failure_state); fc-init.sh runs the loop in each microVM, whose console
keeps the lines. Counts only: no command line, address or name is read out.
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
STATE_KEYS = (tuple(f"app_{s}" for s in APP_STATES.values()) + ("app_other",)
              + tuple(f"{side}_{s}" for side in ("to_db", "at_db") for s in (*TCP_STATES.values(), "other")))


def tcp_counts(texts, port):
    """The to_db_ and at_db_ counts from the text of /proc/net/tcp and /proc/net/tcp6."""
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
                out[f"to_db_{name}"] += 1
            elif local == port and st != LISTEN:
                out[f"at_db_{name}"] += 1
    return out


def app_counts(procs, uid, net):
    """The app_ counts from (uid, network namespace, state letter) of each process: the
    ones of uid in namespace net."""
    out = collections.Counter()
    for p_uid, p_net, state in procs:
        if uid is not None and p_uid == uid and p_net == net:
            out[f"app_{APP_STATES[state]}" if state in APP_STATES else "app_other"] += 1
    return out


def read_procs():
    """(uid, network namespace, state letter) of every process that can be read."""
    out = []
    try:
        names = os.listdir("/proc")
    except OSError:
        return out
    for d in names:
        if not d.isdigit():
            continue
        try:
            with open(f"/proc/{d}/stat") as f:
                stat = f.read()
            out.append((os.stat(f"/proc/{d}").st_uid, os.readlink(f"/proc/{d}/ns/net"),
                        stat.rsplit(")", 1)[1].split()[0]))
        except (OSError, IndexError):
            pass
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


def state_line(user, port, seq=None):
    try:
        uid = pwd.getpwnam(user).pw_uid
    except KeyError:
        uid = None
    counts = app_counts(read_procs(), uid, os.readlink("/proc/self/ns/net")) + tcp_counts(read_tcp(), port)
    return " ".join([PREFIX] + [f"{k}={counts.get(k, 0)}" for k in STATE_KEYS]
                    + ([f"seq={seq}"] if seq is not None else []))


def parse_state_line(text):
    """The last line state_line wrote in text, as {key: int} over STATE_KEYS (and `seq`
    when it has one), or None."""
    for line in reversed(text.splitlines()):
        parts = line.strip().split()
        if parts[:1] != [PREFIX]:
            continue
        try:
            kv = {k: int(v) for k, v in (p.split("=", 1) for p in parts[1:])}
        except ValueError:
            return None
        if not all(k in kv for k in STATE_KEYS):
            return None
        return {k: kv[k] for k in (*STATE_KEYS, "seq") if k in kv}
    return None


def main(argv):
    if len(argv) == 4 and argv[1] == "--once":
        print(state_line(argv[2], int(argv[3])), flush=True)
        return 0
    if len(argv) == 5 and argv[1] == "--loop":
        seq = 0
        while True:
            seq += 1
            print(state_line(argv[2], int(argv[3]), seq), flush=True)
            time.sleep(float(argv[4]))
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
