"""Stand-ins for the guest's systemctl, journalctl and dpkg, for offline tests of guest-quiet.py and of the slices
that use it (README.md here, "guest-quiet"). Each is a wrapper script beside this file that runs
`standin.py NAME ARGS`. Their state is under $MF_GUEST_QUIET_ROOT/standin/ (the folder that stands for the guest's /):

  masked                 the units systemctl mask masked, one per line
  active-UNIT            UNIT's ActiveState (default inactive); systemctl stop makes it inactive
  invocation-UNIT        UNIT's InvocationID (default none)
  journal                the lines journalctl prints
  audit                  what dpkg --audit prints; dpkg --configure -a empties it

Every call is appended, as "NAME ARGS", to $GQ_STANDIN_EVENTS (default standin/calls), so that a slice's test can
put the guest's calls in one log with its own and check their order. GQ_STANDIN_MASK_FAILS=1 makes systemctl mask
fail as a guest without root would, with its error on standard error, and GQ_STANDIN_STOP_FAILS=1 does the same for
systemctl stop, which then leaves each unit's ActiveState as it was.

journalctl answers only guest-quiet's own call (one that names apt-daily.service). Any other call, such as a slice's
read of its clock services, goes to the next journalctl on PATH after this folder, so a slice's own journalctl
stand-in still answers it; with none, it fails with exit 127.

Change the package state mid-run with standin.py's change(): change(root, kind) for kind in dpkg (a package was
upgraded), history (apt wrote its history), unattended (unattended-upgrades wrote its log), stamp (apt's periodic
job stamped), journal (an apt service wrote to the journal) and invocation (apt-daily-upgrade.service ran again).
"""
import os
import shutil
import sys

HERE = os.path.dirname(os.path.realpath(__file__))


def state(root, name):
    return os.path.join(root, "standin", name)


def read(root, name, default=""):
    try:
        with open(state(root, name)) as f:
            return f.read()
    except FileNotFoundError:
        return default


def make_guest(root):
    """A guest's files as guest-quiet.py reads them: dpkg's status, apt's logs and stamps, a boot id."""
    files = {"var/lib/dpkg/status": "Package: base-files\nStatus: install ok installed\n",
             "var/log/apt/history.log": "Start-Date: 2026-11-01  00:00:00\nEnd-Date: 2026-11-01  00:00:01\n",
             "var/log/apt/term.log": "Log started\n", "var/log/dpkg.log": "2026-11-01 00:00:00 startup\n",
             "var/lib/apt/periodic/update-stamp": "", "proc/sys/kernel/random/boot_id": "boot-1\n"}
    for rel, text in files.items():
        p = os.path.join(root, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w") as f:
            f.write(text)
    for d in ("standin", "usr/sbin"):
        os.makedirs(os.path.join(root, d), exist_ok=True)


def append(p, text):
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "a") as f:
        f.write(text)


def change(root, kind):
    if kind == "dpkg":
        append(os.path.join(root, "var/lib/dpkg/status"), "Package: libheif1\nStatus: install ok installed\n")
    elif kind == "history":
        append(os.path.join(root, "var/log/apt/history.log"), "\nStart-Date: 2026-11-25  13:44:52\n")
    elif kind == "unattended":
        append(os.path.join(root, "var/log/unattended-upgrades/unattended-upgrades.log"),
               "2026-11-25 13:44:52,000 INFO Starting unattended upgrades script\n")
    elif kind == "stamp":
        append(os.path.join(root, "var/lib/apt/periodic/download-upgradeable-stamp"), "")
    elif kind == "journal":
        append(state(root, "journal"), "Starting apt-daily.service - Daily apt download activities...\n")
    elif kind == "invocation":
        with open(state(root, "invocation-apt-daily-upgrade.service"), "w") as f:
            f.write("0123456789abcdef0123456789abcdef")
    else:
        raise ValueError(kind)


def systemctl(root, args):
    if args[0] == "mask":
        if os.environ.get("GQ_STANDIN_MASK_FAILS"):
            print("Failed to mask unit: Access denied", file=sys.stderr)
            return 1
        append(state(root, "masked"), "".join(u + "\n" for u in args[1:]))
        return 0
    if args[0] == "stop":
        if os.environ.get("GQ_STANDIN_STOP_FAILS"):
            print("Failed to stop unit: Access denied", file=sys.stderr)
            return 1
        for u in args[1:]:
            with open(state(root, "active-" + u), "w") as f:
                f.write("inactive\n")
        return 0
    if args[0] == "show":
        unit = args[-1]
        masked = unit in read(root, "masked").split()
        active = read(root, "active-" + unit).strip() or "inactive"
        if args[1:4] == ["--property=UnitFileState", "--value", unit]:
            print("masked" if masked else "enabled")
        elif args[1:4] == ["--property=ActiveState", "--value", unit]:
            print(active)
        elif args[1:3] == ["-p", "ActiveState,InvocationID,ActiveEnterTimestampMonotonic"]:
            print(f"ActiveState={active}\nInvocationID={read(root, 'invocation-' + unit).strip()}\n"
                  "ActiveEnterTimestampMonotonic=0")
        else:
            print(f"stand-in systemctl: unknown show {args}", file=sys.stderr)
            return 1
        return 0
    print(f"stand-in systemctl: unknown command {args}", file=sys.stderr)
    return 1


def next_on_path(name):
    """The next NAME on PATH after this folder; None when there is none."""
    rest = [d for d in os.environ.get("PATH", "").split(os.pathsep) if d and os.path.realpath(d) != HERE]
    return shutil.which(name, path=os.pathsep.join(rest))


def journalctl(root, args):
    if "apt-daily.service" not in args:
        other = next_on_path("journalctl")
        if other is None:
            print("stand-in journalctl: not guest-quiet's call, and no other journalctl on PATH", file=sys.stderr)
            return 127
        sys.stdout.flush()
        os.execv(other, [other, *args])
    if os.environ.get("GQ_STANDIN_JOURNAL_FAILS"):
        return 1
    sys.stdout.write(read(root, "journal"))
    return 0


def dpkg(root, args):
    if args == ["--audit"]:
        sys.stdout.write(read(root, "audit"))
        return 0
    if args[:2] == ["--configure", "-a"]:
        with open(state(root, "audit"), "w"):
            pass
        return 0
    print(f"stand-in dpkg: unknown command {args}", file=sys.stderr)
    return 1


def main(argv):
    root = os.environ["MF_GUEST_QUIET_ROOT"]
    name, args = argv[1], argv[2:]
    # for a slice's test written in shell: standin.py make-guest, standin.py change KIND
    if name == "make-guest":
        make_guest(root)
        return 0
    if name == "change":
        change(root, args[0])
        return 0
    append(os.environ.get("GQ_STANDIN_EVENTS") or state(root, "calls"), " ".join([name] + args) + "\n")
    return {"systemctl": systemctl, "journalctl": journalctl, "dpkg": dpkg}[name](root, args)


if __name__ == "__main__":
    sys.exit(main(sys.argv))
