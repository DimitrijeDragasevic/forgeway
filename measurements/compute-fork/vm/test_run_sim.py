"""Simulation of run.sh on the host: python3 -I test_run_sim.py (run from vm/, on macOS).

run.sh runs under /bin/bash (3.2 on macOS) in a throwaway git repository that
holds this directory's tracked files and, beside them, ../lib (guest-quiet),
with stand-ins first on PATH for limactl, pmset, caffeinate, sleep, date,
readlink (the host's time zone, so no test depends on the machine's) and
the guest's systemctl, journalctl and dpkg, and with stand-ins
for the scripts it runs in the VM (setup.sh, versions.sh, measure.sh,
summarize.py). The stand-in limactl runs "VM" commands on the host, in a
directory that stands for the VM's /tmp/mf-compute-fork*, and reports a
machine list that a scenario can change per phase of the run: "start" (before
measure.sh starts), "sample" (while it runs) and "end" (after it ended).
Each test proves one rule of what a full run refuses at the start or rejects
at the end, or the path to acceptance."""
import hashlib
import json
import os
import pwd
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SLICE = Path(__file__).resolve().parent.parent
BASH = "/bin/bash"
# run.sh copies and hashes this directory's tracked files, so the simulation takes them from a git checkout.
IN_GIT = subprocess.run(["git", "rev-parse", "--is-inside-work-tree"], cwd=SLICE, capture_output=True).returncode == 0
LIB = SLICE.parent / "lib"
# The guest's systemctl, journalctl and dpkg for guest-quiet (../lib/README.md), and the change an upgrade makes.
sys.path.insert(0, str(LIB / "guest-quiet-standins"))
import standin  # noqa: E402

LIMACTL = r'''#!/usr/bin/env python3
import os, subprocess, sys
sim = os.environ["MF_SIM"]
args = sys.argv[1:]
def path(name): return os.path.join(sim, name)
def read(name, default=""):
    try:
        return open(path(name)).read().strip()
    except FileNotFoundError:
        return default
def phase():
    return {"measuring": "sample", "measured": "end"}.get(read("phase"), "start")
def guest(a):
    return a.replace("mf-compute-fork:", "").replace("/tmp/mf-compute-fork", path("guest"))
with open(path("calls"), "a") as f:
    f.write(" ".join(args) + "\n")
cmd = args[0]
if cmd == "--version":
    print("limactl version 0.0-sim")
elif cmd == "list":
    state = read("vmstate")
    if len(args) == 4:  # list --format FMT NAME
        if not state:
            sys.exit(1)
        print(state)
        sys.exit(0)
    p = phase()
    if p == "sample":
        with open(path("sample_lists"), "a") as f:
            f.write("x\n")
    if os.environ.get("SIM_LIST_FAILS") == p:
        print("list failed", file=sys.stderr)
        sys.exit(1)
    if state:
        print(f"mf-compute-fork {state} vz aarch64 cpus=4 memory=4GiB")
    other = "Running" if os.environ.get("SIM_OTHER_RUNNING") == p else "Stopped"
    print(f"mf-neighbour {other} vz aarch64 cpus=4 memory=4GiB")
    print("privatebox Running qemu x86_64 cpus=2 memory=2GiB")
    print("anotherbox Stopped qemu x86_64 cpus=2 memory=2GiB")
elif cmd == "create":
    open(path("vmstate"), "w").write("Stopped")
elif cmd == "start":
    open(path("vmstate"), "w").write("Running")
elif cmd == "stop":
    open(path("vmstate"), "w").write("Stopped")
elif cmd == "shell":
    rest = [guest(a) for a in args[args.index("--") + 1:]]
    if rest[0] == "sudo":
        rest = rest[1:]
    os.execvp(rest[0], rest)
elif cmd == "copy":
    rest = [guest(a) for a in args[1:]]
    sys.exit(subprocess.call(["cp", "-R"] + [a for a in rest if a != "-r"]))
else:
    sys.exit(f"stand-in limactl: unknown command {args}")
'''

