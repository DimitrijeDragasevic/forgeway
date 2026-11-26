"""Simulation of run.sh on the host: python3 -I test_run_sim.py (run from vm/, on macOS).

run.sh runs under /bin/bash (3.2 on macOS) in a throwaway git repository that
holds this directory's tracked files, with stand-ins first on PATH for
limactl, ps, top, pmset, caffeinate, sleep, date, sysctl and journalctl, and
with stand-ins for the scripts it runs in the VMs (setup.sh, versions.sh,
measure.sh, load.py, summarize.py).

The stand-in limactl keeps each mf-restore-load* machine's state in a file,
runs "VM" commands on the host with the VM's /tmp/mf-restore-load* paths moved
into a directory of its own, and lists two other machines: mf-neighbour
(another measurement's) and privatebox (not named mf-*), each Stopped unless a
scenario makes it Running in phases of the run (a comma list of "start",
"sample" and "end"): "start" (before measure.sh prepare), "sample" (while the
measurement runs) or "end" (after measure.sh finish). The stand-in ps shows
one VM process per Running machine of that listing, and a VM process Lima
does not list in the phases a scenario names. The stand-in load.py marks a VM
as holding a load from its start to its stop, and the stand-in measure.sh
records, at each series, which VMs held one; it can also fail a series or
send run.sh a signal there.

Each test proves one rule: what a full run refuses at the start or rejects
at the end, that the steps load the VMs they name, and that the machines
and loads this run started are stopped on success, on a failed step and on
an interrupt, while a machine it did not start is never stopped."""
import json
import os
import pwd
import shutil
import signal
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SLICE = Path(__file__).resolve().parent.parent
BASH = "/bin/bash"
VM, L1, L2, L3 = "mf-restore-load", "mf-restore-load-1", "mf-restore-load-2", "mf-restore-load-3"
# run.sh copies and hashes this directory's tracked files, so the simulation takes them from a git checkout.
IN_GIT = subprocess.run(["git", "rev-parse", "--is-inside-work-tree"], cwd=SLICE, capture_output=True).returncode == 0

LIMACTL = r'''#!/bin/bash
set -u
S=$MF_SIM
echo "$*" >>"$S/calls"
phase() { case $(cat "$S/phase" 2>/dev/null) in measuring) echo sample ;; measured) echo end ;; *) echo start ;; esac; }
# guest VM ARG: ARG with the VM's /tmp/mf-restore-load* paths moved under $S/guest/VM.
guest() { printf '%s' "${2//\/tmp\/mf-restore-load/$S/guest/$1/tmp/mf-restore-load}"; }
case $1 in
  --version) echo "limactl version 0.0-sim" ;;
  list)
    if (($# == 4)); then
      # SIM_APPEARS=NAME: something else starts NAME while the measurement runs.
      [[ ${SIM_APPEARS:-} != "$4" || $(phase) != sample ]] || echo Running >"$S/vms/$4"
      [[ -f $S/vms/$4 ]] || exit 1
      if [[ $3 == *CPUs* ]]; then
        # Each machine has its yaml's shape, but SIM_SHAPE="NAME:CPUS MEMORY DISK".
        if [[ ${SIM_SHAPE:-} == "$4:"* ]]; then echo "${SIM_SHAPE#*:}"
        elif [[ $4 == mf-restore-load ]]; then echo "4 4294967296 32212254720"
        else echo "4 1073741824 10737418240"; fi
        exit 0
      fi
      cat "$S/vms/$4"
      exit 0
    fi
    p=$(phase)
    [[ ${SIM_LIST_FAILS:-} != "$p" ]] || { echo "list failed" >&2; exit 1; }
    for f in "$S"/vms/*; do [[ -f $f ]] && echo "${f##*/} $(cat "$f") vz aarch64 cpus=4 memory=4GiB"; done
    st=Stopped; [[ ,${SIM_OTHER_RUNNING:-}, != *,$p,* ]] || st=Running
    echo "mf-neighbour $st vz aarch64 cpus=4 memory=4GiB"
    st=Stopped; [[ ,${SIM_PRIVATE_RUNNING:-}, != *,$p,* ]] || st=Running
    echo "privatebox $st qemu x86_64 cpus=2 memory=2GiB"
    echo "anotherbox Stopped qemu x86_64 cpus=2 memory=2GiB"
    ;;
  create) echo Stopped >"$S/vms/$3"; echo "$3 ${5##*/}" >>"$S/created" ;;
  start) echo Running >"$S/vms/${!#}" ;;
  stop)
    echo Stopped >"$S/vms/$2"
    # SIM_SIGNAL_AT_STOP=SIG: run.sh gets SIG while it stops its first machine (a second ^C during cleanup).
    if [[ -n ${SIM_SIGNAL_AT_STOP:-} && ! -e $S/signalled_at_stop ]]; then
      touch "$S/signalled_at_stop"
      kill -"$SIM_SIGNAL_AT_STOP" "$(cat "$S/runpid")"
    fi
    ;;
  shell)
    vm=$4; shift 5
    [[ $1 != sudo ]] || shift
    # SIM_CORRUPT_VM=NAME: a file copied into NAME changed on the way, seen when its hash is taken.
    if [[ ${SIM_CORRUPT_VM:-} == "$vm" && $* == *sha256sum* ]]; then
      echo "# changed" >>"$S/guest/$vm/tmp/mf-restore-load/vm/config.sh"
    fi
    args=()
    for a in "$@"; do args+=("$(guest "$vm" "$a")"); done
    SIM_VM=$vm exec "${args[@]}"
    ;;
  copy)
    args=()
    for a in "${@:2}"; do
      if [[ $a == mf-*:* ]]; then args+=("$S/guest/${a%%:*}${a#*:}"); else args+=("$a"); fi
    done
    exec cp -R "${args[@]}"
    ;;
  *) echo "stand-in limactl: unknown command $*" >&2; exit 1 ;;
esac
'''

