"""Offline tests of guest/corequiet.py, which turns the guest's core dumps off and makes
each crash a journal line naming its program, and the class guard that keeps run.sh,
corequiet.py and mf.py's scrub doing so.

  python3 -I tests/test_corequiet.py

The machine is a scratch folder (corequiet.ROOT: its core_pattern, sysctl.d, the stores
of core dumps, the journal's socket) and its commands (systemctl, journalctl) are
stand-ins that keep apport's units and the journal.
"""
import ast
import importlib.util
import io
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
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
SLICE = os.path.dirname(HERE)
GUEST = os.path.join(SLICE, "guest")
sys.path.insert(0, GUEST)
import corequiet as Q  # noqa: E402

APPORT_PATTERN = "|/usr/share/apport/apport -p%p -s%s -c%c -d%d -P%P -u%u -g%g -F%F -- %E"


class Machine(unittest.TestCase):
    def setUp(self):
        # Short, so that the journal's socket path fits a UNIX socket's limit.
        self.root = tempfile.mkdtemp(prefix="mfcq.", dir="/tmp")
        self.addCleanup(shutil.rmtree, self.root, True)
        for d in ("proc/sys/kernel", "etc/sysctl.d", "tmp", "dev", "run/systemd/journal", *Q.STORES):
            os.makedirs(self.path(d))
        self.write("proc/sys/kernel/core_pattern", APPORT_PATTERN + "\n")
        self.calls = []
        self.masked = set()
        self.mask_holds = True
        self.pattern_at_systemctl = []
        self.journal = [{"MESSAGE": "boot", "SYSLOG_IDENTIFIER": "kernel"}]
        self.journal_fails = False
        self.vacuumed = 0   # the oldest entries the journal no longer holds
        self.coredump = (1, "")   # dpkg-query's answer for systemd-coredump: not known
        self.crashes = []
        self.on_crash = lambda cwd: self.log_core("sleep")
        for p in (mock.patch.object(Q, "ROOT", self.root),
                  mock.patch.object(Q, "command", self.command),
                  mock.patch.object(Q, "crash", self.crash),
                  mock.patch.object(Q, "POLL_S", 0.001),
                  mock.patch.object(Q, "SETTLE_S", 0.001),
                  mock.patch.object(Q, "PROBE_WAIT_S", 0.05)):
            p.start()
            self.addCleanup(p.stop)

    def path(self, rel):
        return os.path.join(self.root, rel)

    def write(self, rel, text):
        with open(self.path(rel), "w") as f:
            f.write(text)

    def read(self, rel):
        with open(self.path(rel)) as f:
            return f.read()

    def log_core(self, name):
        self.journal.append({"MESSAGE": f"core dump of program {name}", "SYSLOG_IDENTIFIER": Q.IDENT})

    def crash(self, cwd):
        self.crashes.append(cwd)
        self.on_crash(cwd)
        return -signal.SIGSEGV

    def command(self, cmd):
        self.calls.append(cmd)
        if cmd[0] == "systemctl":
            self.pattern_at_systemctl.append((cmd[1], self.read("proc/sys/kernel/core_pattern").strip()))
        if cmd[:2] == ["systemctl", "mask"]:
            if self.mask_holds:
                self.masked.update(cmd[2:])
            return 0, ""
        if cmd[:2] == ["systemctl", "stop"]:
            # apport's stop puts the kernel's own pattern back, as its ExecStop does.
            if "apport.service" in cmd[2:]:
                self.write("proc/sys/kernel/core_pattern", "core\n")
            return 0, ""
        if cmd[:4] == ["systemctl", "show", "--property=UnitFileState", "--value"]:
            return 0, ("masked\n" if cmd[4] in self.masked else "state_b\n")
        if cmd[0] == "journalctl":
            return self.journalctl(cmd[1:])
        if cmd[0] == "dpkg-query":
            self.assertEqual(cmd, ["dpkg-query", "-W", "--showformat=${db:Status-Status}", "systemd-coredump"])
            return self.coredump
        raise AssertionError(f"command not stood in: {cmd}")

    def journalctl(self, args):
        """journalctl as it reads the journal: --cursor=C starts at the first entry the
        journal still holds at or after C's place (C's own entry while it is kept), -n N
        is the last N entries; -o json prints __CURSOR with each entry, and
        --output-fields= the fields named besides it, one entry a line with no character
        but the control ones escaped (journalctl's own JSON: U+2028 and U+2029 stay raw).
        Any other option is not stood in."""
        if self.journal_fails:
            return 1, ""
        entries = [dict(e, __CURSOR=f"c{i}") for i, e in enumerate(self.journal)][self.vacuumed:]
        opts = {a.split("=", 1)[0]: a.split("=", 1)[1] for a in args if a.startswith("--") and "=" in a}
        flags = [a for a in args if not (a.startswith("--") and "=" in a)]
        self.assertTrue(set(opts) <= {"--cursor", "--output-fields"}, args)
        if "--cursor" in opts:
            n = int(opts["--cursor"][1:])
            entries = [e for e in entries if int(e["__CURSOR"][1:]) >= n]
        if "-n" in flags:
            self.assertNotIn("--cursor", opts)
            entries = entries[-int(flags[flags.index("-n") + 1]):]
            flags.remove(flags[flags.index("-n") + 1])
            flags.remove("-n")
        self.assertEqual(flags, ["--no-pager", "-q", "-o", "json"], args)
        if "--output-fields" in opts:
            keep = {"__CURSOR", *opts["--output-fields"].split(",")}
            entries = [{k: v for k, v in e.items() if k in keep} for e in entries]
        return 0, "".join(json.dumps(e, ensure_ascii=False) + "\n" for e in entries)

    def quiet(self):
        with redirect_stdout(io.StringIO()) as out:
            rc = Q.quiet()
        return rc, out.getvalue().splitlines()


