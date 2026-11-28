"""Offline tests of guest/aptquiet.py: masking Ubuntu's own upgrades before a run, and the
guest's state that run.sh compares between the stage's start and its end.

  python3 -I tests/test_aptquiet.py

The machine is a scratch folder (aptquiet.ROOT: its proc, dpkg's files, policy-rc.d) and
its commands (systemctl, dpkg) are stand-ins that keep the units' and dpkg's state.
"""
import hashlib
import io
import os
import shutil
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "guest"))
import aptquiet as Q  # noqa: E402


class Machine(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="mf-aptquiet-test.")
        self.addCleanup(shutil.rmtree, self.root)
        os.makedirs(self.path("proc"))
        os.makedirs(self.path("usr/sbin"))
        os.makedirs(self.path("var/lib/dpkg/updates"))
        self.calls = []
        self.masked = set()
        self.mask_holds = True
        self.services = {}         # unit -> systemctl is-active's answer (default inactive)
        self.audit = ""            # dpkg --audit's output
        self.configure_finishes = True
        self.policy_at_configure = None
        self.sleeps = 0
        self.on_sleep = None       # called with the number of sleeps so far
        for p in (mock.patch.object(Q, "ROOT", self.root),
                  mock.patch.object(Q, "command", self.command),
                  mock.patch.object(Q, "POLL_S", 0.001),
                  mock.patch.object(Q.time, "sleep", self.sleep)):
            p.start()
            self.addCleanup(p.stop)

    def path(self, rel):
        return os.path.join(self.root, rel)

    def sleep(self, s):
        self.sleeps += 1
        if self.on_sleep:
            self.on_sleep(self.sleeps)

    def command(self, cmd, env=None):
        self.calls.append(cmd)
        if cmd[:2] == ["systemctl", "mask"]:
            if self.mask_holds:
                self.masked.update(cmd[2:])
            return 0, ""
        if cmd[:2] == ["systemctl", "stop"]:
            return 0, ""
        if cmd[:4] == ["systemctl", "show", "--property=UnitFileState", "--value"]:
            return 0, ("masked\n" if cmd[4] in self.masked else "static\n")
        if cmd[:2] == ["systemctl", "is-active"]:
            state = self.services.get(cmd[2], "inactive")
            return (0 if state == "active" else 3), state + "\n"
        if cmd == ["dpkg", "--audit"]:
            return 0, self.audit
        if cmd[:3] == ["dpkg", "--configure", "-a"]:
            self.configure_env = env
            p = self.path(Q.POLICY)
            if os.path.exists(p):
                with open(p) as f:
                    self.policy_at_configure = (f.read(), os.stat(p).st_mode & 0o777)
            if self.configure_finishes:
                self.audit = ""
                for n in os.listdir(self.path("var/lib/dpkg/updates")):
                    os.remove(self.path(f"var/lib/dpkg/updates/{n}"))
            return 0, ""
        raise AssertionError(f"a command the machine does not know: {cmd}")

    def proc(self, pid, name, ppid=1, start=100, argv=()):
        d = self.path(f"proc/{pid}")
        os.makedirs(d)
        with open(f"{d}/stat", "w") as f:
            # the state, the parent, 17 fields, the start time (the stat's 22nd field), 2 more
            f.write(f"{pid} ({name}) S {ppid} " + " ".join(["0"] * 17) + f" {start} 0 0\n")
        with open(f"{d}/cmdline", "wb") as f:
            f.write(b"".join(a.encode() + b"\0" for a in argv))

    def gone(self, pid):
        shutil.rmtree(self.path(f"proc/{pid}"))

    def run_main(self, mode):
        out = io.StringIO()
        with redirect_stdout(out):
            rc = Q.main(["aptquiet.py", mode])
        return rc, out.getvalue().splitlines()