PS = r'''#!/bin/bash
# ps -axo comm=: host programs, among them one Virtualization process per Running machine of the stand-in
# listing; SIM_HOST_VMS (phases): one more VM, of a hypervisor Lima does not list; SIM_HOST_VM_BLIP: one more
# Virtualization process in the first listing only (a VM of the slice's own that is starting or stopping).
S=$MF_SIM
[[ "$*" == "-axo comm=" ]] || { echo "stand-in ps: unknown arguments $*" >&2; exit 1; }
[[ -z ${SIM_PS_FAILS:-} ]] || exit 1
case $(cat "$S/phase" 2>/dev/null) in measuring) p=sample ;; measured) p=end ;; *) p=start ;; esac
VZ=/System/Library/Frameworks/Virtualization.framework/Versions/A/XPCServices/com.apple.Virtualization.VirtualMachine.xpc/Contents/MacOS/com.apple.Virtualization.VirtualMachine
echo /sbin/launchd
echo /usr/libexec/com.apple.Virtualization.VirtualMachine.helper
n=$(cat "$S"/vms/* 2>/dev/null | grep -c '^Running$')
[[ ,${SIM_OTHER_RUNNING:-}, != *,$p,* ]] || n=$((n + 1))
for ((i = 0; i < n; i++)); do echo "$VZ"; done
[[ ,${SIM_PRIVATE_RUNNING:-}, != *,$p,* ]] || echo /opt/homebrew/bin/qemu-system-x86_64
[[ ,${SIM_HOST_VMS:-}, != *,$p,* ]] || echo "/Applications/VMware Fusion.app/Contents/Library/vmware-vmx"
if [[ -n ${SIM_HOST_VM_BLIP:-} && ! -e $S/blipped ]]; then touch "$S/blipped"; echo "$VZ"; fi
echo /usr/sbin/cfprefsd
'''

STANDINS = {
    "limactl": LIMACTL,
    "ps": PS,
    # Samples as top prints them: the first (since boot) differs from the rest. -l 2 prints two; -l 0
    # (the series watcher) prints two, then one every 0.02 s until it is killed. The second comes
    # SIM_TOP_SECOND_S (default 0.02) after the first, and like the real top it exits at once on TERM.
    "top": r'''#!/bin/bash
case "$*" in
  "-l 2 -n 0 -s 1") forever='' ;;
  "-l 0 -s 1 -n 0") forever=1 ;;
  *) echo "stand-in top: unknown arguments $*" >&2; exit 1 ;;
esac
[[ -z ${SIM_TOP_FAILS:-} ]] || exit 1
s=''
trap 'kill $s 2>/dev/null; exit 0' TERM
sample() { printf 'Processes: 500 total\nLoad Avg: 1.00, 1.00, 1.00\nCPU usage: %s%% user, 0.0%% sys, %s%% idle\n' "$@"; }
sample 50.0 50.0
/bin/sleep "${SIM_TOP_SECOND_S:-0.02}" & s=$!; wait $s
sample 15.0 85.0
while [[ -n $forever ]]; do /bin/sleep 0.02 & s=$!; wait $s; sample 15.0 85.0; done
''',
    "pmset": r'''#!/bin/bash
case "$*" in
  "-g batt") printf "Now drawing from '%s'\n -InternalBattery-0 (id=4242)\t100%%; charged; 0:00 remaining present: true\n" \
    "$([[ -n ${SIM_BATTERY:-} ]] && echo 'Battery Power' || echo 'AC Power')" ;;
  "-g log") [[ -z ${SIM_PMLOG_FAILS:-} ]] || exit 1; cat "$MF_SIM/pmlog" 2>/dev/null; true ;;
  *) exit 1 ;;
esac
''',
    "caffeinate": r'''#!/bin/bash
[[ $1 == -i ]] && shift
echo "$1" >"$MF_SIM/caffeinate_interpreter"
exec "$@"
''',
    # The sampler's sleep (30 s) takes 0.1 s, or ends the sampler when a scenario says so; the wait for
    # the watcher's sample (0.1 s) takes its time and is logged apart; every other sleep (the settles,
    # rests and recounts) takes none and is logged with its length.
    "sleep": r'''#!/bin/bash
case $1 in
  30) if [[ -n ${SIM_KILL_SAMPLER:-} ]]; then touch "$MF_SIM/killed_sampler"; kill "$PPID"; exit 0; fi
      exec /bin/sleep 0.1 ;;
  0.1) echo "$1" >>"$MF_SIM/watch_waits"; exec /bin/sleep 0.1 ;;
  *) echo "$1" >>"$MF_SIM/sleeps"; echo "sleep $1" >>"$MF_SIM/calls" ;;
esac
''',
    # Epoch seconds step by SIM_DATE_STEP per reading, under a lock (the sampler and
    # run.sh both read it); each reading notes the phase it was taken in.
    "date": r'''#!/usr/bin/env python3
import fcntl, os, sys
if sys.argv[1:] != ["+%s"]:
    os.execv("/bin/date", ["date"] + sys.argv[1:])
sim = os.environ["MF_SIM"]
with open(f"{sim}/clock", "r+") as f:
    fcntl.flock(f, fcntl.LOCK_EX)
    t = int(f.read()) + int(os.environ.get("SIM_DATE_STEP", "1"))
    f.seek(0)
    f.truncate()
    f.write(f"{t}\n")
    try:
        phase = open(f"{sim}/phase").read().strip()
    except FileNotFoundError:
        phase = "start"
    open(f"{sim}/date_phases", "a").write(phase + "\n")
print(t)
''',
    "sysctl": r'''#!/bin/bash
case "$*" in
  "-n hw.ncpu") echo 14 ;;
  "-n hw.perflevel0.logicalcpu") echo 10 ;;
  "-n hw.perflevel1.logicalcpu") echo 4 ;;
  "-n vm.loadavg") echo "{ 1.00 1.00 1.00 }" ;;
  *) exec /usr/sbin/sysctl "$@" ;;
esac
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
    # prepare starts the "sample" phase; series records which VMs hold a load
    # and can fail (SIM_SERIES_FAILS_AT="ARM STEP REP") or signal run.sh
    # (SIM_SIGNAL_AT="SIG: ARM STEP REP"); finish waits until the sampler has
    # read the clock twice in the "sample" phase, then ends it.
    "vm/measure.sh": r'''#!/bin/bash
set -eu
sub=$1 out=$3
shift
echo "$sub ${*:3}" >>"$MF_SIM/measure_calls"
case $sub in
  prepare) echo measuring >"$MF_SIM/phase"; mkdir -p "$out"; echo '{"kind":"config"}' >"$out/samples.jsonl" ;;
  series)
    at="$4 $6 $8"
    echo "$at:$(ls "$MF_SIM/active" 2>/dev/null | sed 's/^/ /' | tr -d '\n')" >>"$MF_SIM/loaded_at_series"
    echo '{"kind":"series"}' >>"$out/samples.jsonl"
    if [[ ${SIM_SIGNAL_AT:-} == *": $at" ]]; then kill -"${SIM_SIGNAL_AT%%:*}" "$(cat "$MF_SIM/runpid")"; fi
    [[ ${SIM_SERIES_FAILS_AT:-} != "$at" ]] || { echo "stand-in measure.sh: series failed" >&2; exit 1; }
    ;;
  finish)
    for ((i = 0; i < 200; i++)); do
      [[ -z ${SIM_KILL_SAMPLER:-} ]] || break
      (($(grep -c '^measuring$' "$MF_SIM/date_phases" 2>/dev/null || true) >= 2)) && break
      /bin/sleep 0.05
    done
    if [[ -n ${SIM_HOST_SLEPT:-} ]]; then
      printf '%s Sleep               \tEntering Sleep state due to Idle Sleep\n' "$(/bin/date '+%Y-%m-%d %H:%M:%S %z')" \
        >>"$MF_SIM/pmlog"
    fi
    echo '{"kind":"end"}' >>"$out/samples.jsonl"
    [[ -z ${SIM_LEAK:-} ]] || echo "$SIM_LEAK"  # into measure.log, as a guest's output could
    echo measured >"$MF_SIM/phase"
    exit "${SIM_MEASURE_RC:-0}"
    ;;