class Quiet(Machine):
    def test_a_guest_with_apport_ends_with_apport_masked_the_handler_set_and_the_probe_logged_once(self):
        rc, out = self.quiet()
        self.assertEqual(rc, 0, out)
        self.assertEqual(out, ["cores: apport units masked 5 of 5, handler set 1, probe logged 1, probe stored 0"])
        self.assertEqual(self.read("proc/sys/kernel/core_pattern").strip(), Q.PATTERN)
        self.assertEqual(self.masked, set(Q.APPORT_UNITS))

    def test_the_pattern_is_kept_for_the_next_boot(self):
        # Without it the kernel's default, a file named core in the crashing process's
        # folder, would hold the memory of a crash between boot and the next run's start.
        self.quiet()
        self.assertEqual(self.read(Q.SYSCTL_FILE), f"kernel.core_pattern = {Q.PATTERN}\n")

    def test_the_pattern_fits_the_kernels_limit_and_calls_this_file_as_the_handler(self):
        self.assertLess(len(Q.PATTERN.encode()), 128)
        self.assertTrue(Q.PATTERN.startswith("|/usr/bin/python3 -I /opt/mf/corequiet.py handle "))
        self.assertTrue(Q.PATTERN.endswith(" %e"))

    def test_apport_is_stopped_and_masked_before_the_pattern_is_set(self):
        # apport's stop rewrites the pattern (the stand-in's does), and its start would:
        # the pattern is written after both, so it reads back as the handler's.
        rc, out = self.quiet()
        self.assertEqual(rc, 0, out)
        verbs = [v for v, _ in self.pattern_at_systemctl if v in ("stop", "mask")]
        self.assertEqual(sorted(set(verbs)), ["mask", "stop"])
        self.assertTrue(all(p != Q.PATTERN for v, p in self.pattern_at_systemctl if v in ("stop", "mask")))
        stop = [c for c in self.calls if c[:2] == ["systemctl", "stop"]]
        mask = [c for c in self.calls if c[:2] == ["systemctl", "mask"]]
        self.assertEqual([c[2:] for c in stop + mask], [list(Q.APPORT_UNITS)] * 2)

    def test_units_that_stay_unmasked_fail(self):
        self.mask_holds = False
        rc, out = self.quiet()
        self.assertEqual(rc, 1)
        self.assertEqual(out[0], "cores: apport units masked 0 of 5, handler set 1, probe logged 1, probe stored 0")
        self.assertEqual(out[1:], ["apport_not_masked"])

    def test_a_pattern_that_does_not_read_back_as_the_handlers_fails_and_no_probe_runs(self):
        with mock.patch.object(Q, "set_pattern", lambda: None):
            rc, out = self.quiet()
        self.assertEqual(rc, 1)
        self.assertEqual(out[0], "cores: apport units masked 5 of 5, handler set 0, probe logged 0, probe stored 0")
        self.assertEqual(out[1:], ["pattern_not_handler"])
        self.assertEqual(self.crashes, [])

    def test_a_probe_crash_the_journal_does_not_log_fails(self):
        self.on_crash = lambda cwd: None
        rc, out = self.quiet()
        self.assertEqual((rc, out[1:]), (1, ["probe_not_logged_once"]))
        self.assertIn("probe logged 0", out[0])

    def test_a_probe_crash_logged_twice_or_under_another_name_fails(self):
        for logged in (["sleep", "sleep"], ["python3"], ["sleep", "node"]):
            with self.subTest(logged=logged):
                self.journal[1:] = []
                self.on_crash = lambda cwd, logged=logged: [self.log_core(n) for n in logged]
                rc, out = self.quiet()
                self.assertEqual((rc, out[1:]), (1, ["probe_not_logged_once"]))

    def test_a_probe_crash_that_leaves_a_core_in_a_store_or_its_folder_fails(self):
        def apport(cwd):
            self.log_core("sleep")
            self.write("var/crash/_usr_bin_sleep.0.crash", "x")

        def kernel_default(cwd):
            self.log_core("sleep")
            with open(os.path.join(cwd, "core"), "w") as f:
                f.write("x")
        for on_crash in (apport, kernel_default):
            with self.subTest(on_crash=on_crash.__name__):
                for d in Q.STORES:
                    for n in os.listdir(self.path(d)):
                        os.remove(self.path(os.path.join(d, n)))
                self.on_crash = on_crash
                rc, out = self.quiet()
                self.assertEqual((rc, out[1:]), (1, ["probe_stored"]))
                self.assertIn("probe stored 1", out[0])

    def test_a_dump_left_before_the_run_is_no_probe_failure_and_is_left_to_the_scrub(self):
        self.write("var/crash/_usr_bin_node.1001.crash", "x")
        rc, out = self.quiet()
        self.assertEqual(rc, 0, out)
        self.assertEqual(os.listdir(self.path("var/crash")), ["_usr_bin_node.1001.crash"])

    def test_the_probes_folder_is_removed(self):
        self.quiet()
        self.assertEqual(len(self.crashes), 1)
        self.assertFalse(os.path.exists(self.crashes[0]))
        self.assertEqual(os.listdir(self.path("tmp")), [])

    def test_a_journal_that_cannot_be_read_fails(self):
        self.journal_fails = True
        rc, out = self.quiet()
        self.assertEqual((rc, out[1:]), (1, ["journal_unreadable"]))
        self.assertEqual(self.crashes, [])


