#!/usr/bin/env python3
"""Runs a command with io_uring refused, as a kernel without io_uring would:

  nouring.py COMMAND [ARG...]
  nouring.py --report USER PID one line: how the tree of PID runs (see report())

Installs a seccomp filter that answers io_uring_setup with ENOSYS, then executes the
command; every process the command starts inherits the filter. Stage B starts every
application server under it, because CRIU cannot dump a process that holds an io_uring.
Node's libuv makes one for its epoll batching whenever the kernel allows it (its
UV_USE_IO_URING setting governs only its file operations); refused, libuv uses epoll
alone. CRIU dumps and restores the filter with the process.
"""
import ctypes
import errno
import os
import pwd
import struct
import sys

AUDIT_ARCH_AARCH64 = 0xC00000B7
AUDIT_ARCH_X86_64 = 0xC000003E
NR_IO_URING_SETUP = 425          # the same number on both
OFF_NR, OFF_ARCH = 0, 4          # in struct seccomp_data
LD_W_ABS, JEQ_K, RET_K = 0x20, 0x15, 0x06
RET_ALLOW, RET_ERRNO = 0x7FFF0000, 0x00050000
PR_SET_SECCOMP, PR_SET_NO_NEW_PRIVS, SECCOMP_MODE_FILTER = 22, 38, 2


def program():
    """The filter as (code, jt, jf, k) instructions: on aarch64 and x86_64, io_uring_setup
    returns ENOSYS; every other call, and every call on another architecture, is allowed."""
    return [
        (LD_W_ABS, 0, 0, OFF_ARCH),
        (JEQ_K, 1, 0, AUDIT_ARCH_AARCH64),
        (JEQ_K, 0, 3, AUDIT_ARCH_X86_64),
        (LD_W_ABS, 0, 0, OFF_NR),
        (JEQ_K, 0, 1, NR_IO_URING_SETUP),
        (RET_K, 0, 0, RET_ERRNO | errno.ENOSYS),
        (RET_K, 0, 0, RET_ALLOW),
    ]


class SockFprog(ctypes.Structure):
    _fields_ = [("len", ctypes.c_ushort), ("filter", ctypes.c_void_p)]


def install():
    prog = program()
    buf = ctypes.create_string_buffer(b"".join(struct.pack("=HBBI", *ins) for ins in prog))
    fprog = SockFprog(len(prog), ctypes.cast(buf, ctypes.c_void_p))
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0:
        raise OSError(ctypes.get_errno(), "prctl(PR_SET_NO_NEW_PRIVS)")
    if libc.prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, ctypes.byref(fprog), 0, 0) != 0:
        raise OSError(ctypes.get_errno(), "prctl(PR_SET_SECCOMP)")


IO_URING_LINK = "anon_inode:[io_uring]"
REPORT_PREFIX = "mf-io_uring"


def kernel_setting(proc="/proc"):
    """The kernel's kernel.io_uring_disabled (0 allowed, 1 limited to a group, 2 off), or
    "absent" on a kernel without it."""
    try:
        with open(f"{proc}/sys/kernel/io_uring_disabled") as f:
            return f.read().strip()
    except OSError:
        return "absent"


def report(pids, uid, proc="/proc"):
    """How the processes pids run: how many could be read, how many run under a seccomp
    filter (Seccomp: 2), how many io_urings they hold open, the kernel's setting, and how
    many run as root, as the user uid, and as anyone else (a process runs as a user when its
    real, effective, saved and file system user IDs are all that user's)."""
    seen = filtered = rings = root = user = other = 0
    for pid in pids:
        try:
            with open(f"{proc}/{pid}/status") as f:
                fields = dict(line.split(":", 1) for line in f if ":" in line)
            fds = os.listdir(f"{proc}/{pid}/fd")
        except OSError:
            continue
        seen += 1
        filtered += fields.get("Seccomp", "").strip() == "2"
        uids = set(fields.get("Uid", "").split())
        root += uids == {"0"}
        user += uids == {str(uid)}
        other += uids not in ({"0"}, {str(uid)})
        for fd in fds:
            try:
                rings += os.readlink(f"{proc}/{pid}/fd/{fd}") == IO_URING_LINK
            except OSError:
                pass
    return {"processes": seen, "filtered": filtered, "io_uring": rings, "disabled": kernel_setting(proc),
            "root": root, "user": user, "other": other}


REPORT_KEYS = ("processes", "filtered", "io_uring", "disabled", "root", "user", "other")


def report_line(facts):
    return " ".join([REPORT_PREFIX] + [f"{k}={facts[k]}" for k in REPORT_KEYS])


def tree(pid, proc="/proc"):
    """pid and every process descended from it."""
    parent = {}
    for d in os.listdir(proc):
        if d.isdigit():
            try:
                with open(f"{proc}/{d}/stat") as f:
                    parent[int(d)] = int(f.read().rpartition(")")[2].split()[1])
            except (OSError, ValueError, IndexError):
                pass
    out, todo = set(), [pid]
    while todo:
        p = todo.pop()
        if p not in out:
            out.add(p)
            todo += [c for c, pp in parent.items() if pp == p]
    return sorted(out)


def main(argv):
    if len(argv) == 4 and argv[1] == "--report" and argv[3].isdigit():
        try:
            uid = pwd.getpwnam(argv[2]).pw_uid
        except KeyError:
            uid = None  # no such user: no process runs as it
        print(report_line(report(tree(int(argv[3])), uid)), flush=True)
        return 0
    if len(argv) < 2 or argv[1].startswith("--"):
        print(__doc__, file=sys.stderr)
        return 2
    install()
    os.execvp(argv[1], argv[1:])


if __name__ == "__main__":
    sys.exit(main(sys.argv))
