"""Offline tests of guest-quiet.py and guest-quiet.sh: python3 -I test-guest-quiet.py (on the host).

Each test runs the helper through gq_run, as a slice's run.sh does, with `env` for the command that reaches the guest,
a scratch folder for the guest's / and the stand-ins of guest-quiet-standins/ first on PATH (systemctl, journalctl,
dpkg). No VM, sudo or systemd is used. Both waits are cut to 0 s (MF_GUEST_QUIET_WAIT_S) unless a test sets its own."""
import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

LIB = Path(__file__).resolve().parent
STANDINS = LIB / "guest-quiet-standins"
sys.path.insert(0, str(STANDINS))
import standin  # noqa: E402

UNITS = ("apt-daily.timer", "apt-daily-upgrade.timer", "unattended-upgrades.service")
TIMERS = UNITS[:2]


class GuestQuiet(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="gq-test-")
        self.addCleanup(shutil.rmtree, self.root)
        standin.make_guest(self.root)
        self.env = dict(os.environ, MF_GUEST_QUIET_ROOT=self.root, PATH=f"{STANDINS}:{os.environ['PATH']}",
                        MF_GUEST_QUIET_WAIT_S="0")
        self.env.pop("GQ_STANDIN_EVENTS", None)

    def gq(self, *args, cmd="env", **extra):
        """gq_run ARGS -- CMD: (exit, stdout, stderr)."""
        script = f'. "{LIB}/guest-quiet.sh"; gq_run "$@" -- {cmd}'
        p = subprocess.run(["/bin/bash", "-c", script, "gq", *args], capture_output=True, text=True,
                           env=dict(self.env, **extra))
        return p.returncode, p.stdout.splitlines(), p.stderr

    def calls(self):
        return Path(self.root, "standin/calls").read_text().splitlines()

    # ---- quiet

    def test_quiet_masks_the_three_units_and_passes(self):
        self.assertEqual(self.gq("quiet"), (0, [], ""))
        self.assertIn("systemctl mask " + " ".join(UNITS), self.calls())
        self.assertEqual(Path(self.root, "standin/masked").read_text().split(), list(UNITS))

    def test_quiet_refuses_when_mask_fails_and_shows_its_error(self):
        # the defect of replay-concurrency's provision.sh: mask's stderr was dropped
        rc, out, err = self.gq("quiet", GQ_STANDIN_MASK_FAILS="1")
        self.assertEqual((rc, out), (1, [f"not_masked {u}" for u in UNITS]))
        self.assertIn("Access denied", err)

    def timers(self, state):
        for t in TIMERS:
            Path(self.root, f"standin/active-{t}").write_text(state)

    def upgrade_running(self):
        os.makedirs(f"{self.root}/proc/4242", exist_ok=True)
        Path(self.root, "proc/4242/cmdline").write_bytes(b"/usr/bin/python3\0/usr/bin/unattended-upgrade\0")

    def test_quiet_stops_both_timers(self):
        self.timers("active")
        self.assertEqual(self.gq("quiet"), (0, [], ""))
        self.assertIn("systemctl stop " + " ".join(TIMERS), self.calls())

    def test_quiet_refuses_timers_it_cannot_stop_after_a_bounded_wait(self):
        # systemctl stop's exit code was not read: a timer still armed could start apt-daily under the measurement
        self.timers("active")
        rc, out, err = self.gq("quiet", GQ_STANDIN_STOP_FAILS="1", MF_GUEST_QUIET_WAIT_S="1")
        self.assertEqual((rc, out), (1, [f"timer_active {t}" for t in TIMERS]))
        self.assertIn("systemctl stop exited 1", err)
        self.assertIn("waited 1 s", err)
        self.assertGreater(self.calls().count("systemctl stop " + " ".join(TIMERS)), 1)  # stopped again while waiting

    def test_start_refuses_an_active_timer_or_an_upgrade_after_a_bounded_wait(self):
        self.assertEqual(self.gq("quiet")[:2], (0, []))
        Path(self.root, "standin/active-apt-daily.timer").write_text("active")
        self.upgrade_running()
        rc, out, err = self.gq("start", "r1", MF_GUEST_QUIET_WAIT_S="1")
        self.assertEqual((rc, out), (1, ["timer_active apt-daily.timer", "apt_running"]))
        self.assertIn("waited 1 s", err)

    def test_start_waits_for_an_upgrade_that_ends_within_its_wait(self):
        self.assertEqual(self.gq("quiet")[:2], (0, []))
        self.upgrade_running()
        ends = threading.Timer(1, os.remove, [f"{self.root}/proc/4242/cmdline"])
        ends.start()
        self.addCleanup(ends.cancel)
        t0 = time.monotonic()
        rc, out, err = self.gq("start", "r1", MF_GUEST_QUIET_WAIT_S="60")
        self.assertEqual((rc, out), (0, []))
        self.assertIn("guest-quiet: waited", err)
        self.assertLess(time.monotonic() - t0, 30)

    def test_quiet_finishes_a_package_change_cut_off(self):
        Path(self.root, "standin/audit").write_text("The following packages are only half configured:\n libc6\n")
        self.assertEqual(self.gq("quiet")[:2], (0, []))
        self.assertIn("dpkg --configure -a --force-confdef --force-confold", self.calls())
        self.assertFalse(Path(self.root, "usr/sbin/policy-rc.d").exists())

    def test_quiet_refuses_while_an_upgrade_runs_past_its_wait(self):
        self.upgrade_running()
        spec = importlib.util.spec_from_file_location("gq", LIB / "guest-quiet.py")
        os.environ.update(MF_GUEST_QUIET_ROOT=self.root, PATH=self.env["PATH"])
        try:
            gq = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(gq)
            gq.WAIT_S = 0
            self.assertEqual(gq.quiet(), ["apt_busy"])
        finally:
            del os.environ["MF_GUEST_QUIET_ROOT"]

    # ---- start and end

    def quiet_start(self, run="r1"):
        self.assertEqual(self.gq("quiet")[:2], (0, []))
        self.assertEqual(self.gq("start", run)[:2], (0, []))

    def test_unchanged_guest_passes(self):
        self.quiet_start()
        self.assertEqual(self.gq("end", "r1"), (0, [], ""))

    def test_each_package_change_refuses_the_run(self):
        cases = {"dpkg": "packages_changed",
                 "history": "apt_log_changed /var/log/apt/history.log",
                 "unattended": "apt_log_changed /var/log/unattended-upgrades/unattended-upgrades.log",
                 "stamp": "apt_log_changed /var/lib/apt/periodic/download-upgradeable-stamp",
                 "journal": "apt_journal 1",
                 "invocation": "apt_job_ran apt-daily-upgrade.service"}
        for kind, reason in cases.items():
            with self.subTest(kind):
                self.quiet_start(kind)
                standin.change(self.root, kind)
                rc, out, _ = self.gq("end", kind)
                self.assertEqual((rc, out), (1, [reason]))
                self.setUp()

    def test_the_browser_determinism_repeat_is_refused(self):
        # what the audit found: unattended-upgrade upgraded packages, writing dpkg's status, apt's history and its log
        self.quiet_start()
        for kind in ("dpkg", "history", "unattended", "journal"):
            standin.change(self.root, kind)
        rc, out, _ = self.gq("end", "r1")
        self.assertEqual(rc, 1)
        self.assertEqual(set(out), {"packages_changed", "apt_journal 1", "apt_log_changed /var/log/apt/history.log",
                                    "apt_log_changed /var/log/unattended-upgrades/unattended-upgrades.log"})

    def test_a_log_rotated_and_not_written_since_is_no_change(self):
        self.quiet_start()
        Path(self.root, "var/log/apt/history.log").write_text("")
        os.remove(f"{self.root}/var/log/apt/term.log")
        self.assertEqual(self.gq("end", "r1")[:2], (0, []))

    def test_start_refuses_unmasked_units_and_a_running_upgrade(self):
        Path(self.root, "standin/active-apt-daily.service").write_text("activating")
        rc, out, _ = self.gq("start", "r1")
        self.assertEqual((rc, out), (1, [f"not_masked {u}" for u in UNITS] + ["apt_running"]))

    def test_end_refuses_units_unmasked_during_the_run(self):
        self.quiet_start()
        Path(self.root, "standin/masked").write_text("apt-daily.timer\n")
        rc, out, _ = self.gq("end", "r1")
        self.assertEqual((rc, out), (1, ["not_masked apt-daily-upgrade.timer", "not_masked unattended-upgrades.service"]))

    def test_end_without_its_start_is_refused(self):
        self.quiet_start("r1")
        self.assertEqual(self.gq("end", "r2")[:2], (1, ["no_start_snapshot"]))

    def test_what_cannot_be_read_is_no_pass(self):
        self.quiet_start()
        os.remove(f"{self.root}/var/lib/dpkg/status")
        rc, out, _ = self.gq("end", "r1", GQ_STANDIN_JOURNAL_FAILS="1")
        self.assertEqual((rc, out), (1, ["unreadable dpkg_status_sha256", "unreadable journal"]))

    def test_after_a_reboot_the_journal_still_shows_a_run(self):
        self.quiet_start()
        Path(self.root, "proc/sys/kernel/random/boot_id").write_text("boot-2\n")
        standin.change(self.root, "invocation")
        self.assertEqual(self.gq("end", "r1")[:2], (0, []))
        standin.change(self.root, "journal")
        self.assertEqual(self.gq("end", "r1")[:2], (1, ["apt_journal 1"]))

    # ---- the wrapper

    def test_a_helper_that_cannot_run_is_a_reason(self):
        self.assertEqual(self.gq("end", "r1", cmd="false")[:2], (1, ["guest_quiet_failed end exit 1"]))
        rc, out, _ = self.gq("end", "bad/id")
        self.assertEqual((rc, out), (1, ["guest_quiet_failed end exit 2"]))

    def test_record_line(self):
        def record(reasons):
            return subprocess.run(["/bin/bash", "-c", f'. "{LIB}/guest-quiet.sh"; gq_record "$1"', "gq", reasons],
                                  capture_output=True, text=True, check=True).stdout.strip()
        self.assertTrue(record("").endswith(": unchanged"))
        self.assertTrue(record("packages_changed\napt_journal 2").endswith(
            ": changed or not read: packages_changed; apt_journal 2"))


if __name__ == "__main__":
    unittest.main(verbosity=1)