class Crash(unittest.TestCase):
    def test_the_probe_process_runs_with_no_core_size_and_ends_by_sigsegv(self):
        # A stand-in for sleep that records its core limit; the probe kills it as it would sleep.
        work = tempfile.mkdtemp(prefix="mf-cq-crash.")
        self.addCleanup(shutil.rmtree, work)
        # The limit is written whole before the file appears under its name (a rename), so
        # that the kill, which waits for the name, cannot cut the write short.
        script = ("import os, resource, time\n"
                  "open('limit.part', 'w').write(repr(resource.getrlimit(resource.RLIMIT_CORE)))\n"
                  "os.rename('limit.part', 'limit')\n"
                  "time.sleep(300)\n")
        cmd = [sys.executable, "-I", "-c", script]
        real_kill = os.kill

        def kill(pid, sig):
            # The child writes its limit before the signal: wait for the file.
            for _ in range(1000):
                if os.path.exists(os.path.join(work, "limit")):
                    break
                time.sleep(0.01)
            real_kill(pid, sig)
        with mock.patch.object(Q, "PROBE_CMD", cmd), mock.patch.object(Q.os, "kill", kill):
            rc = Q.crash(work)
        self.assertEqual(rc, -signal.SIGSEGV)
        with open(os.path.join(work, "limit")) as f:
            self.assertEqual(f.read(), repr((0, 0)))

    def test_the_probe_is_sleep(self):
        self.assertEqual(Q.PROBE_CMD, ["sleep", "300"])