STANDINS = {
    "limactl": LIMACTL,
    "pmset": r'''#!/bin/bash
case "$*" in
  "-g batt") printf "Now drawing from 'AC Power'\n -InternalBattery-0 (id=4242)\t100%%; charged; 0:00 remaining present: true\n" ;;
  "-g log") cat "$MF_SIM/pmlog" 2>/dev/null; true ;;
  *) exit 1 ;;
esac
''',
    "caffeinate": r'''#!/bin/bash
[[ $1 == -i ]] && shift
echo "$1" >"$MF_SIM/caffeinate_interpreter"
exec "$@"
''',
    # The sampler's only sleep, between one sample's line and the next sample's clock reading.
    # Once measure.sh has asked for it (MF_SIM/park), the sampler stops here: it has written its
    # last line and reads the clock no more, and run.sh ends it while it waits. SIM_KILL_SAMPLER
    # ends the sampler at its first sleep instead, and leaves its pid for measure.sh.
    "sleep": r'''#!/bin/bash
if [[ -n ${SIM_KILL_SAMPLER:-} ]]; then echo "$PPID" >"$MF_SIM/killed_sampler"; kill "$PPID"; exit 0; fi
if [[ -e $MF_SIM/park ]]; then
  exec </dev/null >/dev/null 2>&1  # run.sh's output must not stay open in this process
  touch "$MF_SIM/parked"
  for ((i = 0; i < 1200; i++)); do kill -0 "$PPID" 2>/dev/null || exit 0; /bin/sleep 0.05; done
  exit 0
fi
exec /bin/sleep 0.05
''',
    # Epoch seconds step by SIM_DATE_STEP per reading; every other form is the real date. Not
    # atomic, so only correct while one process at a time reads it: the sampler only while
    # run.sh waits for measure.sh, run.sh itself before the sampler starts and after it stopped.
    "date": r'''#!/bin/bash
if [[ $# == 1 && $1 == +%s ]]; then
  t=$(( $(cat "$MF_SIM/clock") + ${SIM_DATE_STEP:-1} ))
  echo "$t" >"$MF_SIM/clock"
  echo "$t"
else
  exec /bin/date "$@"
fi
''',
    "journalctl": "#!/bin/bash\necho '-- No entries --'\n",
    # The host's time zone, as run.sh reads it from /etc/localtime: the scenario's, never the machine's.
    "readlink": r'''#!/bin/bash
if [[ $* == /etc/localtime ]]; then
  [[ -z ${SIM_ZONE_UNREADABLE:-} ]] || exit 1
  echo "/var/db/timezone/zoneinfo/${SIM_ZONE:-Asia/Tokyo}"; exit 0
fi
exec /usr/bin/readlink "$@"
''',
    # The scan's other inputs, each failing on demand: the user name, the host name, and the search for pattern 3
    # (grep exits 2, as on an unreadable file).
    "id": r'''#!/bin/bash
[[ -z ${SIM_ID_UNREADABLE:-} || $* != -un ]] || exit 1
exec /usr/bin/id "$@"
''',
    "scutil": r'''#!/bin/bash
[[ -z ${SIM_HOST_UNREADABLE:-} || $* != "--get LocalHostName" ]] || exit 1
exec /usr/sbin/scutil "$@"
''',
    "grep": r'''#!/bin/bash
[[ -z ${SIM_GREP_FAILS:-} || $1 != -rl || " $* " != *" /Users/ "* ]] || { echo "grep: stand-in failure" >&2; exit 2; }
exec /usr/bin/grep "$@"
''',
}