esac
''',
    "vm/load.py": r'''import json, os, sys
sim, vm, cmd = os.environ["MF_SIM"], os.environ["SIM_VM"], sys.argv[1]
active = os.path.join(sim, "active", vm)
a = sys.argv
if cmd == "start":
    cpu, mem = int(a[a.index("--cpu") + 1]), int(a[a.index("--mem-pct") + 1])
    os.makedirs(os.path.dirname(active), exist_ok=True)
    open(active, "w").write(f"cpu={cpu} mem={mem}\n")
    open(os.path.join(sim, "loads"), "a").write(f"start {vm} cpu={cpu} mem={mem}\n")
    print(json.dumps({"cpu": cpu, "mem_pct": mem, "workers": [], "hog": None}))
elif cmd == "stop":
    if os.path.exists(active):
        os.remove(active)
    open(os.path.join(sim, "loads"), "a").write(f"stop {vm}\n")
    print(json.dumps({"stopped": [], "still_alive": []}))
elif cmd == "read":
    print(json.dumps({"mono_ns": 1, "load": None}))
elif cmd == "versions":
    print(json.dumps({"python": "3.sim", "nproc": int(os.environ.get("SIM_LOAD_NPROC", "4"))}))
elif cmd == "calibrate":
    print(json.dumps({"seconds": 5.0, "chunks": 5000, "rate": 1000.0, "cpu_s": 5.0}))
''',
    # Writes the summary with its counts and exits as a scenario says (1: a failed check).
    "vm/summarize.py": r'''import json, os, sys
from pathlib import Path
d = Path(sys.argv[1])
if not (d / "load.jsonl").exists():
    sys.exit("stand-in summarize.py: no load.jsonl")
rc = int(os.environ.get("SIM_SUMMARIZE_RC", "0"))
(d / "summary.md").write_text("# summary\n")
if not os.environ.get("SIM_NO_PLOT"):
    (d / "first-answer-vs-load.svg").write_text("<svg/>\n")
(d / "vcpu-wait-vs-load.svg").write_text("<svg/>\n")
(d / "summary.json").write_text(json.dumps({"counts": {"failed_checks": rc, "failed_copies": 2, "slow_copies": 5,
                                                       "off_target": 6, "missing_readings": 3, "lost_pins": 4}}))