class Handle(unittest.TestCase):
    """The handler the kernel runs for each crash: it reads none of the core, and writes
    one journal line naming the program, or a kernel log line when the journal's socket
    cannot take it."""

    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="mfch.", dir="/tmp")
        self.addCleanup(shutil.rmtree, self.root, True)
        os.makedirs(os.path.join(self.root, "run/systemd/journal"))
        os.makedirs(os.path.join(self.root, "dev"))

    def listen(self):
        s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
        s.bind(os.path.join(self.root, Q.JOURNAL_SOCKET))
        s.settimeout(10)
        self.addCleanup(s.close)
        return s

    CODE = ("import sys; sys.path.insert(0, sys.argv[1]); import corequiet as Q; Q.ROOT = sys.argv[2]; "
            "sys.exit(Q.main(['corequiet.py', 'handle', *sys.argv[3:]]))")

    def handle(self, *args, no_output=False):
        """The handler run as the kernel runs it, its standard input the core's pipe, which
        is never closed: a handler that read it would wait for ever. With no_output, as the
        kernel starts it: no standard output or error open at all."""
        out = None if no_output else subprocess.PIPE
        p = subprocess.Popen([sys.executable, "-I", "-c", self.CODE, GUEST, self.root, *args], stdin=subprocess.PIPE,
                             stdout=out, stderr=out, preexec_fn=(lambda: (os.close(1), os.close(2))) if no_output else None)
        self.addCleanup(p.stdin.close)
        try:
            p.stdin.write(b"CORE-BYTES" * 100)
            p.stdin.flush()
        except BrokenPipeError:
            pass
        rc = p.wait(timeout=20)
        if no_output:
            return rc, None, None
        return rc, p.stdout.read(), p.stderr.read()

    def test_the_handler_reads_no_byte_of_the_core(self):
        # The core as a file on standard input, its open file shared with a second
        # descriptor the handler never touches: that descriptor's offset is where the
        # handler's reads left it. (The pipe above proves it does not read to the end.)
        s = self.listen()
        core = os.path.join(self.root, "core")
        with open(core, "wb") as f:
            f.write(b"CORE-BYTES" * 100)
        code = ("import os, sys; sys.path.insert(0, sys.argv[1]); import corequiet as Q; Q.ROOT = sys.argv[2]; "
                "fd = os.open(sys.argv[3], os.O_RDONLY); os.dup2(fd, 0); "
                "rc = Q.main(['corequiet.py', 'handle', 'node']); print(rc, os.lseek(fd, 0, os.SEEK_CUR))")
        r = subprocess.run([sys.executable, "-I", "-c", code, GUEST, self.root, core], stdin=subprocess.DEVNULL,
                           capture_output=True, text=True, timeout=20)
        self.assertEqual(r.stdout.split(), ["0", "0"], r.stderr[-500:])
        self.assertIn(b"MESSAGE=core dump of program node\n", s.recv(65536))

    def test_the_handler_logs_with_no_standard_output_or_error_open(self):
        s = self.listen()
        rc, _, _ = self.handle("node", no_output=True)
        self.assertEqual(rc, 0)
        self.assertIn(b"MESSAGE=core dump of program node\n", s.recv(65536))

    def test_a_crash_is_one_journal_line_naming_the_program_and_none_of_the_core(self):
        s = self.listen()
        rc, out, err = self.handle("sleep")
        self.assertEqual((rc, out, err), (0, b"", b""))
        fields = dict(line.split("=", 1) for line in s.recv(65536).decode().splitlines())
        self.assertEqual(fields, {"SYSLOG_IDENTIFIER": "mf-core", "PRIORITY": "3",
                                  "MESSAGE": "core dump of program sleep"})

    def test_a_name_outside_the_safe_characters_is_written_with_them_replaced(self):
        s = self.listen()
        self.handle("Web Content/\x01x")
        self.assertIn(b"MESSAGE=core dump of program Web_Content__x\n", s.recv(65536))

    def test_no_name_is_unnamed(self):
        s = self.listen()
        self.handle()
        self.assertIn(b"MESSAGE=core dump of program unnamed\n", s.recv(65536))

    def test_without_the_journals_socket_the_line_goes_to_the_kernel_log(self):
        kmsg = os.path.join(self.root, "dev/kmsg")
        open(kmsg, "w").close()
        rc, _, _ = self.handle("node")
        self.assertEqual(rc, 0)
        with open(kmsg) as f:
            self.assertEqual(f.read(), "<11>mf-core: core dump of program node\n")

    def test_clean(self):
        for name, want in (("sleep", "sleep"), ("Chrome_IOThread", "Chrome_IOThread"), ("", "unnamed"),
                           ("a b", "a_b"), ("x" * 80, "x" * 64), ("pg_ctl", "pg_ctl"), ("ü", "_")):
            with self.subTest(name=name):
                self.assertEqual(Q.clean(name), want)


