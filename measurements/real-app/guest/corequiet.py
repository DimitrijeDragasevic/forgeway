"""Keeps core dumps off the guest's disks and records each crash the kernel dumps, by
program name, in the journal. Not every crash is dumped: a process that is not dumpable,
a fatal signal the process handles itself and a crash inside a microVM leave no line
(README, "Core dumps").

  corequiet.py quiet          stops and masks apport (APPORT_UNITS), whose start and stop
                              rewrite the kernel's core_pattern; then sets core_pattern to
                              PATTERN, now and for later boots (SYSCTL_FILE); then
                              requires the units masked, the pattern read back as PATTERN
                              and a probe: sleep 300, started in a folder of its own with
                              no core size allowed (as mf.py's no_cores leaves the stage),
                              is sent SIGSEGV, and the journal must log exactly one crash,
                              naming sleep, while no store of core dumps (STORES) nor that
                              folder gains an entry. Prints one line of counts, then each
                              reason it fails for, one per line (apport_not_masked,
                              pattern_not_handler, journal_unreadable,
                              probe_not_logged_once, probe_stored), and exits 1 if there
                              is one.
  corequiet.py check          at the stage's start and end, after every setup: changes
                              nothing; requires the pattern read back as PATTERN and
                              systemd-coredump not installed (its install sets the
                              pattern to its own). Prints one line, then each reason
                              (pattern_not_handler, coredump_installed,
                              coredump_state_unreadable), and exits 1 if there is one.
  corequiet.py handle NAME   the handler PATTERN names, which the kernel runs for each
                              crash with the core on standard input: reads none of it and
                              writes one journal line, "core dump of program NAME" (or a
                              kernel log line when the journal's socket cannot take it).
  corequiet.py cursor         prints the journal's cursor now.
  corequiet.py since CURSOR   prints "cores N", the handler's lines after CURSOR, then
                              "program NAME" for each; exits 1 when the journal cannot be
                              read or no longer holds CURSOR's entry.

A crash's NAME is the kernel's name for the process (%e), with each character outside
letters, digits and ._+- written _, cut to 64 characters ("unnamed" when empty).
"""
import json
import os
import re
import resource
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time

ROOT = "/"   # the machine's root; the tests point it at a scratch folder
APPORT_UNITS = ("apport.service", "apport-autoreport.path", "apport-autoreport.service",
                "apport-autoreport.timer", "apport-forward.socket")
PATTERN = "|/usr/bin/python3 -I /opt/mf/corequiet.py handle %e"
PATTERN_FILE = "proc/sys/kernel/core_pattern"
SYSCTL_FILE = "etc/sysctl.d/60-mf-core.conf"
# apport's reports and cores, systemd-coredump's cores, apport's core folder;
# appdata.py's check (CORE_DIRS, the same three) refuses a window while any holds
# anything, and mf.py's scrub empties all three.
STORES = ("var/crash", "var/lib/systemd/coredump", "var/lib/apport/coredump")
COREDUMP_PACKAGE = "systemd-coredump"
JOURNAL_SOCKET = "run/systemd/journal/socket"
IDENT = "mf-core"
MESSAGE = re.compile(r"core dump of program (\S+)")
CURSOR = re.compile(r"[A-Za-z0-9=;_-]{1,512}")
PROBE_CMD = ["sleep", "300"]
PROBE_WAIT_S = 10   # how long the probe waits for its journal line
SETTLE_S = 1        # and then for a second one
POLL_S = 0.2


def path(rel):
    return os.path.join(ROOT, rel)


def command(cmd):
    """(exit, standard output) of cmd; 127 when it cannot run."""
    try:
        p = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, universal_newlines=True)
    except OSError:
        return 127, ""
    return p.returncode, p.stdout


def clean(name):
    return re.sub(r"[^A-Za-z0-9._+-]", "_", name)[:64] or "unnamed"


def handle(argv):
    """The kernel's handler: the core is never read; closing its pipe ends the dump."""
    try:
        os.close(0)
    except OSError:
        pass
    name = clean(argv[0] if argv else "")
    msg = f"core dump of program {name}"
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as s:
            s.connect(path(JOURNAL_SOCKET))
            s.send(f"SYSLOG_IDENTIFIER={IDENT}\nPRIORITY=3\nMESSAGE={msg}\n".encode())
    except OSError:
        try:
            with open(path("dev/kmsg"), "w") as f:
                f.write(f"<11>{IDENT}: {msg}\n")
        except OSError:
            pass
    return 0


def lines(out):
    """journalctl's JSON entries, one a line: split on "\n" only, since a message's U+2028
    or U+2029 is printed raw and str.splitlines() would split the entry there."""
    return [line for line in out.split("\n") if line]


def cursor():
    """The journal's cursor now, or None when it cannot be read."""
    rc, out = command(["journalctl", "--no-pager", "-q", "-n", "1", "-o", "json"])
    try:
        c = json.loads(lines(out)[-1])["__CURSOR"]
    except (IndexError, KeyError, TypeError, ValueError):
        return None
    return c if rc == 0 and isinstance(c, str) and CURSOR.fullmatch(c) else None