sys.exit(rc)
''',
}
COUNTS = ("summarize.py counted {} failed checks, 2 failed copies (no answer), 5 slow copies, "
          "6 off-target load readings during series, 3 missing readings\n")
RESULTS = ["first-answer-vs-load.svg", "lima-machines-during-run.txt", "load.jsonl", "measure.log", "samples.jsonl",
           "summary.json", "summary.md", "timesync-journal.txt", "vcpu-wait-vs-load.svg", "versions.txt"]
INVM_STEPS = ["none", "cpu-1", "cpu-2", "cpu-3", "cpu-4", "mem-40", "mem-60", "mem-80"]
BESIDE_STEPS = ["none", "cpu-4", "cpu-8", "cpu-12"]
SEED = 1700000000


FULL_SIZES = "REPS=5 COPIES=10 LOAD_VMS=3"


def is_rotation(a, b):
    """Whether order b is order a shifted round by some steps (by none included)."""
    return len(a) == len(b) and any(b == a[k:] + a[:k] for k in range(len(a)))


def shuffled(seeds, words):
    """run.sh's shuffle of words under each seed, run under /bin/bash."""
    fn = (SLICE / "run.sh").read_text().split("\nshuffle() {\n", 1)[1].split("\n}\n", 1)[0]
    script = f"shuffle() {{\n{fn}\n}}\nfor s in {' '.join(map(str, seeds))}; do shuffle \"$s\" \"$@\" | tr '\\n' ' '; " \
             f"echo; done"
    out = subprocess.run([BASH, "-c", script, "shuffle", *words], capture_output=True, text=True, check=True)
    return [line.split() for line in out.stdout.splitlines()]


class Shuffle(unittest.TestCase):
    """run.sh's shuffle, alone: the repeats' seeds are consecutive, so their
    orders must not follow from each other."""

    def test_consecutive_seeds_give_unrelated_orders(self):
        # Seeded with the seed itself, awk's first draw moves by one of two
        # fixed steps from one seed to the next, so the first word's place in a
        # long list moves by about the same share each time: about half the
        # moves fall in one 10%-wide band. Unrelated orders put about 10% there.
        n, seeds = 2000, range(SEED + 1, SEED + 41)
        places = [o.index("w0") / n for o in shuffled(seeds, [f"w{i}" for i in range(n)])]
        moves = [(b - a) % 1 for a, b in zip(places, places[1:])]
        band = max(sum(lo <= m < lo + 0.1 for m in moves) for lo in (i / 20 for i in range(20)))
        self.assertLess(band / len(moves), 0.35, moves)

    def test_consecutive_repeats_orders_are_not_rotations_of_each_other(self):
        for seeds in (range(SEED + 1, SEED + 41), range(SEED + 1001, SEED + 1041)):
            orders = shuffled(seeds, INVM_STEPS)
            for a, b in zip(orders, orders[1:]):
                self.assertEqual(sorted(b), sorted(INVM_STEPS))
                self.assertFalse(is_rotation(a, b), (a, b))


@unittest.skipUnless(IN_GIT, "needs a git checkout: run.sh copies and hashes the tracked files")
class Sim(unittest.TestCase):
    # A class whose rules do not depend on the number of repeats runs a full
    # run with this many (a full run of 5 takes about 35 s here).
    full_reps = None

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="mf-run-sim."))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.bin, self.sim, self.repo = self.tmp / "bin", self.tmp / "sim", self.tmp / "repo"
        for d in (self.bin, self.sim, self.repo, self.sim / "vms"):
            d.mkdir()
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
        if self.full_reps:
            run = (self.repo / "run.sh").read_text()
            self.assertIn(FULL_SIZES, run)
            (self.repo / "run.sh").write_text(run.replace(FULL_SIZES, f"REPS={self.full_reps} COPIES=10 LOAD_VMS=3"))
        (self.repo / "results").mkdir()
        (self.repo / "results" / "earlier.txt").write_text("from an earlier run\n")
        git = ["git", "-C", str(self.repo), "-c", "user.name=sim", "-c", "user.email=sim@example.invalid"]
        subprocess.run(git + ["init", "-q"], check=True)
        subprocess.run(git + ["add", "-A"], check=True)
        subprocess.run(git + ["commit", "-qm", "sim"], check=True)

    def machine(self, name, state):
        (self.sim / "vms" / name).write_text(state + "\n")

    def state(self, name):
        p = self.sim / "vms" / name
        return p.read_text().strip() if p.exists() else None

    def run_sh(self, *args, **scenario):
        env = {"PATH": f"{self.bin}:/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(self.tmp),
               "TMPDIR": str(self.tmp), "MF_SIM": str(self.sim), "LANG": "C", "ORDER_SEED": str(SEED)}
        env |= {f"SIM_{k.upper()}": str(v) for k, v in scenario.items()}
        p = subprocess.Popen([BASH, str(self.repo / "run.sh"), *args], env=env, stdout=subprocess.PIPE,
                             stderr=subprocess.STDOUT, text=True)
        (self.sim / "runpid").write_text(f"{p.pid}\n")
        self.out, _ = p.communicate(timeout=600)
        return p.returncode

    def lines(self, name):
        p = self.sim / name
        return p.read_text().splitlines() if p.exists() else []

    def calls(self):
        return self.lines("calls")

    def stops(self):
        return [c.split()[1] for c in self.calls() if c.startswith("stop ")]

    def results(self):
        return sorted(p.name for p in (self.repo / "results").iterdir())

    def stage(self):
        return Path(self.out.rsplit("output stays in ", 1)[1].split()[0])

    def records(self, kind, where=None):
        where = where or self.repo / "results"
        recs = [json.loads(line) for line in (where / "load.jsonl").read_text().splitlines()]
        return [r for r in recs if r["kind"] == kind]

    def assert_nothing_left_running(self):
        self.assertEqual(sorted(p.name for p in (self.sim / "active").iterdir())
                         if (self.sim / "active").exists() else [], [], "a load was left running")
        for v in (VM, L1, L2, L3):
            self.assertIn(self.state(v), (None, "Stopped"), v)

    def assert_rejected(self, rc, message):
        self.assertEqual(rc, 1, self.out)
        self.assertIn(message, self.out)
        self.assertIn("results/ is unchanged; output stays in ", self.out)
        self.assertEqual(self.results(), ["earlier.txt"])
        self.assert_nothing_left_running()

    def assert_rejected_early(self, rc, message):
        """A run stopped by fail before its end: the output stays put, but VMs this run did not start may run."""
        self.assertEqual(rc, 1, self.out)
        self.assertIn(message, self.out)
        self.assertIn("is unchanged; output stays in ", self.out)
        self.assertEqual(self.results(), ["earlier.txt"])

    def assert_refused(self, rc, message):
        self.assertEqual(rc, 1, self.out)
        self.assertIn(message, self.out)
        self.assertEqual(self.lines("measure_calls"), [], "measure.sh ran")
        self.assertEqual(self.results(), ["earlier.txt"])


class Full(Sim):
    def test_a_full_run_makes_every_step_and_stops_what_it_started_under_bash_3_2(self):
        rc = self.run_sh()
        self.assertEqual(rc, 0, self.out)
        self.assertEqual((self.sim / "caffeinate_interpreter").read_text().strip(), BASH)
        self.assertEqual(self.results(), RESULTS)
        self.assertTrue(self.out.endswith(f"[run] stopping VM {VM}\n[run] results in results/ (summary.md, "
                                          f"first-answer-vs-load.svg, vcpu-wait-vs-load.svg)\n"
                                          f"[run] {COUNTS.format(0)}"), self.out)
        # Every machine was created from its own file, and stopped again.
        self.assertEqual(self.lines("created"), [f"{VM} lima.yaml", f"{L1} lima-load.yaml", f"{L2} lima-load.yaml",
                                                 f"{L3} lima-load.yaml"])
        self.assert_nothing_left_running()
        self.assertEqual(sorted(self.stops()), [VM, L1, L2, L3])
        # 5 repeats of 8 in-VM steps and of 4 beside steps, each loading the VMs it names, and only those.
        loaded = self.lines("loaded_at_series")
        self.assertEqual(len(loaded), 5 * 8 + 5 * 4)
        want = {"invm none": "", "beside none": "", "beside cpu-4": f" {L1}", "beside cpu-8": f" {L1} {L2}",
                "beside cpu-12": f" {L1} {L2} {L3}"} | {f"invm {s}": f" {VM}" for s in INVM_STEPS[1:]}
        for line in loaded:
            at, held = line.split(":", 1)
            self.assertEqual(held, want[at.rsplit(" ", 1)[0]], line)
        # Rests: a settle of the load in each step, one after each boot, and one after each cpu-* step. The
        # machine list's recount (RECHECK_S, 5 s) is left out: a sample taken while run.sh starts or stops a
        # load VM can see its process before or after Lima's listing does, and counts again, as it should.
        sleeps = [s for s in self.lines("sleeps") if s != "5"]
        self.assertEqual({s: sleeps.count(s) for s in set(sleeps)}, {"10": 60, "20": 2, "15": 5 * 4 + 5 * 3})
        self.assertIn(f"start {VM} cpu=0 mem=80", self.lines("loads"))
        self.assertIn(f"start {L3} cpu=4 mem=0", self.lines("loads"))
        # Each repeat runs its arm's steps in an order drawn from its own seed, recorded; the series ran in
        # that order, and no repeat's order is a rotation of the one before (the same order included), so
        # a step's predecessor changes between repeats.
        res = self.repo / "results"
        orders = self.records("order")
        self.assertEqual([(o["arm"], o["rep"], o["seed"]) for o in orders],
                         [("invm", r, SEED + r) for r in range(1, 6)] + [("beside", r, SEED + 1000 + r)
                                                                          for r in range(1, 6)])
        for o in orders:
            self.assertEqual(sorted(o["steps"]), sorted(INVM_STEPS if o["arm"] == "invm" else BESIDE_STEPS), o)
        self.assertEqual([line.split(":")[0] for line in loaded],
                         [f"{o['arm']} {s} {o['rep']}" for o in orders for s in o["steps"]])
        for a, b in zip(orders, orders[1:]):
            if a["arm"] == b["arm"]:
                self.assertFalse(is_rotation(a["steps"], b["steps"]), (a, b))
        # The rest follows each cpu-* series and only those, before the next series.
        events = [c.split()[1] if c.startswith("sleep ") else c.split("--step ")[1].split()[0]
                  for c in self.calls() if c.startswith("sleep 15") or "measure.sh series" in c]
        for prev, nxt in zip(events, events[1:] + ["end"]):
            if prev.startswith("cpu-"):
                self.assertEqual(nxt, "15", events)
            elif prev == "15":
                self.assertNotEqual(nxt, "15", events)
        self.assertEqual(events.count("15"), 35)
        # The host's figures over each series: the cores, the load averages and the busy share (100 - the
        # idle figure of each of the watcher top's samples but its first), one record per series.
        host = self.records("host_cpu")
        self.assertEqual([(h["arm"], h["step"], h["rep"]) for h in host],
                         [(o["arm"], s, o["rep"]) for o in orders for s in o["steps"]])
        for h in host:
            self.assertEqual(h["cores"], {"ncpu": 14, "perflevel0_logicalcpu": 10, "perflevel1_logicalcpu": 4})
            self.assertEqual((h["loadavg_before"], h["loadavg_after"]), ([1.0, 1.0, 1.0], [1.0, 1.0, 1.0]))
            self.assertTrue(h["busy_pct"] and set(h["busy_pct"]) == {15.0}, h)
        # In the beside arm the restore VM is read beside the load VMs; each load VM calibrates at both ends.
        readers = {(r["arm"], r["vm"]) for r in self.records("load_read")}
        self.assertEqual(readers, {("invm", VM), ("beside", VM), ("beside", L1), ("beside", L2), ("beside", L3)})
        self.assertEqual([(c["vm"], c["at"], c["sample"]) for c in self.records("calibration")],
                         [(v, at, k) for at in ("start", "end") for k in (1, 2, 3) for v in (L1, L2, L3)])
        # The load VMs ran only in the beside arm: started after the last in-VM series, stopped before finish.
        calls = self.calls()
        last_invm = max(i for i, c in enumerate(calls) if "measure.sh series" in c and "--arm invm" in c)
        first_start = min(i for i, c in enumerate(calls) if c == f"start --tty=false {L1}")
        finish = next(i for i, c in enumerate(calls) if "measure.sh finish" in c)
        self.assertLess(last_invm, first_start)
        self.assertLess(max(i for i, c in enumerate(calls) if c == f"stop {L1}"), finish)
        # The plan and the host's cores, read at run time.
        plan = json.loads((res / "load.jsonl").read_text().splitlines()[0])
        self.assertEqual((plan["kind"], plan["reps"], plan["copies"], plan["load_vms"]), ("plan", 5, 10, 3))
        self.assertEqual((plan["order_seed"], plan["cool_s"], plan["boot_settle_s"], plan["calibrate_samples"]),
                         (SEED, 15, 20, 3))
        self.assertEqual(plan["steps"], {"invm": INVM_STEPS, "beside": BESIDE_STEPS})
        self.assertEqual(plan["host"], {"ncpu": 14, "perflevel0_logicalcpu": 10, "perflevel1_logicalcpu": 4})
        self.assertIn("host cores at start: hw.ncpu=14 hw.perflevel0.logicalcpu=10 (performance)",
                      (res / "versions.txt").read_text())
        # Other machines appear only as counts, in every file; the samples hold the host's busy share.
        samples = (res / "lima-machines-during-run.txt").read_text()
        self.assertIn("  other Lima machines (not named mf-*): 2, of which 0 Running\n", samples)
        self.assertIn("  VM processes on the host that Lima does not list: 0, of 1 in all\n", samples)
        self.assertIn("  host CPU busy: 15.0%\n", samples)
        for f in res.rglob("*"):
            self.assertNotIn("privatebox", f.read_text(), f)


class Rejections(Sim):
    """A full run rejected at the end; each with one repeat of each step."""
    full_reps = 1

    def test_a_machine_not_named_mf_running_in_a_sample_rejects_the_run(self):
        rc = self.run_sh(private_running="sample")
        self.assert_rejected(rc, "other machines were running during the measurement; the run's timings are "
                                 "not valid\nother Lima machines (not named mf-*): 2, of which 1 Running")
        self.assertNotIn("privatebox", self.out)

    def test_another_measurement_machine_in_a_sample_rejects_the_run(self):
        rc = self.run_sh(other_running="sample")
        self.assert_rejected(rc, "other machines were running during the measurement; the run's timings are "
                                 "not valid\nmf-neighbour Running")

    def test_a_vm_process_lima_does_not_list_in_a_sample_rejects_the_run(self):
        rc = self.run_sh(host_vms="sample")
        self.assert_rejected(rc, "other machines were running during the measurement; the run's timings are "
                                 "not valid\nVM processes on the host that Lima does not list: 1, of ")
        self.assertNotIn("VMware", self.out)
        self.assertIn("5", self.lines("sleeps"), "the extra VM process was not counted again")

    def test_another_machine_at_the_end_rejects_the_run(self):
        rc = self.run_sh(private_running="end")
        self.assert_rejected(rc, "other machines were running during the measurement")
        end_block = (self.stage() / "lima-machines-during-run.txt").read_text().rsplit("\nend ", 1)[1]
        self.assertIn("  other Lima machines (not named mf-*): 2, of which 1 Running", end_block)

    def test_a_sample_that_could_not_list_the_machines_rejects_the_run(self):
        rc = self.run_sh(list_fails="sample")
        self.assert_rejected(rc, "samples could not read the machine list; the run's timings are not valid")

    def test_a_gap_between_samples_rejects_the_run(self):
        rc = self.run_sh(date_step=100)
        # Every clock reading is 100 s on. A sample that read the clock but was stopped at the end before it
        # wrote its line leaves 200 s between the last line and the end; on a real clock that sample costs no time.
        self.assert_rejected(rc, "so a machine could have run unseen")
        self.assertRegex(self.out, r"the machine samples left a gap of [12]00 s \(more than 75 s\), so a machine")

    def test_a_sampler_that_died_rejects_the_run(self):
        rc = self.run_sh(kill_sampler=1)
        self.assert_rejected(rc, "the machine sampler died during the measurement")

    def test_a_host_sleep_rejects_the_run(self):
        rc = self.run_sh(host_slept=1)
        self.assert_rejected(rc, "the host slept during the measurement; its timings are not valid")

    def test_a_failed_listing_at_the_end_rejects_the_run(self):
        rc = self.run_sh(list_fails="end")
        self.assert_rejected(rc, "the machine list (limactl list, ps) could not be read at the end of the measurement; "
                                 "the run's timings are not valid")

    def test_a_sleep_log_that_cannot_be_read_rejects_the_run(self):
        rc = self.run_sh(pmlog_fails=1)
        self.assert_rejected(rc, "pmset -g log failed, so a host sleep during the run cannot be ruled out")

    def test_a_measure_sh_that_failed_rejects_the_run(self):
        rc = self.run_sh(measure_rc=3)
        self.assert_rejected(rc, "measure.sh exited 3 (an error stopped the measurement)")

    def test_a_missing_output_rejects_the_run(self):
        rc = self.run_sh(no_plot=1)
        self.assert_rejected(rc, "first-answer-vs-load.svg is missing in the VM")

    def test_output_naming_the_local_user_rejects_the_run(self):
        rc = self.run_sh(leak=f"home of {pwd.getpwuid(os.getuid()).pw_name}")
        self.assert_rejected(rc, "the output contains the local user name:")

    def test_output_holding_the_battery_id_rejects_the_run(self):
        rc = self.run_sh(leak="-InternalBattery-0 (id=4242)")
        self.assert_rejected(rc, "the output contains the battery's id")

    def test_a_load_vm_started_by_something_else_during_a_full_run_stops_it_and_is_not_stopped(self):
        rc = self.run_sh(appears=L1)
        self.assert_rejected_early(rc, f"load VM {L1} was started by something else during the run")
        self.assertEqual(self.state(L1), "Running")
        self.assertEqual(self.stops(), [VM])

    def test_a_failed_check_in_summarize_rejects_the_run(self):
        rc = self.run_sh(summarize_rc=1)
        self.assert_rejected(rc, "summarize.py exited 1 (a failed check, listed in summary.md, or an error)")
        self.assertTrue(self.out.endswith(f"[run] {COUNTS.format(1)}"), self.out)


class Refusals(Sim):
    def test_another_measurement_machine_at_the_start_refuses_a_full_run(self):
        rc = self.run_sh(other_running="start")
        self.assert_refused(rc, "a full run needs the Mac to itself; other machines are running:\n"
                                "mf-neighbour Running")
        self.assertIsNone(self.state(VM), "the VM was created")

    def test_a_machine_not_named_mf_running_at_the_start_refuses_a_full_run(self):
        rc = self.run_sh(private_running="start")
        self.assert_refused(rc, "a full run needs the Mac to itself; other machines are running:\n"
                                "other Lima machines (not named mf-*): 2, of which 1 Running")
        self.assertNotIn("privatebox", self.out)

    def test_a_vm_process_lima_does_not_list_at_the_start_refuses_a_full_run(self):
        rc = self.run_sh(host_vms="start")
        self.assert_refused(rc, "a full run needs the Mac to itself; other machines are running:\n"
                                "VM processes on the host that Lima does not list: 1, of 1 in all")
        self.assertNotIn("VMware", self.out)
        self.assertIsNone(self.state(VM), "the VM was created")

    def test_a_vm_process_that_is_gone_when_counted_again_does_not_refuse_a_full_run(self):
        # A VM of this slice's own that is starting or stopping shows for a moment beyond Lima's Running ones.
        rc = self.run_sh(host_vm_blip=1, versions_rc=1)
        self.assertIn("versions.sh failed", self.out)  # it got past the start's checks
        self.assertNotIn("needs the Mac to itself", self.out)
        self.assertEqual(self.lines("sleeps")[:1], ["5"])

    def test_a_failed_process_listing_at_the_start_refuses_a_full_run(self):
        rc = self.run_sh(ps_fails=1)
        self.assert_refused(rc, "the machine list (limactl list, ps) could not be read, so it cannot be shown that "
                                "no other machine is running")

    def test_a_restore_vm_of_another_shape_refuses_a_run_and_is_left_as_it_is(self):
        self.machine(VM, "Stopped")
        for args in ((), ("--quick",)):
            with self.subTest(args):
                rc = self.run_sh(*args, shape=f"{VM}:4 2147483648 32212254720")
                self.assert_refused(rc, f"[run] {VM} has cpus, memory and disk (bytes) 4 2147483648 32212254720, "
                                        "but lima.yaml asks for 4 4294967296 32212254720\n[run] run.sh does not "
                                        f"change or delete a machine; to have the next run make it again: "
                                        f"limactl delete {VM}")
                self.assertEqual(self.state(VM), "Stopped")
                self.assertEqual([c for c in self.calls() if c.split()[0] not in ("list", "sleep")], [])

    def test_a_load_vm_of_another_shape_refuses_a_run_before_anything_starts(self):
        self.machine(L1, "Stopped")
        rc = self.run_sh("--quick", shape=f"{L1}:2 1073741824 10737418240")
        self.assert_refused(rc, f"[run] {L1} has cpus, memory and disk (bytes) 2 1073741824 10737418240, "
                                "but lima-load.yaml asks for 4 1073741824 10737418240")
        self.assertIsNone(self.state(VM), "the restore VM was created")
        self.assertEqual(self.state(L1), "Stopped")

    def test_a_load_vm_already_running_refuses_a_full_run_and_is_not_stopped(self):
        self.machine(L2, "Running")
        rc = self.run_sh()
        self.assert_refused(rc, "load VMs of this slice are already running (the in-VM arm needs them stopped):\n"
                                f"{L2} Running")
        self.assertEqual(self.state(L2), "Running")
        self.assertEqual(self.stops(), [])

    def test_a_host_on_battery_refuses_a_full_run(self):
        rc = self.run_sh(battery=1)
        self.assert_refused(rc, "a full run needs mains power; pmset says: Now drawing from 'Battery Power'")
        self.assertIsNone(self.state(VM), "the VM was created")

    def test_a_failed_listing_at_the_start_refuses_a_full_run(self):
        rc = self.run_sh(list_fails="start")
        self.assert_refused(rc, "the machine list (limactl list, ps) could not be read, so it cannot be shown that "
                                "no other machine is running")

    def test_uncommitted_changes_refuse_a_full_run(self):
        (self.repo / "vm" / "new.sh").write_text("echo\n")
        rc = self.run_sh()
        self.assert_refused(rc, "a full run needs a clean tree; uncommitted changes under repo/:\n?? vm/new.sh")
        self.assertIsNone(self.state(VM), "the VM was created")

    def test_a_failed_versions_check_stops_before_measuring_and_stops_the_vm(self):
        rc = self.run_sh(versions_rc=1)
        self.assert_refused(rc, "versions.sh failed, so nothing was measured")
        self.assertEqual(self.state(VM), "Stopped")


class Stopping(Sim):
    """The EXIT trap: what this run started is stopped however the run ends."""

    def test_a_failed_in_vm_step_stops_its_load_and_the_restore_vm(self):
        rc = self.run_sh("--quick", series_fails_at="invm cpu-2 1")
        self.assertEqual(rc, 1, self.out)
        self.assertIn("[run] measure.sh series failed at invm cpu-2 rep 1", self.out)
        self.assertIn(f"stop {VM}", self.lines("loads"))
        self.assert_nothing_left_running()
        self.assertEqual(self.stops(), [VM])
        self.assertIsNone(self.state(L1), "a load VM was created in the in-VM arm")
        self.assertTrue((self.stage() / "load.jsonl").exists())
        self.assertFalse((self.repo / "quick-results").exists())

    def test_a_failed_beside_step_stops_its_load_and_the_load_vms(self):
        rc = self.run_sh("--quick", series_fails_at="beside cpu-4 1")
        self.assertEqual(rc, 1, self.out)
        self.assertEqual(self.lines("loads")[-1], f"stop {L1}")
        self.assert_nothing_left_running()
        self.assertEqual(sorted(self.stops()), [VM, L1])

    def test_an_interrupt_stops_the_load_and_every_vm_the_run_started(self):
        for sig, code in (("INT", 130), ("TERM", 143), ("HUP", 129)):
            with self.subTest(sig):
                shutil.rmtree(self.sim / "active", True)
                for f in ("calls", "loads", "measure_calls"):
                    (self.sim / f).unlink(missing_ok=True)
                (self.sim / "phase").unlink(missing_ok=True)
                for v in (VM, L1):
                    (self.sim / "vms" / v).unlink(missing_ok=True)
                rc = self.run_sh("--quick", signal_at=f"{sig}: beside cpu-4 1")
                self.assertEqual(rc, code, self.out)
                self.assertIn(f"[run] interrupted by SIG{sig}; quick-results/ is unchanged; output stays in ", self.out)
                self.assertEqual(self.lines("loads")[-1], f"stop {L1}")
                self.assert_nothing_left_running()
                self.assertEqual(sorted(self.stops()), [VM, L1])
                # The run stopped there: no later series, no finish.
                self.assertEqual(self.lines("measure_calls")[-1].split()[:1], ["series"])
                self.assertIn("--arm beside --step cpu-4 --rep 1", self.lines("measure_calls")[-1])

    def test_a_second_signal_during_the_cleanup_does_not_cut_it_short(self):
        # TERM in a beside step starts the cleanup; another TERM arrives while it stops the first machine.
        rc = self.run_sh("--quick", signal_at="TERM: beside cpu-4 1", signal_at_stop="TERM")
        self.assertEqual(rc, 143, self.out)
        self.assertTrue((self.sim / "signalled_at_stop").exists(), "the second TERM was not sent")
        self.assertEqual(self.out.count("[run] interrupted by SIGTERM"), 1, self.out)
        self.assert_nothing_left_running()
        self.assertEqual(sorted(self.stops()), [VM, L1])

    def test_machines_the_run_did_not_start_are_never_stopped(self):
        # A quick run may use a restore VM and a load VM someone else started; it notes the load VM and stops neither.
        self.machine(VM, "Running")
        self.machine(L1, "Running")
        rc = self.run_sh("--quick", series_fails_at="beside cpu-4 1")
        self.assertEqual(rc, 1, self.out)
        self.assertIn(f"[run] note: load VM {L1} is already running; it is used and left running", self.out)
        self.assertEqual((self.state(VM), self.state(L1)), ("Running", "Running"))
        self.assertEqual(self.stops(), [])
        self.assertEqual(self.lines("loads")[-1], f"stop {L1}")  # its load is still stopped

    def test_files_that_changed_on_the_way_into_a_load_vm_stop_the_run(self):
        rc = self.run_sh("--quick", corrupt_vm=L1)
        self.assertEqual(rc, 1, self.out)
        self.assertIn(f"the files in {L1} do not match the source hash", self.out)
        self.assertIn("series --arm invm ", self.lines("measure_calls")[-1])  # no beside series ran
        self.assert_nothing_left_running()
        self.assertEqual(sorted(self.stops()), [VM, L1])

    def test_a_load_vm_with_another_cpu_count_stops_the_run(self):
        rc = self.run_sh("--quick", load_nproc=2)
        self.assertEqual(rc, 1, self.out)
        self.assertIn(f"load VM {L1} has 2 CPUs, not lima-load.yaml's 4", self.out)
        self.assert_nothing_left_running()
        self.assertEqual(sorted(self.stops()), [VM, L1])


class Quick(Sim):
    def test_a_quick_run_makes_each_step_once_with_one_load_vm(self):
        rc = self.run_sh("--quick")
        self.assertEqual(rc, 0, self.out)
        self.assertEqual(len(self.lines("loaded_at_series")), 8 + 2)
        self.assertEqual(self.lines("created"), [f"{VM} lima.yaml", f"{L1} lima-load.yaml"])
        self.assertIn("prepare --copies 3 --quick", self.lines("measure_calls")[0])
        self.assertTrue((self.repo / "quick-results" / "summary.md").exists())
        self.assertEqual(self.results(), ["earlier.txt"])
        self.assert_nothing_left_running()

    def test_a_series_over_before_tops_second_sample_still_gets_a_busy_share(self):
        # The stand-in series end well within the second the real top takes to its first counted sample.
        rc = self.run_sh("--quick", top_second_s=1)
        self.assertEqual(rc, 0, self.out)
        host = self.records("host_cpu", self.repo / "quick-results")
        self.assertEqual(len(host), 8 + 2)
        for h in host:
            self.assertEqual(set(h["busy_pct"]), {15.0}, h)

    def test_a_failed_top_leaves_every_busy_share_empty_without_holding_up_the_series(self):
        # checks.py counts an empty busy share as a missing reading
        # (test_checks.py, Host.test_an_unread_host_busy_share_is_a_missing_reading).
        rc = self.run_sh("--quick", top_fails=1)
        self.assertEqual(rc, 0, self.out)
        self.assertEqual([h["busy_pct"] for h in self.records("host_cpu", self.repo / "quick-results")], [[]] * 10)
        # Waiting out the full 5 s after each of the 10 series would be 500 waits of 0.1 s; the wait
        # stops as soon as the watcher has exited.
        self.assertLess(len(self.lines("watch_waits")), 100)

    def test_a_quick_run_notes_another_machine_and_keeps_its_output(self):
        rc = self.run_sh("--quick", private_running="start,sample")
        self.assertEqual(rc, 0, self.out)
        self.assertIn("[run] note: a full run needs the Mac to itself; other machines are running:", self.out)
        self.assertIn("[run] note: other machines were running during the measurement", self.out)
        self.assertTrue((self.repo / "quick-results" / "summary.md").exists())


if __name__ == "__main__":
    if not IN_GIT:
        print(f"test_run_sim.py: skipped, it needs a git checkout ({SLICE} is not in one)", file=sys.stderr)
    unittest.main()
