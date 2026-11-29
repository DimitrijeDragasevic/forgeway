"""Simulation of run.sh on the host: python3 -I test_run_sim.py (run from vm/, on macOS).

run.sh runs under /bin/bash (3.2 on macOS) in a throwaway git repository that
holds this directory's tracked files and, beside them, ../lib (the census of the
host's virtual machines), with stand-ins first on PATH for limactl, pmset,
readlink (the host's time zone, so no test depends on the machine's), caffeinate, sleep, date, journalctl, and the ps, lsof and footprint the census reads, and
with stand-ins
for the scripts it runs in the VM (setup.sh, versions.sh, measure.sh,
summarize.py). The stand-in limactl runs "VM" commands on the host, in a
directory that stands for the VM's /tmp/mf-restore-network*, and reports a
machine list that a scenario can change per phase of the run: "start" (before
measure.sh starts), "sample" (while it runs) and "end" (after it ended); the
stand-in ps lists the virtual machines of a scenario and can fail per phase.
Each test proves one rule of what a full run refuses at the start or rejects
at the end, or the path to acceptance."""
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

SLICE = Path(__file__).resolve().parent.parent
BASH = "/bin/bash"
# run.sh copies and hashes this directory's tracked files, so the simulation takes them from a git checkout.
IN_GIT = subprocess.run(["git", "rev-parse", "--is-inside-work-tree"], cwd=SLICE, capture_output=True).returncode == 0
LIB = SLICE.parent / "lib"
# The census's CPU limit for the other virtual machines, from the helper: loads are set as shares of it.
LIMIT_TEXT = subprocess.run(["bash", str(LIB / "vm-census.sh"), "limit"], check=True, capture_output=True,
                            text=True).stdout.strip()
LIMIT = float(LIMIT_TEXT)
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
    return a.replace("mf-restore-network:", "").replace("/tmp/mf-restore-network", path("guest"))
with open(path("calls"), "a") as f:
    f.write(" ".join(args) + "\n")
cmd = args[0]
if cmd == "--version":
    print("limactl version 0.0-sim")
elif cmd == "list":
    state = read("vmstate")
    if "{{.Dir}}" in " ".join(args):  # the census: the machine's state, and its directory where Lima keeps it
        lima_home = os.environ.get("LIMA_HOME") or os.path.join(os.environ["HOME"], ".lima")
        if state:
            print(f"mf-restore-network|{state}|{lima_home}/mf-restore-network")
        print(f"privatebox|Running|{path('colima')}/privatebox")
        sys.exit(0)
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
        print(f"mf-restore-network {state} vz aarch64 cpus=4 memory=4GiB")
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
    # limactl copy reads as the VM's user, not as root, which wrote the output: what others cannot read is refused.
    for src in [a for a in rest if a != "-r"][:-1]:
        for top, dirs, files in os.walk(src) if os.path.isdir(src) else [("", [], [src])]:
            for p in [top] * bool(top) + [os.path.join(top, n) for n in files]:
                need = 0o005 if os.path.isdir(p) else 0o004
                if os.path.exists(p) and os.stat(p).st_mode & need != need:
                    sys.exit(f"stand-in limactl copy: {p}: Permission denied")
    sys.exit(subprocess.call(["cp", "-R"] + [a for a in rest if a != "-r"]))
else:
    sys.exit(f"stand-in limactl: unknown command {args}")
'''

# ps, for the census: launchd, the machine's VM process (pid 500) while it is Running, and the virtual machines of
# MF_SIM/vms ("pid start-epoch since-epoch cpu-rate rss-kib": rate cores of CPU since since-epoch); fails in the phase
# SIM_PS_FAILS names, or kills the census helper silently in the phase SIM_PS_DIES names. Any other call is the real ps.
PS = r'''#!/usr/bin/env python3
import os, sys, time
args = sys.argv[1:]
if args != ["-A", "-o", "pid=", "-o", "lstart=", "-o", "time=", "-o", "rss=", "-o", "comm="]:
    os.execv("/bin/ps", ["ps"] + args)
sim = os.environ["MF_SIM"]
def read(name):
    try:
        return open(os.path.join(sim, name)).read()
    except FileNotFoundError:
        return ""
phase = {"measuring": "sample", "measured": "end"}.get(read("phase").strip(), "start")
if os.environ.get("SIM_PS_FAILS") == phase:
    sys.exit("ps: stand-in failure")