class Since(Machine):
    def since(self, cursor):
        with redirect_stdout(io.StringIO()) as out:
            rc = Q.main(["corequiet.py", "since", cursor])
        return rc, out.getvalue().splitlines()

    def test_the_crashes_after_the_cursor_are_counted_and_named_and_nothing_else(self):
        self.log_core("before")
        with redirect_stdout(io.StringIO()) as out:
            self.assertEqual(Q.main(["corequiet.py", "cursor"]), 0)
        cursor = out.getvalue().strip()
        self.journal.append({"MESSAGE": "core dump of program node", "SYSLOG_IDENTIFIER": "someone"})
        self.log_core("node")
        self.log_core("chrome")
        self.journal.append({"MESSAGE": [1, 2, 3], "SYSLOG_IDENTIFIER": Q.IDENT})
        self.journal.append({"MESSAGE": "something else", "SYSLOG_IDENTIFIER": Q.IDENT})
        self.assertEqual(self.since(cursor), (0, ["cores 4", "program node", "program chrome",
                                                  "program unnamed", "program unnamed"]))

    def test_none_since_the_cursor_is_cores_0(self):
        self.assertEqual(self.since("c0"), (0, ["cores 0"]))

    def test_the_cursors_own_entry_is_not_counted_even_when_it_is_a_crash(self):
        self.log_core("node")
        self.log_core("chrome")
        self.assertEqual(self.since("c1"), (0, ["cores 1", "program chrome"]))

    def test_a_cursor_the_journal_no_longer_holds_fails_and_prints_nothing(self):
        # Vacuumed since it was taken: the crashes logged between it and the oldest entry
        # kept are gone, so no count is a count of the window.
        self.log_core("node")
        self.log_core("chrome")
        self.vacuumed = 1
        self.assertEqual(self.since("c0"), (1, []))
        self.assertEqual(self.since("c1"), (0, ["cores 1", "program chrome"]))

    def test_a_journal_that_cannot_be_read_fails_and_prints_nothing(self):
        self.journal_fails = True
        self.assertEqual(self.since("c0"), (1, []))
        with redirect_stdout(io.StringIO()) as out:
            self.assertEqual(Q.main(["corequiet.py", "cursor"]), 1)
        self.assertEqual(out.getvalue(), "")

    def test_a_line_or_paragraph_separator_in_a_message_is_no_unreadable_journal(self):
        # journalctl prints U+2028 and U+2029 raw; an entry is one line only up to "\n".
        self.journal.append({"MESSAGE": "a\u2028b\u2029c", "SYSLOG_IDENTIFIER": "someone"})
        with redirect_stdout(io.StringIO()) as out:
            self.assertEqual(Q.main(["corequiet.py", "cursor"]), 0)
        cursor = out.getvalue().strip()
        self.assertEqual(cursor, f"c{len(self.journal) - 1}")
        self.journal.append({"MESSAGE": "x\u2028y", "SYSLOG_IDENTIFIER": "someone"})
        self.log_core("node")
        self.journal.append({"MESSAGE": "core dump of program a\u2028b", "SYSLOG_IDENTIFIER": Q.IDENT})
        self.assertEqual(self.since(cursor), (0, ["cores 2", "program node", "program unnamed"]))

    def test_a_cursor_with_characters_no_cursor_has_is_refused(self):
        with redirect_stdout(io.StringIO()):
            self.assertEqual(Q.main(["corequiet.py", "since", "c0 --merge"]), 2)
        self.assertEqual([c for c in self.calls if c[0] == "journalctl"], [])