class Quiet(Machine):
    def test_a_quiet_machine_gets_the_three_units_masked_and_the_timers_stopped(self):
        rc, out = self.run_main("quiet")
        self.assertEqual(rc, 0)
        self.assertEqual(self.masked, set(Q.UNITS))
        self.assertIn(["systemctl", "stop", "apt-daily.timer", "apt-daily-upgrade.timer"], self.calls)
        self.assertEqual(out, ["upgrades: units masked 3 of 3, waited 0 s, dpkg finished 0"])

    def test_a_running_upgrade_is_waited_for_never_stopped(self):
        self.proc(200, "unattended-upgr", argv=["/usr/bin/python3", "/usr/bin/unattended-upgrade"])
        self.on_sleep = lambda n: n == 3 and self.gone(200)
        rc, out = self.run_main("quiet")
        self.assertEqual((rc, self.sleeps), (0, 3))
        # Only the timers are stopped: never a service that may be installing.
        stops = [c for c in self.calls if c[:2] == ["systemctl", "stop"]]
        self.assertEqual(stops, [["systemctl", "stop", *Q.TIMERS]])

    def test_an_upgrade_that_outlasts_the_wait_fails_apt_busy_and_dpkg_is_left_alone(self):
        self.services["apt-daily-upgrade.service"] = "activating"
        self.audit = "The following packages are only half configured\n"
        with mock.patch.object(Q, "WAIT_S", 0.05):
            rc, out = self.run_main("quiet")
        self.assertEqual(rc, 1)
        self.assertEqual(out[1:], ["apt_busy", "dpkg_unfinished"])
        self.assertNotIn("--configure", [a for c in self.calls for a in c])

    def test_an_interrupted_package_change_is_finished_with_service_starts_denied(self):
        with open(self.path("var/lib/dpkg/updates/0001"), "w") as f:
            f.write("x")
        self.audit = "The following packages are only half configured\n"
        rc, out = self.run_main("quiet")
        self.assertEqual(rc, 0)
        self.assertEqual(self.policy_at_configure, ("#!/bin/sh\nexit 101\n", 0o755))
        self.assertEqual(self.configure_env["DEBIAN_FRONTEND"], "noninteractive")
        self.assertFalse(os.path.exists(self.path(Q.POLICY)))
        self.assertTrue(out[0].endswith("dpkg finished 1"))

    def test_a_policy_rc_d_already_there_stays_as_it_was(self):
        with open(self.path(Q.POLICY), "w") as f:
            f.write("#!/bin/sh\nexit 0\n")
        self.audit = "half configured\n"
        rc, _ = self.run_main("quiet")
        self.assertEqual(rc, 0)
        with open(self.path(Q.POLICY)) as f:
            self.assertEqual(f.read(), "#!/bin/sh\nexit 0\n")

    def test_a_package_change_that_stays_unfinished_fails_dpkg_unfinished(self):
        self.audit = "half configured\n"
        self.configure_finishes = False
        rc, out = self.run_main("quiet")
        self.assertEqual((rc, out[1:]), (1, ["dpkg_unfinished"]))

    def test_a_mask_that_does_not_hold_fails_not_masked(self):
        self.mask_holds = False
        rc, out = self.run_main("quiet")
        self.assertEqual(rc, 1)
        self.assertEqual(out, ["upgrades: units masked 0 of 3, waited 0 s, dpkg finished 0", "not_masked"])


class Upgrades(Machine):
    def test_which_processes_count_as_an_upgrade(self):
        cases = [
            (["/usr/bin/apt-get", "upgrade"], 1),
            (["sudo", "apt", "install", "x"], 1),
            (["/usr/bin/dpkg", "--status-fd", "3"], 1),
            (["/usr/bin/python3", "/usr/bin/unattended-upgrade"], 1),
            (["/bin/sh", "/usr/lib/apt/apt.systemd.daily", "install"], 1),
            # The helper that waits for the shutdown runs all the time and installs nothing.
            (["/usr/bin/python3", "/usr/share/unattended-upgrades/unattended-upgrade-shutdown",
              "--wait-for-signal"], 0),
            (["python3", "-I", "/opt/mf/aptquiet.py", "quiet"], 0),
            (["/usr/bin/apt-cache", "policy"], 0),
            ([], 0),   # a kernel thread
        ]
        for i, (argv, want) in enumerate(cases):
            with self.subTest(argv=argv):
                self.proc(1000 + i, "x", argv=argv)
                self.assertEqual(Q.upgrades(), want)
                self.gone(1000 + i)

    def test_apt_s_daily_services_count_unless_inactive(self):
        for state, want in (("active", 1), ("activating", 1), ("deactivating", 1), ("inactive", 0), ("failed", 0)):
            with self.subTest(state=state):
                self.services = {"apt-daily.service": state}
                self.assertEqual(Q.upgrades(), want)


class Guard(Machine):
    def test_the_guard_prints_boot_dpkg_upgrades_and_each_postmaster(self):
        os.makedirs(self.path("proc/sys/kernel/random"))
        with open(self.path("proc/sys/kernel/random/boot_id"), "w") as f:
            f.write("0f8e6a52-3d1c-4b7a-9e2f-5c4d3b2a1f00\n")
        with open(self.path("var/lib/dpkg/status"), "w") as f:
            f.write("Package: x\n")
        self.proc(1, "systemd", ppid=0, start=1)
        self.proc(300, "postgres", ppid=1, start=777)
        self.proc(301, "postgres", ppid=300, start=780)      # a backend
        self.proc(400, "comp (ctl) x", ppid=1, start=800)    # a name with spaces and parentheses
        self.proc(401, "postgres", ppid=400, start=900)
        self.proc(500, "apt-get", argv=["apt-get", "upgrade"])
        rc, out = self.run_main("guard")
        self.assertEqual(rc, 0)
        self.assertEqual(out, ["boot 0f8e6a52-3d1c-4b7a-9e2f-5c4d3b2a1f00",
                               "dpkg " + hashlib.sha256(b"Package: x\n").hexdigest(),
                               "apt 1", "postgres 300:777", "postgres 401:900"])

    def test_a_fact_it_cannot_read_is_unreadable(self):
        rc, out = self.run_main("guard")
        self.assertEqual((rc, out), (0, ["boot unreadable", "dpkg unreadable", "apt 0"]))


if __name__ == "__main__":
    unittest.main()