if os.environ.get("SIM_PS_SLOW") == phase:
    # A sample that takes 3 s: its pid is written once it has started.
    with open(os.path.join(sim, "slow_sample.part"), "w") as f:
        f.write(f"{os.getpid()}\n")
    os.rename(os.path.join(sim, "slow_sample.part"), os.path.join(sim, "slow_sample"))
    time.sleep(3)
if os.environ.get("SIM_PS_DIES") == phase:
    # Kill the census helper itself (its outermost process, not the subshell reading ps), before it prints anything.
    import subprocess
    def ps_field(field, pid):
        return subprocess.run(["/bin/ps", "-o", field + "=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
    pid = os.getppid()
    while "vm-census.sh" in ps_field("command", ps_field("ppid", pid)):
        pid = int(ps_field("ppid", pid))
    os.kill(pid, 9)
    sys.exit(1)
x = ("/System/Library/Frameworks/Virtualization.framework/Versions/A/XPCServices/"
     "com.apple.Virtualization.VirtualMachine.xpc/Contents/MacOS/com.apple.Virtualization.VirtualMachine")
now = time.time()
print("    1 Mon Nov 23 09:00:00 2026      1:02.03   1024 /sbin/launchd")
vms = read("vms").splitlines()
if read("vmstate").strip() == "Running":
    vms.insert(0, f"500 1690000000 {now} 2 4194304")
for line in vms:
    pid, start, since, rate, rss = line.split()
    cpu = float(rate) * (now - float(since))
    lstart = time.strftime("%a %b %e %H:%M:%S %Y", time.localtime(int(start)))
    print(f"{int(pid):5d} {lstart} {int(cpu // 60)}:{cpu % 60:05.2f} {int(rss):6d} {x}")
'''

STANDINS = {
    "limactl": LIMACTL,
    "ps": PS,
    # lsof -t FILE, for the census: the machine's VM process holds its disk while it is Running; like lsof, exit 1
    # when no process holds the file
    "lsof": r'''#!/bin/bash
if [[ $* == "-t ${LIMA_HOME:-$HOME/.lima}/mf-restore-network/disk" && $(cat "$MF_SIM/vmstate" 2>/dev/null) == Running ]]; then
  echo 500; exit 0
fi
exit 1
''',
    # footprint -f bytes --noCategories -p P..., for the census's memory read: a block for each asked VM that ps lists
    # (as ps, by MF_SIM/vms and vmstate), as footprint prints it, with a footprint of a quarter of its resident memory
    # there (the machine: 1024 MiB, other VM 701: 75 MiB), so a figure taken from ps's rss would show. Any other call
    # fails, so no test reaches the host's footprint.
    "footprint": r'''#!/bin/bash
[[ "$1 $2 $3" == "-f bytes --noCategories" ]] || { echo "stand-in footprint: unknown arguments $*" >&2; exit 2; }
shift 3; want=" "
while [[ $# -ge 2 && $1 == -p ]]; do want+="$2 "; shift 2; done
[[ $# == 0 ]] || { echo "stand-in footprint: unknown arguments $*" >&2; exit 2; }
{ [[ $(cat "$MF_SIM/vmstate" 2>/dev/null) != Running ]] || echo "500 - - - 4194304"; cat "$MF_SIM/vms" 2>/dev/null; } |
while read -r pid _ _ _ rss; do
  [[ $want != *" $pid "* ]] || printf 'com.apple.Virtualization.VirtualMachine [%s]: 64-bit    Footprint: %s B (16384 bytes per page)\n\nAuxiliary data:\n    phys_footprint: %s B\n\n' "$pid" "$((rss * 256))" "$((rss * 256))"
done
exit 0
''',
    # The host's time zone, as run.sh reads it from /etc/localtime: the scenario's, never the machine's.
    "readlink": r'''#!/bin/bash
if [[ $* == /etc/localtime ]]; then echo "/var/db/timezone/zoneinfo/${SIM_ZONE:-Asia/Tokyo}"; exit 0; fi
exec /usr/bin/readlink "$@"
''',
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
echo $$ >"$MF_SIM/measure_pid"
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
# a virtual machine that starts late in the measurement, idle: after the sampler stopped, so only the census at the
# end can see it
# an automatic upgrade in the guest during the measurement
[[ -z ${SIM_PACKAGE_CHANGE:-} ]] || python3 -I "$SIM_GQ_STANDINS/standin.py" change "$SIM_PACKAGE_CHANGE"
[[ -z ${SIM_NEW_VM:-} ]] || echo "702 $(/bin/date +%s) $(/usr/bin/perl -MTime::HiRes=time -e 'printf "%.3f", time') 0 102400" >>"$MF_SIM/vms"
if [[ -n ${SIM_HOST_SLEPT:-} ]]; then
  printf '%s Sleep               \tEntering Sleep state due to Idle Sleep\n' "$(/bin/date '+%Y-%m-%d %H:%M:%S %z')" \
    >>"$MF_SIM/pmlog"
fi
mkdir -p "$out/criu-logs"
echo '{"kind":"config"}' >"$out/samples.jsonl"
echo '{"kind":"end"}' >>"$out/samples.jsonl"
echo log >"$out/criu-logs/dump-default-1.log"
[[ -z ${SIM_LEAK:-} ]] || { echo "path $SIM_LEAK" >>"$out/criu-logs/dump-default-1.log"; echo "$SIM_LEAK" >>"$out/samples.jsonl"; }
# CRIU writes its logs with mode 0600, and measure.sh's copies keep it.
chmod 0600 "$out/criu-logs/dump-default-1.log"
echo measured >"$MF_SIM/phase"
exit "${SIM_MEASURE_RC:-0}"
''',
    # Writes the summary with its counts and exits as a scenario says (1: a failed check).
    "vm/summarize.py": r'''import json, os, sys
from pathlib import Path
d = Path(sys.argv[1])
rc = int(os.environ.get("SIM_SUMMARIZE_RC", "0"))
(d / "summary.md").write_text("# summary\n")
(d / "summary.json").write_text(json.dumps({"counts": {"failed_checks": rc, "failed_copies": 2,
                                                       "missing_readings": 3, "lost_pins": 4}}) + "\n")
sys.exit(rc)
''',
}


@unittest.skipUnless(IN_GIT, "needs a git checkout: run.sh copies and hashes the tracked files")
class RunSim(unittest.TestCase):
    locale = {}  # extra environment of run.sh, set by a test that needs a locale

    def setUp(self):
        self.locale = {}
        self.tmp = Path(tempfile.mkdtemp(prefix="mf-run-sim."))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        # The repository holds the slice and, beside it, lib/, as the real one does.
        self.bin, self.sim, self.root = self.tmp / "bin", self.tmp / "sim", self.tmp / "repo"
        self.repo = self.root / "restore-network"
        for d in (self.bin, self.sim, self.root, self.repo):
            d.mkdir()
        for name, text in STANDINS.items():
            (self.bin / name).write_text(text)
            (self.bin / name).chmod(0o755)
        (self.sim / "clock").write_text("1700000000\n")
        # The guest's / as guest-quiet reads it: dpkg's status, apt's logs, the units' states.
        self.guest_root = self.sim / "guest-root"
        standin.make_guest(self.guest_root)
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

    def env(self, **scenario):
        standins = self.root / "lib" / "guest-quiet-standins"
        env = {"PATH": f"{standins}:{self.bin}:/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(self.tmp),
               "TMPDIR": str(self.tmp), "MF_SIM": str(self.sim), "LANG": "C",
               "MF_GUEST_QUIET_ROOT": str(self.guest_root), "SIM_GQ_STANDINS": str(standins)} | self.locale
        return env | {f"SIM_{k.upper()}": str(v) for k, v in scenario.items()}

    def run_sh(self, *args, **scenario):
        p = subprocess.run([BASH, str(self.repo / "run.sh"), *args], env=self.env(**scenario), stdout=subprocess.PIPE,
                           stderr=subprocess.STDOUT, text=True, timeout=120)
        self.out = p.stdout
        return p.returncode

    def other_vm(self, share):
        """Another virtual machine, started days ago, using a share of the census's CPU limit from now on."""
        with open(self.sim / "vms", "a") as f:
            f.write(f"701 1690000000 {time.time()} {share * LIMIT} 307200\n")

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
        self.assertEqual(self.results(), ["criu-logs", "lima-machines-during-run.txt", "measure.log", "samples.jsonl",
                                          "summary.json", "summary.md", "timesync-journal.txt", "versions.txt"])
        # CRIU's log is 0600 and root's in the VM, and limactl copy reads as the VM's user: the first quick run was
        # rejected for "criu-logs/ is missing in the VM".
        self.assertEqual((self.repo / "results" / "criu-logs" / "dump-default-1.log").read_text(), "log\n")
        # The counts are the last line, after the VM was stopped.
        self.assertTrue(self.out.endswith("[run] stopping VM mf-restore-network\n[run] results in results/ (summary.md)\n"
                                          "[run] summarize.py counted 0 failed checks, 2 failed copies (no answer), "
                                          "3 missing readings, 4 lost pins\n"), self.out)
        self.assertEqual((self.sim / "vmstate").read_text(), "Stopped")
        # Ending the sampler prints no job report ("Terminated: 15 sample_machines").
        self.assertNotIn("Terminated", self.out)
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
        self.locale = {"GQ_STANDIN_MASK_FAILS": "1"}
        rc = self.run_sh()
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

    def test_output_naming_the_user_the_host_its_time_zone_a_home_path_or_the_battery_is_rejected(self):
        # Every matching file is named, and only its name is printed, not the text that matched.
        host = subprocess.run(["/usr/sbin/scutil", "--get", "LocalHostName"], capture_output=True, text=True,
                              check=True).stdout.strip()
        user = subprocess.run(["id", "-un"], capture_output=True, text=True, check=True).stdout.strip()
        zone, city = "Asia/Tokyo", "Tokyo"
        for leak, what in [(f"/x/{user.upper()}/y", "the local user name"), (f"{host.lower()}.local", "the host name"),
                           (f"tz {zone}", "the host's time zone"),
                           (f"in {city.lower()} at noon", "the host's time zone city"),
                           (f"in {city.lower()}.", "the host's time zone city"),
                           (f'"{city}"', "the host's time zone city"),
                           ("/Users/someone/x", "a path under /Users/"), ("/home/someone.guest/x", "a path under /home/"),
                           ("InternalBattery-0", "the battery's id")]:
            with self.subTest(what=what):
                self.setUp()
                rc = self.run_sh(leak=leak)
                self.assert_rejected(rc, f"[run] the output contains {what}, in:\n")
                listed = self.out.split(f"contains {what}, in:\n", 1)[1].split("[run]", 1)[0]
                self.assertEqual(sorted(listed.splitlines()), ["  criu-logs/dump-default-1.log", "  samples.jsonl"])

    def test_a_line_with_an_invalid_utf8_byte_before_the_name_is_still_checked_in_a_utf8_locale(self):
        # BSD grep in a UTF-8 locale finds nothing after an invalid byte (a cp1252 e-acute); run.sh must not depend on it.
        user = subprocess.run(["id", "-un"], capture_output=True, text=True, check=True).stdout.strip()
        for leak, what in [(f'{{"e":"caf\udce9"}} {user}', "the local user name"),
                           ('{"e":"caf\udce9"} in Tokyo', "the host's time zone city")]:
            with self.subTest(what=what):
                self.setUp()
                self.locale = {"LC_ALL": "en_US.UTF-8"}
                rc = self.run_sh(leak=leak, zone="Asia/Tokyo")
                self.assert_rejected(rc, f"[run] the output contains {what}, in:\n")

    def test_a_city_at_the_very_start_of_a_line_is_still_found(self):
        # Boundary pin of the whole-word match: the old substring search found this too, so it does not prove the
        # change; it fails if the "^" alternative is dropped from word() in run.sh, which would miss a city with
        # nothing before it on its line. The stand-in writes the leak to samples.jsonl as a line of its own and to
        # the log after "path ", so only samples.jsonl has a line that begins with the city: it must be listed.
        rc = self.run_sh(leak="Tokyo, then nothing else", zone="Asia/Tokyo")
        self.assert_rejected(rc, "[run] the output contains the host's time zone city, in:\n")
        listed = self.out.split("contains the host's time zone city, in:\n", 1)[1].split("[run]", 1)[0]
        self.assertIn("  samples.jsonl", listed.splitlines())

    def test_a_city_with_an_underscore_is_found_written_with_a_space_or_an_underscore(self):
        for zone, leak in [("America/New_York", "in new york at noon"), ("America/New_York", "tz_new_york.log"),
                           ("America/New_York", "New_York")]:
            with self.subTest(zone=zone, leak=leak):
                self.setUp()
                rc = self.run_sh(leak=leak, zone=zone)
                self.assert_rejected(rc, "[run] the output contains the host's time zone city, in:\n")

    def test_a_city_inside_a_longer_word_is_not_a_leak_but_the_whole_zone_name_is(self):
        # "Tokyoites" and "Tokyo2" are not the city; the same text with the zone's own name is.
        for zone, city in [("Asia/Tokyo", "Tokyo"), ("America/New_York", "New_York")]:
            with self.subTest(zone=zone):
                self.setUp()
                rc = self.run_sh(leak=f"{city.replace('_', ' ')}ers x{city}y {city}2 {city}s", zone=zone)
                self.assertEqual(rc, 0, self.out)
                self.setUp()
                rc = self.run_sh(leak=f"see {zone}.", zone=zone)
                self.assert_rejected(rc, "[run] the output contains the host's time zone, in:\n")

    def test_a_signal_during_a_census_sample_leaves_no_process_of_the_run(self):
        # run.sh ended by TERM while the sampler's census sample (3 s here) and the measurement run. Killing only the
        # sampler's shell left the sample, the census helper, the stand-in measure.sh and tee running after run.sh.
        def tree(root):
            rows = subprocess.run(["/bin/ps", "-A", "-o", "pid=,ppid="], capture_output=True, text=True,
                                  check=True).stdout.split()
            parent = dict(zip(map(int, rows[::2]), map(int, rows[1::2])))
            def below(p):
                while p > 1:
                    p = parent.get(p, 0)
                    if p == root:
                        return True
                return False
            return {p for p in parent if below(p)}
        def alive(pid):
            st = subprocess.run(["/bin/ps", "-o", "stat=", "-p", str(pid)], capture_output=True, text=True).stdout
            return st.strip() != "" and not st.strip().startswith("Z")
        with open(self.tmp / "out.txt", "w") as out:
            p = subprocess.Popen([BASH, str(self.repo / "run.sh")], env=self.env(ps_slow="sample"), stdout=out,
                                 stderr=subprocess.STDOUT, start_new_session=True)
        self.addCleanup(lambda: p.poll() is None and p.kill())
        for _ in range(600):
            if (self.sim / "slow_sample").exists() or p.poll() is not None:
                break
            time.sleep(0.05)
        self.assertTrue((self.sim / "slow_sample").exists(), (self.tmp / "out.txt").read_text())
        procs = tree(p.pid)
        self.addCleanup(lambda: [os.kill(q, 9) for q in procs if alive(q)])
        sample, measure = (int((self.sim / f).read_text()) for f in ("slow_sample", "measure_pid"))
        self.assertLessEqual({sample, measure}, procs, "the scenario did not reach a sample during the measurement")
        os.kill(p.pid, 15)
        p.wait(timeout=30)
        self.assertEqual(sorted(q for q in procs if alive(q)), [], "processes of the run outlived it")
        self.assertNotEqual(p.returncode, 0)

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
        self.assert_refused(rc, "a full run needs a clean tree; uncommitted changes under restore-network/ or in "
                                "../lib/vm-census.sh, ../lib/guest-quiet.sh or ../lib/guest-quiet.py:\n?? vm/new.sh")
        self.assertFalse((self.sim / "vmstate").exists(), "the VM was created")

    def test_uncommitted_changes_to_the_census_helper_refuse_a_full_run(self):
        with open(self.root / "lib" / "vm-census.sh", "a") as f:
            f.write("# changed\n")
        rc = self.run_sh()
        self.assert_refused(rc, " M ../lib/vm-census.sh")
        self.assertFalse((self.sim / "vmstate").exists(), "the VM was created")

    def test_a_failed_versions_check_refuses_the_run_before_measuring(self):
        rc = self.run_sh(versions_rc=1)
        self.assert_refused(rc, "versions.sh failed, so nothing was measured")
        self.assertTrue((self.sim / "versions_ran").exists())
        self.assertEqual((self.sim / "vmstate").read_text(), "Stopped")

    def test_a_failed_measure_sh_rejects_the_run(self):
        rc = self.run_sh(measure_rc=1)
        self.assert_rejected(rc, "measure.sh exited 1 (an error stopped the measurement)")
        self.assertTrue(self.out.endswith("[run] summarize.py counted 0 failed checks, 2 failed copies (no answer), "
                                          "3 missing readings, 4 lost pins\n"), self.out)

    def test_a_failed_check_in_summarize_rejects_the_run(self):
        rc = self.run_sh(summarize_rc=1)
        self.assert_rejected(rc, "summarize.py exited 1 (a failed check, listed in summary.md, or an error)")
        self.assertTrue(self.out.endswith("[run] summarize.py counted 1 failed checks, 2 failed copies (no answer), "
                                          "3 missing readings, 4 lost pins\n"), self.out)

    def test_a_quick_run_with_a_failed_check_is_rejected_too(self):
        # A quick run notes machine findings, but a failed check means its readings are wrong.
        rc = self.run_sh("--quick", summarize_rc=1)
        self.assertEqual(rc, 1, self.out)
        self.assertIn("summarize.py exited 1", self.out)
        self.assertFalse((self.repo / "quick-results").exists())

    # The census of the Virtualization.framework VMs on the host. Loads are shares of its limit far enough
    # from it (0.3, 3) that CPU times in hundredths of a second, over the runs of a second or two here, cannot move them across it.
    def test_an_idle_virtual_machine_running_from_the_start_is_accepted_and_reported_anonymously(self):
        self.other_vm(0.3)
        rc = self.run_sh()
        self.assertEqual(rc, 0, self.out)
        versions = (self.repo / "results" / "versions.txt").read_text()
        self.assertIn("  census verdict: pass\n", versions)
        self.assertRegex(versions, r"(?m)^  at the start: other VM 1 started \S+ \S+$")
        self.assertRegex(versions, r"census helper measurements/lib/vm-census.sh \(not in the source hash\): SHA-256 "
                                   r"[0-9a-f]{64}\n")
        # the other VM's memory is its footprint (75 MiB), not its resident memory in ps (300 MiB)
        self.assertRegex(versions, r"; other VM 1 [0-9.]+ core 75 MiB\n")
        self.assertNotIn("memory unread", versions)
        self.assertRegex(versions, r"guest-quiet helper measurements/lib/guest-quiet.sh and measurements/lib/guest-quiet.py "
                                   r"\(not in the source hash\): SHA-256 [0-9a-f]{64}, SHA-256 [0-9a-f]{64}\n")
        # the report names no process id, path or other machine, and the samples are not in the output
        self.assertNotRegex(versions, r"(?<![\w.:])(701|500)(?![\w.:])")  # the pids, not digits of a hash or figure
        for word in (str(self.tmp), "privatebox", "Virtualization.VirtualMachine.xpc"):
            self.assertNotIn(word, versions)
        self.assertEqual(list(self.tmp.glob("mf-restore-network-census.*")), [], "the census samples were left")

    def test_a_busy_virtual_machine_rejects_the_run(self):
        self.other_vm(3)
        rc = self.run_sh()
        self.assert_rejected(rc, f"the census found the other virtual machines together over {LIMIT_TEXT} core in a "
                                 "sample interval; the run's timings are not valid")
        stage = Path(self.out.rsplit("output stays in ", 1)[1].split()[0])
        self.assertIn("census verdict: reject (other-vm-cpu)", (stage / "versions.txt").read_text())

    def test_a_virtual_machine_started_during_the_run_rejects_it(self):
        rc = self.run_sh(new_vm=1)
        self.assert_rejected(rc, "the census found a virtual machine that was not running at the start")

    def test_a_failed_census_sample_rejects_the_run(self):
        rc = self.run_sh(ps_fails="sample")
        self.assert_rejected(rc, "a census sample of the host's virtual machines failed; the run's timings are not valid")

    def test_a_census_helper_killed_before_it_prints_rejects_the_run_as_a_failed_sample(self):
        # Without the exit status the sample file gets a blank line, the judge joins the intervals either side of it
        # and the report says pass with no failed sample.
        rc = self.run_sh(ps_dies="sample")
        self.assert_rejected(rc, "a census sample of the host's virtual machines failed; the run's timings are not valid")
        stage = Path(self.out.rsplit("output stays in ", 1)[1].split()[0])
        versions = (stage / "versions.txt").read_text()
        self.assertIn("census verdict: reject (census-failed)", versions)
        self.assertRegex(versions, r"failed sample at [0-9:]+ \(sample aborted, exit 137\)")

    def test_a_failed_first_census_refuses_the_run(self):
        rc = self.run_sh(ps_fails="start")
        self.assert_refused(rc, "the census of the host's virtual machines failed (ps failed), so it cannot show")
        self.assertFalse((self.sim / "vmstate").exists(), "the VM was created")

    def test_a_quick_run_notes_a_busy_virtual_machine(self):
        self.other_vm(3)
        rc = self.run_sh("--quick")
        self.assertEqual(rc, 0, self.out)
        self.assertIn("[run] note: the census found the other virtual machines together over", self.out)
        self.assertIn("census verdict: reject (other-vm-cpu)", (self.repo / "quick-results" / "versions.txt").read_text())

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