GUEST_SCRIPTS = {
    "vm/setup.sh": "#!/bin/bash\necho setup\n",
    "vm/versions.sh": r'''#!/bin/bash
touch "$MF_SIM/versions_ran"
echo "kvm_boot: sim"
exit "${SIM_VERSIONS_RC:-0}"
''',
    # Waits until the sampler has listed the machines 3 times in the "sample" phase
    # (or, when SIM_KILL_SAMPLER ended it, until run.sh has reaped it), so a
    # scenario's "sample" phase is seen; writes the outputs and an end record.
    # Before it exits, it stops the sampler at its next sleep and waits until it
    # has: every clock reading of the sampler then comes before run.sh's end
    # reading, and every sample sees the "sample" phase.
    "vm/measure.sh": r'''#!/bin/bash
set -eu
[[ $1 == --out ]] && out=$2 && shift 2
echo "$*" >"$MF_SIM/measure_args"
echo measuring >"$MF_SIM/phase"
for ((i = 0; i < 600; i++)); do
  [[ -e $MF_SIM/killed_sampler || $(cat "$MF_SIM/sample_lists" 2>/dev/null | wc -l) -ge 3 ]] && break
  /bin/sleep 0.05
done
if [[ -e $MF_SIM/killed_sampler ]]; then
  pid=$(cat "$MF_SIM/killed_sampler")
  for ((i = 0; i < 600; i++)); do ps -p "$pid" >/dev/null || break; /bin/sleep 0.05; done
  if ps -p "$pid" >/dev/null; then echo "stand-in measure.sh: the killed sampler was not reaped" >&2; exit 98; fi
else
  [[ $(cat "$MF_SIM/sample_lists" 2>/dev/null | wc -l) -ge 3 ]] ||
    { echo "stand-in measure.sh: the sampler took fewer than 3 samples" >&2; exit 98; }
  touch "$MF_SIM/park"
  for ((i = 0; i < 600; i++)); do [[ -e $MF_SIM/parked ]] && break; /bin/sleep 0.05; done
  [[ -e $MF_SIM/parked ]] || { echo "stand-in measure.sh: the sampler did not stop" >&2; exit 98; }
fi
if [[ -n ${SIM_HOST_SLEPT:-} ]]; then
  printf '%s Sleep               \tEntering Sleep state due to Idle Sleep\n' "$(/bin/date '+%Y-%m-%d %H:%M:%S %z')" \
    >>"$MF_SIM/pmlog"
fi
# an automatic upgrade in the guest during the measurement
[[ -z ${SIM_PACKAGE_CHANGE:-} ]] || python3 -I "$SIM_GQ_STANDINS/standin.py" change "$SIM_PACKAGE_CHANGE"
mkdir -p "$out/pcap" "$out/console"
echo '{"kind":"config"}' >"$out/samples.jsonl"
echo '{"kind":"end","failed_checks":0,"failed_copies":2,"missing_readings_total":3}' >>"$out/samples.jsonl"
echo cap >"$out/pcap/a.txt"
echo log >"$out/console/a.log"
[[ -z ${SIM_LEAK:-} ]] || printf '%s\n' "$SIM_LEAK" >>"$out/console/a.log"  # as a guest's own output could
echo none >"$out/conntrack-events.txt"
echo measured >"$MF_SIM/phase"
exit "${SIM_MEASURE_RC:-0}"
''',
    "vm/summarize.py": r'''import sys
from pathlib import Path
d = Path(sys.argv[1])
(d / "summary.md").write_text("# summary\n")
(d / "summary.json").write_text("{}\n")
''',
}


