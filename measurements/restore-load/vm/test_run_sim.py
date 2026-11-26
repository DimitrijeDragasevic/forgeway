"""Simulation of run.sh on the host: python3 -I test_run_sim.py (run from vm/, on macOS).

run.sh runs under /bin/bash (3.2 on macOS) in a throwaway git repository that
holds this directory's tracked files, with stand-ins first on PATH for
limactl, pmset, caffeinate, sleep, date, sysctl and journalctl, and with
stand-ins for the scripts it runs in the VMs (setup.sh, versions.sh,
measure.sh, load.py, summarize.py).

The stand-in limactl keeps each mf-restore-load* machine's state in a file,
runs "VM" commands on the host with the VM's /tmp/mf-restore-load* paths moved
into a directory of its own, and lists two other machines: mf-neighbour
(another measurement's) and privatebox (not named mf-*), each Stopped unless a
scenario makes it Running in phases of the run (a comma list of "start", "sample"
and "end"): "start" (before measure.sh
prepare), "sample" (while the measurement runs) or "end" (after measure.sh
finish). The stand-in load.py marks a VM as holding a load from its start to
its stop, and the stand-in measure.sh records, at each series, which VMs held
one; it can also fail a series or send run.sh a signal there.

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
  stop) echo Stopped >"$S/vms/$2" ;;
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

STANDINS = {
    "limactl": LIMACTL,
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
    # The sampler's sleep (30 s) takes 0.1 s, or ends the sampler when a scenario says so;
    # the load's settle (10 s) takes none.
    "sleep": r'''#!/bin/bash
case $1 in
  30) if [[ -n ${SIM_KILL_SAMPLER:-} ]]; then touch "$MF_SIM/killed_sampler"; kill "$PPID"; exit 0; fi
      exec /bin/sleep 0.1 ;;
  10) echo settle >>"$MF_SIM/settles" ;;
  *) exec /bin/sleep "$@" ;;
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
(d / "summary.json").write_text(json.dumps({"counts": {"failed_checks": rc, "failed_copies": 2, "slow_copies": 5,
                                                       "off_target": 6, "missing_readings": 3, "lost_pins": 4}}))
sys.exit(rc)
''',
}
COUNTS = ("summarize.py counted {} failed checks, 2 failed copies (no answer), 5 slow copies, "
          "6 off-target load readings during series, 3 missing readings\n")
RESULTS = ["first-answer-vs-load.svg", "lima-machines-during-run.txt", "load.jsonl", "measure.log", "samples.jsonl",
           "summary.json", "summary.md", "timesync-journal.txt", "versions.txt"]
INVM_STEPS = ["none", "cpu-1", "cpu-2", "cpu-3", "cpu-4", "mem-40", "mem-60", "mem-80"]


FULL_SIZES = "REPS=5 COPIES=10 LOAD_VMS=3"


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
               "TMPDIR": str(self.tmp), "MF_SIM": str(self.sim), "LANG": "C"}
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
                                          f"first-answer-vs-load.svg)\n[run] {COUNTS.format(0)}"), self.out)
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
        self.assertEqual(len(self.lines("settles")), 60)
        self.assertIn(f"start {VM} cpu=0 mem=80", self.lines("loads"))
        self.assertIn(f"start {L3} cpu=4 mem=0", self.lines("loads"))
        # Each repeat starts its arm's steps at a different one.
        firsts = [line.split()[1] for line in loaded if line.startswith("invm ")][::8]
        self.assertEqual(firsts, INVM_STEPS[:5])
        # The load VMs ran only in the beside arm: started after the last in-VM series, stopped before finish.
        calls = self.calls()
        last_invm = max(i for i, c in enumerate(calls) if "measure.sh series" in c and "--arm invm" in c)
        first_start = min(i for i, c in enumerate(calls) if c == f"start --tty=false {L1}")
        finish = next(i for i, c in enumerate(calls) if "measure.sh finish" in c)
        self.assertLess(last_invm, first_start)
        self.assertLess(max(i for i, c in enumerate(calls) if c == f"stop {L1}"), finish)
        # The plan and the host's cores, read at run time.
        res = self.repo / "results"
        plan = json.loads((res / "load.jsonl").read_text().splitlines()[0])
        self.assertEqual((plan["kind"], plan["reps"], plan["copies"], plan["load_vms"]), ("plan", 5, 10, 3))
        self.assertEqual(plan["steps"], {"invm": INVM_STEPS, "beside": ["none", "cpu-4", "cpu-8", "cpu-12"]})
        self.assertEqual(plan["host"], {"ncpu": 14, "perflevel0_logicalcpu": 10, "perflevel1_logicalcpu": 4})
        self.assertIn("host cores: hw.ncpu=14 hw.perflevel0.logicalcpu=10 (performance)", (res / "versions.txt").read_text())
        # Other machines appear only as a count, in every file.
        self.assertIn("  other Lima machines (not named mf-*): 2, of which 0 Running\n",
                      (res / "lima-machines-during-run.txt").read_text())
        for f in res.rglob("*"):
            self.assertNotIn("privatebox", f.read_text(), f)


class Rejections(Sim):
    """A full run rejected at the end; each with one repeat of each step."""
    full_reps = 1

    def test_a_machine_not_named_mf_running_in_a_sample_rejects_the_run(self):
        rc = self.run_sh(private_running="sample")
        self.assert_rejected(rc, "other Lima machines were running during the measurement; the run's timings are "
                                 "not valid\nother Lima machines (not named mf-*): 2, of which 1 Running")
        self.assertNotIn("privatebox", self.out)

    def test_another_measurement_machine_in_a_sample_rejects_the_run(self):
        rc = self.run_sh(other_running="sample")
        self.assert_rejected(rc, "other Lima machines were running during the measurement; the run's timings are "
                                 "not valid\nmf-neighbour Running")

    def test_another_machine_at_the_end_rejects_the_run(self):
        rc = self.run_sh(private_running="end")
        self.assert_rejected(rc, "other Lima machines were running during the measurement")
        end_block = (self.stage() / "lima-machines-during-run.txt").read_text().rsplit("\nend ", 1)[1]
        self.assertIn("  other Lima machines (not named mf-*): 2, of which 1 Running", end_block)

    def test_a_sample_that_could_not_list_the_machines_rejects_the_run(self):
        rc = self.run_sh(list_fails="sample")
        self.assert_rejected(rc, "samples could not read Lima's machine list; the run's timings are not valid")

    def test_a_gap_between_samples_rejects_the_run(self):
        rc = self.run_sh(date_step=100)
        self.assert_rejected(rc, "the machine samples left a gap of 100 s (more than 75 s), so a machine could have "
                                 "run unseen")

    def test_a_sampler_that_died_rejects_the_run(self):
        rc = self.run_sh(kill_sampler=1)
        self.assert_rejected(rc, "the machine sampler died during the measurement")

    def test_a_host_sleep_rejects_the_run(self):
        rc = self.run_sh(host_slept=1)
        self.assert_rejected(rc, "the host slept during the measurement; its timings are not valid")

    def test_a_failed_listing_at_the_end_rejects_the_run(self):
        rc = self.run_sh(list_fails="end")
        self.assert_rejected(rc, "limactl list failed at the end of the measurement; the run's timings are not valid")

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
        self.assert_refused(rc, "a full run needs the Mac to itself; other Lima machines are running:\n"
                                "mf-neighbour Running")
        self.assertIsNone(self.state(VM), "the VM was created")

    def test_a_machine_not_named_mf_running_at_the_start_refuses_a_full_run(self):
        rc = self.run_sh(private_running="start")
        self.assert_refused(rc, "a full run needs the Mac to itself; other Lima machines are running:\n"
                                "other Lima machines (not named mf-*): 2, of which 1 Running")
        self.assertNotIn("privatebox", self.out)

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
        self.assert_refused(rc, "limactl list failed, so it cannot be shown that no other machine is running")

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

    def test_a_quick_run_notes_another_machine_and_keeps_its_output(self):
        rc = self.run_sh("--quick", private_running="start,sample")
        self.assertEqual(rc, 0, self.out)
        self.assertIn("[run] note: a full run needs the Mac to itself; other Lima machines are running:", self.out)
        self.assertIn("[run] note: other Lima machines were running during the measurement", self.out)
        self.assertTrue((self.repo / "quick-results" / "summary.md").exists())


if __name__ == "__main__":
    if not IN_GIT:
        print(f"test_run_sim.py: skipped, it needs a git checkout ({SLICE} is not in one)", file=sys.stderr)
    unittest.main()