def crashes(after):
    """The programs of the handler's lines after the cursor, in order; None when the
    journal cannot be read, or no longer holds the cursor's own entry (vacuumed since: the
    lines between it and the oldest entry kept would be missed). A line it did not write
    in its form is unnamed. The read starts at the cursor's entry, which must come first,
    and the handler's lines are picked here, so the count does not depend on how
    journalctl's --after-cursor treats an entry that is not a match."""
    rc, out = command(["journalctl", "--no-pager", "-q", "-o", "json", "--output-fields=SYSLOG_IDENTIFIER,MESSAGE",
                       f"--cursor={after}"])
    if rc != 0:
        return None
    try:
        entries = [json.loads(line) for line in lines(out)]
    except ValueError:
        return None
    if not entries or not all(isinstance(e, dict) for e in entries) or entries[0].get("__CURSOR") != after:
        return None
    names = []
    for e in entries[1:]:
        if e.get("SYSLOG_IDENTIFIER") != IDENT:
            continue
        msg = e.get("MESSAGE")
        m = MESSAGE.fullmatch(msg) if isinstance(msg, str) else None
        names.append(clean(m.group(1)) if m else "unnamed")
    return names


def stored():
    out = set()
    for d in STORES:
        try:
            out |= {(d, e) for e in os.listdir(path(d))}
        except FileNotFoundError:
            pass
    return out


def no_core():
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def crash(cwd):
    """PROBE_CMD started in cwd with no core size allowed, sent SIGSEGV; its exit."""
    p = subprocess.Popen(PROBE_CMD, cwd=cwd, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                         stderr=subprocess.DEVNULL, preexec_fn=no_core)
    os.kill(p.pid, signal.SIGSEGV)
    return p.wait()


def probe():
    """(the programs the journal logged for the probe's crash, the entries it stored), or
    None when the journal cannot be read."""
    before = stored()
    start = cursor()
    if start is None:
        return None
    work = tempfile.mkdtemp(prefix="mf-core-probe.", dir=path("tmp"))
    try:
        crash(work)
        deadline = time.monotonic() + PROBE_WAIT_S
        while True:
            names = crashes(start)
            if names is None:
                return None
            if names or time.monotonic() >= deadline:
                break
            time.sleep(POLL_S)
        time.sleep(SETTLE_S)
        names = crashes(start)
        if names is None:
            return None
        return names, len(stored() - before) + len(os.listdir(work))
    finally:
        shutil.rmtree(work, ignore_errors=True)


def set_pattern():
    with open(path(PATTERN_FILE), "w") as f:
        f.write(PATTERN + "\n")
    with open(path(SYSCTL_FILE), "w") as f:
        f.write(f"kernel.core_pattern = {PATTERN}\n")


def read_pattern():
    try:
        with open(path(PATTERN_FILE)) as f:
            return f.read().strip()
    except OSError:
        return ""


def quiet():
    # Masked first, so that nothing starts a unit again between its stop and the pattern.
    command(["systemctl", "mask", *APPORT_UNITS])
    command(["systemctl", "stop", *APPORT_UNITS])
    set_pattern()
    masked = sum(command(["systemctl", "show", "--property=UnitFileState", "--value", u])[1].strip() == "masked"
                 for u in APPORT_UNITS)
    reasons = []
    if masked < len(APPORT_UNITS):
        reasons.append("apport_not_masked")
    logged = kept = 0
    handler = read_pattern() == PATTERN
    if not handler:
        reasons.append("pattern_not_handler")
    else:
        result = probe()
        if result is None:
            reasons.append("journal_unreadable")
        else:
            names, kept = result
            logged = names.count("sleep")
            if names != ["sleep"]:
                reasons.append("probe_not_logged_once")
            if kept:
                reasons.append("probe_stored")
    print(f"cores: apport units masked {masked} of {len(APPORT_UNITS)}, handler set {int(handler)}, "
          f"probe logged {logged}, probe stored {kept}")
    for r in reasons:
        print(r)
    return 1 if reasons else 0


def coredump_state():
    """systemd-coredump as dpkg has it: absent, installed (in any state but not-installed
    and config-files) or unknown."""
    rc, out = command(["dpkg-query", "-W", "--showformat=${db:Status-Status}", COREDUMP_PACKAGE])
    word = out.strip()
    if (rc == 1 and not word) or (rc == 0 and word in ("not-installed", "config-files")):
        return "absent"
    if rc == 0 and re.fullmatch(r"[a-z-]+", word):
        return "installed"
    return "unknown"


def check():
    """Changes nothing: the pattern still the handler's, and systemd-coredump not
    installed (its install sets the kernel's pattern to its own)."""
    handler = read_pattern() == PATTERN
    package = coredump_state()
    reasons = [] if handler else ["pattern_not_handler"]
    reasons += {"absent": [], "installed": ["coredump_installed"], "unknown": ["coredump_state_unreadable"]}[package]
    print(f"cores: handler set {int(handler)}, systemd-coredump {package}")
    for r in reasons:
        print(r)
    return 1 if reasons else 0


def main(argv):
    if argv[1:2] == ["handle"]:
        return handle(argv[2:])
    if argv[1:] == ["quiet"]:
        return quiet()
    if argv[1:] == ["check"]:
        return check()
    if argv[1:] == ["cursor"]:
        c = cursor()
        if c is None:
            return 1
        print(c)
        return 0
    if argv[1:2] == ["since"] and len(argv) == 3 and CURSOR.fullmatch(argv[2]):
        names = crashes(argv[2])
        if names is None:
            return 1
        print(f"cores {len(names)}")
        for n in names:
            print(f"program {n}")
        return 0
    print("usage: corequiet.py quiet|check|handle NAME|cursor|since CURSOR", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