class Check(Machine):
    """corequiet.py check, at the stage's start and end: the pattern still the handler's,
    and systemd-coredump, whose install sets the kernel's pattern to its own, not
    installed. It changes nothing."""

    def setUp(self):
        super().setUp()
        self.write(Q.PATTERN_FILE, Q.PATTERN + "\n")

    def check(self):
        with redirect_stdout(io.StringIO()) as out:
            rc = Q.main(["corequiet.py", "check"])
        return rc, out.getvalue().splitlines()

    def test_the_handlers_pattern_and_no_systemd_coredump_pass(self):
        for answer in ((1, ""), (0, "not-installed"), (0, "config-files")):
            with self.subTest(answer=answer):
                self.coredump = answer
                self.assertEqual(self.check(), (0, ["cores: handler set 1, systemd-coredump absent"]))

    def test_a_pattern_changed_since_quiet_fails(self):
        self.write(Q.PATTERN_FILE, "|/usr/lib/systemd/systemd-coredump %P %u %g %s %t 9223372036854775808 %h\n")
        self.assertEqual(self.check(), (1, ["cores: handler set 0, systemd-coredump absent", "pattern_not_handler"]))

    def test_systemd_coredump_installed_or_part_installed_fails(self):
        for word in ("installed", "unpacked", "half-configured", "triggers-pending"):
            with self.subTest(word=word):
                self.coredump = (0, word)
                self.assertEqual(self.check(), (1, ["cores: handler set 1, systemd-coredump installed",
                                                    "coredump_installed"]))

    def test_a_package_state_that_cannot_be_read_fails(self):
        for answer in ((2, ""), (127, ""), (1, "installed"), (0, ""), (0, "installed\nx")):
            with self.subTest(answer=answer):
                self.coredump = answer
                self.assertEqual(self.check(), (1, ["cores: handler set 1, systemd-coredump unknown",
                                                    "coredump_state_unreadable"]))

    def test_both_fail_together_and_nothing_is_changed(self):
        self.write(Q.PATTERN_FILE, "core\n")
        self.coredump = (0, "installed")
        self.assertEqual(self.check(), (1, ["cores: handler set 0, systemd-coredump installed",
                                            "pattern_not_handler", "coredump_installed"]))
        self.assertEqual(self.read(Q.PATTERN_FILE), "core\n")
        self.assertFalse(os.path.exists(self.path(Q.SYSCTL_FILE)))
        self.assertEqual([c[0] for c in self.calls], ["dpkg-query"])
        self.assertEqual(self.crashes, [])


# ------------------------------------------------------------------ the class guard
# run.sh turns core dumps off (corequiet.py quiet, a failure of which stops the run)
# before the route first opens; corequiet.py's quiet stops and masks apport before it
# sets the pattern, and fails a pattern that does not read back as the handler's; mf.py's
# scrub removes the stored core dumps. Read as the shared guest-quiet guard reads code
# (../lib/test-guest-quiet-guard.py): comments and quoted text left out, and a shell
# function counts where it is called.
_spec = importlib.util.spec_from_file_location("gq_guard", os.path.join(SLICE, "..", "lib", "test-guest-quiet-guard.py"))
G = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(G)
QUIET = r"\bcorequiet\.py quiet\b"
OPEN = r"\bnet\.sh open\b"


def run_problems(text):
    with tempfile.TemporaryDirectory() as d:
        p = Path(d, "run.sh")
        p.write_text(text)
        lines = G.code_lines(p)
    top, funcs = G.split_functions(lines)

    def reaches(line, pattern, seen=()):
        if re.search(pattern, G.unquoted(line)):
            return True
        return any(f not in seen and any(reaches(b, pattern, seen + (f,)) for b in funcs[f])
                   for f in G.calls(line, funcs))
    q = next((i for i, line in enumerate(top) if reaches(line, QUIET)), None)
    o = next((i for i, line in enumerate(top) if reaches(line, OPEN)), None)
    out = []
    if q is None:
        out.append("run.sh: no corequiet.py quiet call that runs")
    else:
        if o is None or o < q:
            out.append("run.sh: the route opens before corequiet.py quiet runs")
        # Each line that runs it, at the top or in a function, stops the run when it fails.
        for body in (top, *funcs.values()):
            for i, line in enumerate(body):
                if re.search(QUIET, G.unquoted(line)) and not (
                        re.match(r"\s*if ! ", line) and any(re.search(r"\bdie\b", b) for b in body[i + 1:i + 4])):
                    out.append("run.sh: a failed corequiet.py quiet does not stop the run")
    return out