@unittest.skipUnless(IN_GIT, "needs a git checkout: run.sh copies and hashes the tracked files")
class RunSim(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="mf-run-sim."))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        # The repository holds the slice and, beside it, lib/ (guest-quiet), as the real one does.
        self.bin, self.sim, self.root = self.tmp / "bin", self.tmp / "sim", self.tmp / "repo"
        self.repo = self.root / "compute-fork"
        for d in (self.bin, self.sim, self.root, self.repo):
            d.mkdir()
        # The guest's / as guest-quiet reads it: dpkg's status, apt's logs, the units' states.
        self.guest_root = self.sim / "guest-root"
        standin.make_guest(self.guest_root)
        for name, text in STANDINS.items():
            (self.bin / name).write_text(text)
            (self.bin / name).chmod(0o755)
        (self.sim / "clock").write_text("1700000000\n")
        files = subprocess.run(["git", "ls-files", "-z", "--", ".", ":!results"], cwd=SLICE, check=True,
                               capture_output=True).stdout.decode().split("\0")
        for f in filter(None, files):
            (self.repo / f).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(SLICE / f, self.repo / f)
        for f, text in GUEST_SCRIPTS.items():
            (self.repo / f).write_text(text)
        (self.repo / "results").mkdir()
        (self.repo / "results" / "earlier.txt").write_text("from an earlier run\n")
        shutil.copytree(LIB, self.root / "lib")
        git = ["git", "-C", str(self.root), "-c", "user.name=sim", "-c", "user.email=sim@example.invalid"]
        subprocess.run(git + ["init", "-q"], check=True)
        subprocess.run(git + ["add", "-A"], check=True)
        subprocess.run(git + ["commit", "-qm", "sim"], check=True)
        # Ignored, so not in git status: it must not be copied into the VM.
        (self.repo / "vm" / "__pycache__").mkdir()
        (self.repo / "vm" / "__pycache__" / "stale.pyc").write_text("untracked\n")

    def run_sh(self, *args, lang="C", extra=None, **scenario):
        standins = self.root / "lib" / "guest-quiet-standins"
        env = {"PATH": f"{standins}:{self.bin}:/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(self.tmp),
               "TMPDIR": str(self.tmp), "MF_SIM": str(self.sim), "LANG": lang,
               "MF_GUEST_QUIET_ROOT": str(self.guest_root), "SIM_GQ_STANDINS": str(standins)} | (extra or {})
        env |= {f"SIM_{k.upper()}": str(v) for k, v in scenario.items()}
        p = subprocess.run([BASH, str(self.repo / "run.sh"), *args], env=env, stdout=subprocess.PIPE,
                           stderr=subprocess.STDOUT, text=True, errors="replace", timeout=120)
        self.out = p.stdout
        return p.returncode

    def results(self):
        return sorted(p.name for p in (self.repo / "results").iterdir())

    def assert_rejected(self, rc, message):
        self.assertEqual(rc, 1, self.out)
        self.assertIn(message, self.out)
        self.assertIn("results/ is unchanged; output stays in ", self.out)
        self.assertEqual(self.results(), ["earlier.txt"])
        self.assertEqual((self.sim / "vmstate").read_text(), "Stopped")

    def assert_refused(self, rc, message):
        self.assertEqual(rc, 1, self.out)
        self.assertIn(message, self.out)
        self.assertFalse((self.sim / "measure_args").exists(), "measure.sh ran")
        self.assertEqual(self.results(), ["earlier.txt"])

    def test_full_run_reaches_acceptance_under_bash_3_2(self):
        # The run that failed with "MEASURE_ARGS[@]: unbound variable" before measuring.
        rc = self.run_sh()
        self.assertEqual(rc, 0, self.out)
        self.assertEqual((self.sim / "caffeinate_interpreter").read_text().strip(), BASH)
        self.assertEqual((self.sim / "measure_args").read_text().strip(), "")
        self.assertEqual(self.results(), ["conntrack-events.txt", "console", "lima-machines-during-run.txt", "measure.log", "pcap",
                                          "samples.jsonl", "summary.json", "summary.md", "timesync-journal.txt",
                                          "versions.txt"])
        # The counts are the last line, after the VM was stopped.
        self.assertTrue(self.out.endswith("[run] stopping VM mf-compute-fork\n[run] results in results/ (summary.md)\n"
                                          "[run] measure.sh counted 0 failed checks, 2 failed copies (no answer), "
                                          "3 missing diagnostic readings\n"), self.out)
        self.assertEqual((self.sim / "vmstate").read_text(), "Stopped")
        # Only tracked files went in, and other machines are only counted.
        guest = self.sim / "guest"
        self.assertTrue((guest / "run.sh").exists() and (guest / "lima.yaml").exists())
        self.assertFalse((guest / "vm" / "__pycache__").exists())
        self.assertFalse((guest / "results").exists())
        res = self.repo / "results"
        # The recorded hash covers the tracked files outside results/ and README.md, which is not copied in.
        self.assertFalse((guest / "README.md").exists())
        names = subprocess.run(["git", "ls-files", "-z", "--", ".", ":!results", ":!README.md"], cwd=self.repo,
                               check=True, capture_output=True).stdout.decode().split("\0")
        lines = "".join(f"{hashlib.sha256((self.repo / n).read_bytes()).hexdigest()}  {n}\n" for n in names if n)
        self.assertIn(f"outside results/ and README.md): {hashlib.sha256(lines.encode()).hexdigest()}\n",
                      (res / "versions.txt").read_text())
        # The guest-quiet helper runs in every run but is outside this directory: its own hashes, and its clean state.
        helper = [hashlib.sha256((self.root / "lib" / n).read_bytes()).hexdigest() for n in ("guest-quiet.sh",
                                                                                         "guest-quiet.py")]
        self.assertIn("guest-quiet helper measurements/lib/guest-quiet.sh and measurements/lib/guest-quiet.py (not in the source "
                      "hash): "
                      f"SHA-256 {helper[0]}, SHA-256 {helper[1]}\n", (res / "versions.txt").read_text())
        self.assertIn("uncommitted changes under measurements/compute-fork and in measurements/lib/guest-quiet.sh and "
                      "measurements/lib/guest-quiet.py at start: 0\n", (res / "versions.txt").read_text())
        samples = (res / "lima-machines-during-run.txt").read_text()
        self.assertRegex(samples, r"(?m)^sample \d+ \S+ \S+ load averages \{ [\d.]+ [\d.]+ [\d.]+ \}$")
        self.assertIn("  other Lima machines (not named mf-*): 2, of which 1 Running\n", samples)
        self.assertIn("  mf-neighbour Stopped vz aarch64", samples)
        for f in res.rglob("*"):
            if f.is_file():
                self.assertNotIn("privatebox", f.read_text(), f)
        self.assertIn("kvm_boot: sim", (res / "versions.txt").read_text())
        # the clock services' journal comes from this sim's journalctl, which guest-quiet's stand-in hands it to
        self.assertEqual((res / "timesync-journal.txt").read_text(), "-- No entries --\n-- No entries --\n")
        self.assertRegex((res / "versions.txt").read_text(), r"(?m)^guest package state from the measurement's start "
                                                             r"to its end \(.*\): unchanged$")

    # guest-quiet (../lib/README.md): the order of the VM commands run.sh sent, as the stand-in limactl logged them.
    def vm_steps(self):
        steps = []
        for line in (self.sim / "calls").read_text().splitlines():
            for step in ("python3 -I -B - quiet", "python3 -I -B - start", "vm/setup.sh", "vm/measure.sh", "python3 -I -B - end"):
                if line.startswith("shell ") and step in line:
                    steps.append(step.split()[-1])
        return steps

    def test_the_package_jobs_are_masked_before_setup_and_checked_around_the_measurement(self):
        rc = self.run_sh()
        self.assertEqual(rc, 0, self.out)
        self.assertEqual(self.vm_steps(), ["quiet", "vm/setup.sh", "start", "vm/measure.sh", "end"])
        self.assertIn("systemctl mask apt-daily.timer apt-daily-upgrade.timer unattended-upgrades.service",
                      (self.guest_root / "standin" / "calls").read_text().splitlines())

    def test_a_guest_whose_packages_changed_during_the_measurement_rejects_the_run(self):
        # browser-determinism's repeat: an automatic upgrade changed 21 packages while it measured
        for args in ((), ("--quick",)):
            with self.subTest(args=args):
                self.setUp()
                rc = self.run_sh(*args, package_change="dpkg")
                self.assertEqual(rc, 1, self.out)
                self.assertIn("[run] the guest's package state changed during the measurement or could not be read; "
                              "the run's timings are not valid:\npackages_changed\n", self.out)
                self.assertFalse((self.repo / "quick-results").exists())
                self.assertEqual(self.results(), ["earlier.txt"])
                stage = Path(self.out.rsplit("output stays in ", 1)[1].split()[0])
                self.assertIn(": changed or not read: packages_changed\n", (stage / "versions.txt").read_text())

    def test_a_guest_whose_package_jobs_cannot_be_masked_is_not_measured(self):
        rc = self.run_sh(extra={"GQ_STANDIN_MASK_FAILS": "1"})
        self.assert_refused(rc, "the guest's automatic package jobs could not be masked, so nothing was measured:\n"
                                "not_masked apt-daily.timer\n")
        self.assertEqual(self.vm_steps(), ["quiet"])
        self.assertEqual((self.sim / "vmstate").read_text(), "Stopped")

    def test_another_measurement_machine_at_the_start_refuses_the_run(self):
        rc = self.run_sh(other_running="start")
        self.assert_refused(rc, "a full run needs the Mac to itself; other measurement machines are running:\n"
                                "mf-neighbour Running")
        self.assertFalse((self.sim / "vmstate").exists(), "the VM was created")

    def test_a_failed_listing_at_the_start_refuses_the_run(self):
        rc = self.run_sh(list_fails="start")
        self.assert_refused(rc, "limactl list failed, so it cannot be shown that no other measurement machine")
        self.assertFalse((self.sim / "vmstate").exists(), "the VM was created")

    def test_another_measurement_machine_in_a_sample_rejects_the_run(self):
        rc = self.run_sh(other_running="sample")
        self.assert_rejected(rc, "other measurement machines were running during the measurement; the run's "
                                 "timings are not valid\nmf-neighbour Running")

    def test_another_measurement_machine_at_the_end_rejects_the_run(self):
        rc = self.run_sh(other_running="end")
        self.assert_rejected(rc, "other measurement machines were running during the measurement")
        stage = Path(self.out.rsplit("output stays in ", 1)[1].split()[0])
        end_block = (stage / "lima-machines-during-run.txt").read_text().rsplit("\nend ", 1)[1]
        self.assertIn("  mf-neighbour Running", end_block)

    def test_a_failed_listing_in_a_sample_rejects_the_run(self):
        rc = self.run_sh(list_fails="sample")
        self.assert_rejected(rc, "samples could not read Lima's machine list; the run's timings are not valid")

    def test_a_failed_listing_at_the_end_rejects_the_run(self):
        rc = self.run_sh(list_fails="end")
        self.assert_rejected(rc, "limactl list failed at the end of the measurement; the run's timings are not valid")

    def test_a_sampler_that_died_rejects_the_run(self):
        rc = self.run_sh(kill_sampler=1)
        self.assert_rejected(rc, "the machine sampler died during the measurement")

    def test_a_gap_between_samples_rejects_the_run(self):
        # Every clock reading 100 s after the last: fewer samples than the run's length calls for.
        rc = self.run_sh(date_step=100)
        self.assert_rejected(rc, "the machine samples left a gap of 100 s (more than 75 s), so a machine could have "
                                 "run unseen")

    def test_one_late_sample_is_tolerated(self):
        # Every clock reading 70 s after the last: each sample late, none missing in a row.
        rc = self.run_sh(date_step=70)
        self.assertEqual(rc, 0, self.out)
        record = (self.repo / "results" / "lima-machines-during-run.txt").read_text().splitlines()
        times = [int(line.split()[1]) for line in record if line.startswith(("sample ", "end "))]
        self.assertGreaterEqual(len(times), 4, record)
        self.assertEqual({b - a for a, b in zip(times, times[1:])}, {70}, record)

    def test_a_host_sleep_rejects_the_run(self):
        rc = self.run_sh(host_slept=1)
        self.assert_rejected(rc, "the host slept during the measurement; its timings are not valid")

    def test_uncommitted_changes_refuse_a_full_run(self):
        (self.repo / "vm" / "new.sh").write_text("echo\n")
        rc = self.run_sh()
        self.assert_refused(rc, "a full run needs a clean tree; uncommitted changes under compute-fork/ or in "
                                "../lib/guest-quiet.sh or ../lib/guest-quiet.py:\n?? vm/new.sh")
        self.assertFalse((self.sim / "vmstate").exists(), "the VM was created")

    def test_uncommitted_changes_to_the_guest_quiet_helper_refuse_a_full_run(self):
        for name in ("guest-quiet.py", "guest-quiet.sh"):
            with self.subTest(name):
                helper = self.root / "lib" / name
                kept = helper.read_bytes()
                with open(helper, "a") as f:
                    f.write("# changed\n")
                rc = self.run_sh()
                helper.write_bytes(kept)
                self.assert_refused(rc, f" M ../lib/{name}")
                self.assertFalse((self.sim / "vmstate").exists(), "the VM was created")

    def test_a_failed_versions_check_refuses_the_run_before_measuring(self):
        rc = self.run_sh(versions_rc=1)
        self.assert_refused(rc, "versions.sh failed, so nothing was measured")
        self.assertTrue((self.sim / "versions_ran").exists())
        self.assertEqual((self.sim / "vmstate").read_text(), "Stopped")

    def test_a_failed_measure_sh_rejects_the_run(self):
        rc = self.run_sh(measure_rc=1)
        self.assert_rejected(rc, "measure.sh exited 1 (a failed check or an error)")
        self.assertTrue(self.out.endswith("[run] measure.sh counted 0 failed checks, 2 failed copies (no answer), "
                                          "3 missing diagnostic readings\n"), self.out)

    def assert_leak(self, rc, pattern):
        # rejected, with the stand-in guest's log listed under the pattern's number
        self.assert_rejected(rc, f"[run] the output contains pattern {pattern} (")
        listed = self.out.split(f"contains pattern {pattern} (", 1)[1].split("\n", 1)[1].split("[run]", 1)[0]
        self.assertEqual(listed, "  console/a.log\n", self.out)

    def test_output_naming_the_user_the_host_a_home_path_the_time_zone_its_city_or_the_battery_is_rejected(self):
        user = pwd.getpwuid(os.getuid()).pw_name
        host = subprocess.run(["/usr/sbin/scutil", "--get", "LocalHostName"], capture_output=True, text=True,
                              check=True).stdout.strip()
        for leak, pattern in [(f"/x/{user.upper()}/y", 1), (f"{host.lower()}.local", 2), ("see /Users/x/y", 3),
                              ("see /home/x/y", 4), ("tz asia/tokyo", 5), ("in tokyo at noon", 6), ("in Tokyo.", 6),
                              ('{"place":"Tokyo"}', 6), ("Tokyo, first on its line", 6),
                              ("-InternalBattery-0 (id removed)", 7), ("battery (id=4242)", 7)]:
            with self.subTest(pattern=pattern, leak=leak if pattern > 2 else "(a name of this machine, not shown)"):
                self.setUp()
                self.assert_leak(self.run_sh(leak=leak), pattern)

    def test_a_name_after_an_invalid_utf8_byte_rejects_the_run(self):
        # The host's grep (BSD) finds no match after a byte that is not UTF-8 when the locale is UTF-8, so the scan
        # runs in the C locale. 0xe9 reaches the output as the guest's own bytes would.
        user = pwd.getpwuid(os.getuid()).pw_name
        for leak, pattern in [(f'{{"e":"caf\udce9"}} {user}', 1), ('{"e":"caf\udce9"} in Tokyo', 6),
                              ('{"e":"caf\udce9"} -InternalBattery-0', 7), ('{"e":"caf\udce9"} (id=4242)', 7)]:
            with self.subTest(pattern=pattern, leak=leak if pattern > 1 else "(the user name)"):
                self.setUp()
                self.assert_leak(self.run_sh(lang="en_US.UTF-8", leak=leak), pattern)

    def test_a_city_with_an_underscore_is_found_written_with_a_space_or_the_underscore(self):
        for leak in ("in new york at noon", "tz_new_york.log"):
            with self.subTest(leak=leak):
                self.setUp()
                self.assert_leak(self.run_sh(leak=leak, zone="America/New_York"), 6)

    def test_a_city_inside_a_longer_word_or_a_zone_as_an_offset_is_not_a_leak(self):
        for zone, leak in [("Asia/Tokyo", "Tokyoites x Tokyo2 Tokyos at +0900 UTC"),
                           ("America/New_York", "New Yorkers x New_Yorky")]:
            with self.subTest(zone=zone):
                self.setUp()
                rc = self.run_sh(leak=leak, zone=zone)
                self.assertEqual(rc, 0, self.out)

    def test_a_time_zone_that_cannot_be_read_rejects_the_run(self):
        rc = self.run_sh(zone_unreadable=1)
        self.assert_rejected(rc, "[run] the output could not be checked for patterns 5 and 6 (the host's time zone): "
                                 "it could not be read")

    def test_each_part_of_a_three_part_zone_after_its_region_is_found_as_a_whole_word(self):
        for leak in ("from Argentina.", "in buenos aires"):
            with self.subTest(leak=leak):
                self.setUp()
                self.assert_leak(self.run_sh(leak=leak, zone="America/Argentina/Buenos_Aires"), 6)
        self.setUp()
        rc = self.run_sh(leak="Argentinas x Buenos_Airesy", zone="America/Argentina/Buenos_Aires")
        self.assertEqual(rc, 0, self.out)

    def test_a_user_name_or_host_name_that_cannot_be_read_or_a_failed_search_rejects_the_run(self):
        for scenario, message in [
                ({"id_unreadable": 1}, "pattern 1 (the local user name): it could not be read"),
                ({"host_unreadable": 1}, "pattern 2 (the host name): it could not be read"),
                ({"grep_fails": 1}, "pattern 3 (a path under /Users/): grep exited 2")]:
            with self.subTest(**scenario):
                self.setUp()
                self.assert_rejected(self.run_sh(**scenario), f"[run] the output could not be checked for {message}")

    def test_a_quick_run_notes_another_machine_and_keeps_its_output(self):
        rc = self.run_sh("--quick", other_running="sample")
        self.assertEqual(rc, 0, self.out)
        self.assertIn("[run] note: other measurement machines were running during the measurement", self.out)
        self.assertEqual((self.sim / "measure_args").read_text().strip(), "--quick")
        self.assertTrue((self.repo / "quick-results" / "summary.md").exists())
        self.assertEqual(self.results(), ["earlier.txt"])


if __name__ == "__main__":
    if not IN_GIT:
        print(f"test_run_sim.py: skipped, it needs a git checkout ({SLICE} is not in one)", file=sys.stderr)
    unittest.main()