def quiet_problems(text):
    fn = next((n for n in ast.parse(text).body if isinstance(n, ast.FunctionDef) and n.name == "quiet"), None)
    if fn is None:
        return ["corequiet.py: no quiet"]
    first = {}
    for i, stmt in enumerate(fn.body):
        for node in ast.walk(stmt):
            if isinstance(node, ast.Call):
                src = ast.unparse(node)
                for key, rx in (("stop", r"^command\(\['systemctl', 'stop', \*APPORT_UNITS\]\)$"),
                                ("mask", r"^command\(\['systemctl', 'mask', \*APPORT_UNITS\]\)$"),
                                ("set", r"^set_pattern\(\)$")):
                    if re.search(rx, src):
                        first.setdefault(key, i)
    out = []
    for key in ("stop", "mask", "set"):
        if key not in first:
            out.append(f"corequiet.py: quiet has no {key} call")
    if {"stop", "mask", "set"} <= set(first) and not first["stop"] < first["set"] > first["mask"]:
        out.append("corequiet.py: the pattern is set before apport is stopped and masked")
    src = ast.unparse(fn)
    if not re.search(r"handler = read_pattern\(\) == PATTERN\n\s*if not handler:\n\s*reasons\.append\('pattern_not_handler'\)", src):
        out.append("corequiet.py: a pattern that is not the handler's does not fail quiet")
    return out


def scrub_problems(text):
    """The scrub's last step removes the core dumps: after it, only the raise of an
    earlier step's error and the return, so that a stuck dump stops nothing else."""
    fn = next((n for n in ast.parse(text).body if isinstance(n, ast.FunctionDef) and n.name == "scrub"), None)
    body = fn.body if fn else []
    at = [i for i, s in enumerate(body) if any(isinstance(n, ast.Name) and n.id == "remove_core_dumps" for n in ast.walk(s))]
    if not at:
        return ["mf.py: the scrub does not remove the core dumps"]
    if [ast.unparse(s) for s in body[at[-1] + 1:]] != ["if errors:\n    raise errors[0]", "return 0"]:
        return ["mf.py: the scrub removes the core dumps before its last step"]
    return []


def problems(run_sh, corequiet_py, mf_py):
    return run_problems(run_sh) + quiet_problems(corequiet_py) + scrub_problems(mf_py)


def text(name):
    with open(os.path.join(SLICE, name)) as f:
        return f.read()


class CoreGuard(unittest.TestCase):
    def setUp(self):
        self.run_sh, self.cq, self.mf = text("run.sh"), text("guest/corequiet.py"), text("guest/mf.py")

    def test_the_slice_passes(self):
        self.assertEqual(problems(self.run_sh, self.cq, self.mf), [])

    def quiet_block(self):
        m = re.search(r"^if ! vm sudo python3 -I /opt/mf/corequiet\.py quiet\b.*?\nfi\n", self.run_sh, re.M | re.S)
        self.assertIsNotNone(m)
        return m.group(0)

    def test_removing_the_run_starts_quiet_fails(self):
        bad = self.run_sh.replace(self.quiet_block(), "")
        self.assertEqual(run_problems(bad), ["run.sh: no corequiet.py quiet call that runs"])

    def test_the_quiet_kept_only_in_a_comment_or_a_string_fails(self):
        block = self.quiet_block()
        for bad in (self.run_sh.replace(block, "".join("# " + ln + "\n" for ln in block.splitlines())),
                    self.run_sh.replace(block, 'echo "corequiet.py quiet"\n')):
            with self.subTest():
                self.assertEqual(run_problems(bad), ["run.sh: no corequiet.py quiet call that runs"])

    def test_the_quiet_moved_after_the_first_window_fails(self):
        block = self.quiet_block()
        bad = self.run_sh.replace(block, "")
        anchor = "\ndata_disk\n"
        self.assertEqual(bad.count(anchor), 1)
        bad = bad.replace(anchor, "\n" + block + "data_disk\n")
        self.assertEqual(run_problems(bad), ["run.sh: the route opens before corequiet.py quiet runs"])

    def test_the_quiet_called_through_a_function_that_runs_too_late_fails_and_early_passes(self):
        block = self.quiet_block()
        fn = "core_quiet() {\n" + block + "}\n"
        base = self.run_sh.replace(block, "")
        self.assertEqual(run_problems(base.replace("\nset +m\n", "\n" + fn + "set +m\ncore_quiet\n", 1)), [])
        late = base.replace("\nset +m\n", "\n" + fn + "set +m\n", 1).replace("\ndata_disk\n", "\ncore_quiet\ndata_disk\n")
        self.assertEqual(run_problems(late), ["run.sh: the route opens before corequiet.py quiet runs"])

    def test_a_quiet_whose_failure_is_ignored_fails(self):
        block = self.quiet_block()
        bad = self.run_sh.replace(block, "vm sudo python3 -I /opt/mf/corequiet.py quiet > /dev/null || true\n")
        self.assertEqual(run_problems(bad), ["run.sh: a failed corequiet.py quiet does not stop the run"])

    def test_the_pattern_set_before_apport_is_stopped_or_masked_fails(self):
        tree = ast.parse(self.cq)
        fn = next(n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name == "quiet")
        i = next(i for i, s in enumerate(fn.body) if ast.unparse(s) == "set_pattern()")
        for moved in ("stop", "mask"):
            with self.subTest(moved=moved):
                body = list(fn.body)
                j = next(k for k, s in enumerate(body) if f"'systemctl', '{moved}'" in ast.unparse(s))
                stmt = body.pop(j)
                body.insert(i, stmt)
                bad = ast.unparse(ast.Module(body=[ast.FunctionDef(**{**fn.__dict__, "body": body})], type_ignores=[]))
                self.assertEqual(quiet_problems(bad), ["corequiet.py: the pattern is set before apport is stopped and masked"])

    def test_removing_the_stop_the_mask_the_pattern_or_its_check_fails(self):
        for line, want in (("    command([\"systemctl\", \"stop\", *APPORT_UNITS])\n", "corequiet.py: quiet has no stop call"),
                           ("    command([\"systemctl\", \"mask\", *APPORT_UNITS])\n", "corequiet.py: quiet has no mask call"),
                           ("    set_pattern()\n", "corequiet.py: quiet has no set call"),
                           ("        reasons.append(\"pattern_not_handler\")\n",
                            "corequiet.py: a pattern that is not the handler's does not fail quiet")):
            with self.subTest(want=want):
                self.assertEqual(self.cq.count(line), 1, line)
                bad = self.cq.replace(line, "        pass\n" if "reasons" in line else "")
                self.assertEqual(quiet_problems(bad), [want])

    STEP = "    step(remove_core_dumps)\n"

    def test_a_scrub_that_does_not_remove_the_core_dumps_fails(self):
        self.assertEqual(self.mf.count(self.STEP), 1)
        bad = self.mf.replace(self.STEP, "")
        self.assertEqual(scrub_problems(bad), ["mf.py: the scrub does not remove the core dumps"])

    def test_a_scrub_that_removes_the_core_dumps_before_another_step_fails(self):
        # As before the fix: the dumps first, so that a stuck one kept the subject data.
        first = "    files, segments = step(remove_temp_files), step(remove_pg_segments)\n"
        self.assertEqual(self.mf.count(first), 1)
        for moved in (self.STEP, "    remove_core_dumps()\n"):
            with self.subTest(moved=moved):
                bad = self.mf.replace(self.STEP, "").replace(first, moved + first)
                self.assertEqual(scrub_problems(bad), ["mf.py: the scrub removes the core dumps before its last step"])
        bad = self.mf.replace(self.STEP, "    step(remove_core_dumps)\n    step(remove_runs, keep_run)\n")
        self.assertEqual(scrub_problems(bad), ["mf.py: the scrub removes the core dumps before its last step"])


if __name__ == "__main__":
    unittest.main(verbosity=1)
