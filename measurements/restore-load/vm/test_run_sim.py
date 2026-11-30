"""Simulation of run.sh on the host: python3 -I test_run_sim.py (run from vm/, on macOS).

run.sh runs under /bin/bash (3.2 on macOS) in a throwaway git repository that
holds this directory's tracked files and, beside them, ../lib (the census of
the host's virtual machines), with stand-ins first on PATH for limactl, ps,
lsof, footprint, top, pmset, caffeinate, sleep, date, perl (the census's clock), sysctl,
journalctl and readlink (the host's time zone, so no test depends on the machine's), and with
stand-ins for the scripts it runs in the VMs (setup.sh, versions.sh,
measure.sh, load.py, summarize.py).

The stand-in limactl keeps each mf-restore-load* machine's state in a file,
runs "VM" commands on the host with the VM's /tmp/mf-restore-load* paths moved
into a directory of its own, and lists two other machines: mf-neighbour
(another measurement's) and privatebox (not named mf-*), each Stopped unless a
scenario makes it Running in phases of the run (a comma list of "start",
"sample" and "end"): "start" (before measure.sh prepare), "sample" (while the
measurement runs) or "end" (after measure.sh finish). Its "shell" runs with
../lib/guest-quiet-standins first on PATH and a guest of the VM's own for
guest-quiet (the package state that must not change under the measurement). The stand-in ps and lsof
are what the census reads: a Virtualization.framework VM process for each of
this slice's Running machines, holding its disk and busy, one for
mf-neighbour while it is Running, and the other VMs a scenario adds. The
stand-in load.py marks a VM as holding a load from its start to its stop, and
the stand-in measure.sh records, at each series, which VMs held one; it can
also fail a series or send run.sh a signal there.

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
import time
import unittest
from pathlib import Path

SLICE = Path(__file__).resolve().parent.parent
BASH = "/bin/bash"
VM, L1, L2, L3 = "mf-restore-load", "mf-restore-load-1", "mf-restore-load-2", "mf-restore-load-3"
# run.sh copies and hashes this directory's tracked files, so the simulation takes them from a git checkout.
IN_GIT = subprocess.run(["git", "rev-parse", "--is-inside-work-tree"], cwd=SLICE, capture_output=True).returncode == 0
LIB = SLICE.parent / "lib"
GQ_STANDINS = LIB / "guest-quiet-standins"
sys.path.insert(0, str(GQ_STANDINS))
import standin  # noqa: E402  (the guest-quiet stand-ins: a guest for each VM)
# The census's CPU limit for the other virtual machines, from the helper: loads are set as shares of it.
LIMIT_TEXT = subprocess.run(["bash", str(LIB / "vm-census.sh"), "limit"], check=True, capture_output=True,
                            text=True).stdout.strip()
LIMIT = float(LIMIT_TEXT)
# The census's lines name no process id: these are the stand-in VMs' (this slice's machines 500 to 503,
# mf-neighbour 601, the others 701 and 702), matched as whole numbers, not as digits of a hash or a figure.
PIDS = r"(?m)(^|[^0-9A-Za-z.:])(500|501|502|503|601|701|702)([^0-9A-Za-z.:]|$)"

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
    if [[ $* == *"{{.Dir}}"* ]]; then  # the census: each machine's state, and its directory where Lima keeps it
      home=${LIMA_HOME:-$HOME/.lima}
      for f in "$S"/vms/*; do [[ -f $f ]] && echo "${f##*/}|$(cat "$f")|$home/${f##*/}"; done
      st=Stopped; [[ ,${SIM_OTHER_RUNNING:-}, != *,$(phase),* ]] || st=Running
      echo "mf-neighbour|$st|$home/mf-neighbour"
      echo "privatebox|Running|$S/colima/privatebox"
      exit 0
    fi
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
  # A start or stop takes 1 s when SIM_SLOW_VM is set, and its end is logged ("started NAME", "stopped NAME").
  start)
    [[ -z ${SIM_SLOW_VM:-} ]] || /bin/sleep 1
    echo Running >"$S/vms/${!#}"
    echo "started ${!#}" >>"$S/calls"
    ;;
  stop)
    [[ -z ${SIM_SLOW_VM:-} ]] || /bin/sleep 1
    echo Stopped >"$S/vms/$2"
    echo "stopped $2" >>"$S/calls"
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
    # Each VM has its own guest for guest-quiet (../lib/guest-quiet-standins first on the VM's PATH);
    # SIM_MASK_FAILS_VM=NAME: NAME's units cannot be masked.
    export MF_GUEST_QUIET_ROOT=$S/gq/$vm PATH=$SIM_GQ_STANDINS:$PATH
    [[ ${SIM_MASK_FAILS_VM:-} != "$vm" ]] || export GQ_STANDIN_MASK_FAILS=1
    SIM_VM=$vm exec "${args[@]}"
    ;;
  copy)
    # The VM's output directory is root's (measure.sh makes it under sudo) and a copy into the VM writes as the VM's
    # user, so, as with Lima, a copy into it fails.
    to=${!#}
    if [[ $to == mf-*:/tmp/mf-restore-load-out* ]]; then
      echo "rsync: [receiver] mkstemp \"${to#*:}\" failed: Permission denied (13)" >&2
      exit 1
    fi
    args=()
    for a in "${@:2}"; do
      if [[ $a == mf-*:* ]]; then args+=("$S/guest/${a%%:*}${a#*:}"); else args+=("$a"); fi
    done
    exec cp -R "${args[@]}"
    ;;
  *) echo "stand-in limactl: unknown command $*" >&2; exit 1 ;;
esac
'''

# ps -A, for the census: launchd, a QEMU process (which the census does not count), a VM process for each of this
# slice's Running machines (pid 500 + its place in OWN, started when its state file was last written, 4 cores busy
# since then: its load), one for mf-neighbour (pid 601) in the phases SIM_OTHER_RUNNING names, the VMs of
# MF_SIM/foreign ("pid start-epoch since-epoch cpu-rate rss-kib": rate cores of CPU since since-epoch), and an idle
# one (pid 702) in the phases SIM_NEW_VM names. Fails in the phases SIM_PS_FAILS names.
PS = r'''#!/usr/bin/env python3
import os, sys, time
args = sys.argv[1:]
if args != ["-A", "-o", "pid=", "-o", "lstart=", "-o", "time=", "-o", "rss=", "-o", "comm="]:
    sys.exit(f"stand-in ps: unknown arguments {args}")
sim = os.environ["MF_SIM"]
def read(name):
    try:
        return open(os.path.join(sim, name)).read()
    except FileNotFoundError:
        return ""
phase = {"measuring": "sample", "measured": "end"}.get(read("phase").strip(), "start")
def now_in(var):
    return phase in os.environ.get(var, "").split(",")
if now_in("SIM_PS_FAILS"):
    sys.exit("ps: stand-in failure")
OWN = ["mf-restore-load", "mf-restore-load-1", "mf-restore-load-2", "mf-restore-load-3"]
x = ("/System/Library/Frameworks/Virtualization.framework/Versions/A/XPCServices/"
     "com.apple.Virtualization.VirtualMachine.xpc/Contents/MacOS/com.apple.Virtualization.VirtualMachine")
now = time.time()
print("    1 Mon Nov 23 09:00:00 2026      1:02.03   1024 /sbin/launchd")
print("  400 Mon Nov 23 09:00:00 2026      0:03.00 204800 /opt/homebrew/bin/qemu-system-x86_64")
rows = []
for i, name in enumerate(OWN):
    f = os.path.join(sim, "vms", name)
    if read(f"vms/{name}").strip() == "Running":
        t = os.path.getmtime(f)
        rows.append(f"{500 + i} {int(t)} {t} 4 4194304")
if now_in("SIM_OTHER_RUNNING"):
    rows.append(f"601 1690000000 {now} 0 102400")
rows += read("foreign").splitlines()
if now_in("SIM_NEW_VM"):
    rows.append(f"702 1700000000 {now} 0 102400")
for line in rows:
    pid, start, since, rate, rss = line.split()
    cpu = float(rate) * (now - float(since))
    lstart = time.strftime("%a %b %e %H:%M:%S %Y", time.localtime(int(start)))
    print(f"{int(pid):5d} {lstart} {int(cpu // 60)}:{cpu % 60:05.2f} {int(rss):6d} {x}")
'''

STANDINS = {
    "limactl": LIMACTL,
    "ps": PS,
    # lsof -F pn FILE..., for the census (its machines are always a list): each of this slice's machines holds its
    # disk (a .../NAME/disk) while it is Running; like lsof, exit 1 when a file has no holder. SIM_LSOF_LATE=NAME: the first
    # read of NAME's disk while it is Running finds no holder (a machine Lima lists as Running before its process
    # has opened its disk).
    "lsof": r'''#!/bin/bash
holder() {
  local i=0 n name=${1%/disk}
  name=${name##*/}
  [[ $1 == */disk ]] || return 1
  for n in mf-restore-load mf-restore-load-1 mf-restore-load-2 mf-restore-load-3; do
    if [[ $n == "$name" && $(cat "$MF_SIM/vms/$n" 2>/dev/null) == Running ]]; then
      if [[ ${SIM_LSOF_LATE:-} == "$n" && ! -e $MF_SIM/lsof_late ]]; then touch "$MF_SIM/lsof_late"; return 1; fi
      echo $((500 + i)); return 0
    fi
    i=$((i + 1))
  done
  return 1
}
[[ $1 == -F && $2 == pn ]] || { echo "stand-in lsof: unknown arguments $*" >&2; exit 1; }
shift 2
rc=0
for f; do if p=$(holder "$f"); then printf 'p%s\nf4\nn%s\n' "$p" "$f"; else rc=1; fi; done
exit $rc
''',
    # The census's clock (perl's Time::HiRes time, run.sh's and the helper's): the real time, moved on by
    # SIM_OP_SPAN_S for each start and stop of a machine so far, by SIM_SETUP_S once the restore VM is set up, and
    # by SIM_CENSUS_LATE_S once the measurement has finished. Any other perl call is perl's.
    "perl": r'''#!/bin/bash
[[ $* == '-MTime::HiRes=time -e printf "%.3f\n", time' ]] || exec /usr/bin/perl "$@"
t=$(/usr/bin/perl "$@") || exit
n=$(grep -c '^started \|^stopped ' "$MF_SIM/calls" 2>/dev/null)
d=$((${n:-0} * ${SIM_OP_SPAN_S:-0}))
[[ ! -e $MF_SIM/versions_ran ]] || d=$((d + ${SIM_SETUP_S:-0}))
[[ $(cat "$MF_SIM/phase" 2>/dev/null) != measured ]] || d=$((d + ${SIM_CENSUS_LATE_S:-0}))
awk -v t="$t" -v d="$d" 'BEGIN { printf "%.3f\n", t + d }'
''',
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
    # The census's memory read, footprint -f bytes --noCategories -p N...: a block for each asked pid that the ps
    # stand-in lists, as footprint prints it, with a footprint of a quarter of its resident memory there.
    "footprint": r'''#!/bin/bash
[[ "$1 $2 $3" == "-f bytes --noCategories" ]] || { echo "stand-in footprint: unknown arguments $*" >&2; exit 1; }
shift 3; want=" "
while [[ $# -ge 2 && $1 == -p ]]; do want+="$2 "; shift 2; done
[[ $# == 0 ]] || { echo "stand-in footprint: unknown arguments $*" >&2; exit 1; }
"$(dirname "$0")/ps" -A -o pid= -o lstart= -o time= -o rss= -o comm= |
while read -r pid _ _ _ _ _ _ rss _; do
  [[ $want != *" $pid "* ]] || printf 'com.apple.Virtualization.VirtualMachine [%s]: 64-bit    Footprint: %s B (16384 bytes per page)\n\nAuxiliary data:\n    phys_footprint: %s B\n\n' "$pid" "$((rss * 256))" "$((rss * 256))"
done
exit 0
''',
    "pmset": r'''#!/bin/bash
case "$*" in
  "-g batt") printf "Now drawing from '%s'\n -InternalBattery-0 (id=4242)\t100%%; charged; 0:00 remaining present: true\n" \
    "$([[ -n ${SIM_BATTERY:-} ]] && echo 'Battery Power' || echo 'AC Power')" ;;
  "-g log") [[ -z ${SIM_PMLOG_FAILS:-} ]] || exit 1; cat "$MF_SIM/pmlog" 2>/dev/null; true ;;
  *) exit 1 ;;
esac
''',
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
    "caffeinate": r'''#!/bin/bash
[[ $1 == -i ]] && shift
echo "$1" >"$MF_SIM/caffeinate_interpreter"
exec "$@"
''',
    # The sampler's sleep (30 s) takes 0.1 s, or ends the sampler when a scenario says so; the wait for
    # the watcher's sample (0.1 s) and the wait for the census lock (0.2 s) take their time and are logged
    # apart; every other sleep (the settles, rests and the census's retry) takes none and is logged with its length.
    "sleep": r'''#!/bin/bash
case $1 in
  30) if [[ -n ${SIM_KILL_SAMPLER:-} ]]; then touch "$MF_SIM/killed_sampler"; kill "$PPID"; exit 0; fi
      exec /bin/sleep 0.1 ;;
  0.1) echo "$1" >>"$MF_SIM/watch_waits"; exec /bin/sleep 0.1 ;;
  0.2) echo "$1" >>"$MF_SIM/census_waits"; exec /bin/sleep 0.2 ;;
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
    # (SIM_SIGNAL_AT="SIG: ARM STEP REP"), or change a VM's packages in each
    # beside series (SIM_PACKAGE_CHANGE="VM:KIND", a guest-quiet stand-in
    # change); finish waits until the sampler has
    # read the clock twice in the "sample" phase, then ends it. Under
    # SIM_CENSUS_LOCK_STUCK, prepare takes run.sh's census lock and keeps it.
    "vm/measure.sh": r'''#!/bin/bash
set -eu
sub=$1 out=$3
shift
echo "$sub ${*:3}" >>"$MF_SIM/measure_calls"
case $sub in
  prepare)
    echo measuring >"$MF_SIM/phase"; mkdir -p "$out"; echo '{"kind":"config"}' >"$out/samples.jsonl"
    if [[ -n ${SIM_CENSUS_LOCK_STUCK:-} ]]; then
      for f in "$TMPDIR"/mf-restore-load-census.??????; do
        until mkdir "$f.lock" 2>/dev/null; do /bin/sleep 0.05; done
        touch "$MF_SIM/lock_taken"
      done
    fi
    ;;
  series)
    at="$4 $6 $8"
    echo "$at:$(ls "$MF_SIM/active" 2>/dev/null | sed 's/^/ /' | tr -d '\n')" >>"$MF_SIM/loaded_at_series"
    echo '{"kind":"series"}' >>"$out/samples.jsonl"
    if [[ ${SIM_SIGNAL_AT:-} == *": $at" ]]; then kill -"${SIM_SIGNAL_AT%%:*}" "$(cat "$MF_SIM/runpid")"; fi
    [[ ${SIM_SERIES_FAILS_AT:-} != "$at" ]] || { echo "stand-in measure.sh: series failed" >&2; exit 1; }
    if [[ -n ${SIM_PACKAGE_CHANGE:-} && $4 == beside ]]; then
      MF_GUEST_QUIET_ROOT=$MF_SIM/gq/${SIM_PACKAGE_CHANGE%%:*} python3 -I "$SIM_GQ_STANDINS/standin.py" change \
        "${SIM_PACKAGE_CHANGE#*:}"
    fi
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
# what it was given to judge, for the test to set against the run's own load.jsonl
(Path(os.environ["MF_SIM"]) / "summarized-load.jsonl").write_bytes((d / "load.jsonl").read_bytes())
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


def as_from_a_terminal():
    """Sets the signals run.sh traps back to their default in the child, before run.sh starts. This suite may have
    been started with some of them ignored (INT by a script's &, HUP by nohup), the child would inherit that, and
    bash cannot trap a signal that was ignored when it started."""
    for s in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(s, signal.SIG_DFL)


def with_term_ignored():
    """As a terminal, except that TERM is ignored, as it is for a run started by a parent that ignored it."""
    as_from_a_terminal()
    signal.signal(signal.SIGTERM, signal.SIG_IGN)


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
        # The repository holds the slice and, beside it, lib/, as the real one does.
        self.bin, self.sim, self.root = self.tmp / "bin", self.tmp / "sim", self.tmp / "repo"
        self.repo = self.root / "restore-load"
        for d in (self.bin, self.sim, self.root, self.repo, self.sim / "vms"):
            d.mkdir()
        for name, text in STANDINS.items():
            (self.bin / name).write_text(text)
            (self.bin / name).chmod(0o755)
        (self.sim / "clock").write_text("1700000000\n")
        for v in (VM, L1, L2, L3):
            standin.make_guest(str(self.sim / "gq" / v))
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
        shutil.copytree(LIB, self.root / "lib")
        git = ["git", "-C", str(self.root), "-c", "user.name=sim", "-c", "user.email=sim@example.invalid"]
        subprocess.run(git + ["init", "-q"], check=True)
        subprocess.run(git + ["add", "-A"], check=True)
        subprocess.run(git + ["commit", "-qm", "sim"], check=True)

    def machine(self, name, state):
        (self.sim / "vms" / name).write_text(state + "\n")

    def other_vm(self, share):
        """Another virtual machine, started days ago, using a share of the census's CPU limit from now on."""
        with open(self.sim / "foreign", "a") as f:
            f.write(f"701 1690000000 {time.time()} {share * LIMIT} 307200\n")

    def census_left(self):
        """The census's sample files and locks still in TMPDIR (run.sh deletes them at exit)."""
        return list(self.tmp.glob("mf-restore-load-census.*"))

    def state(self, name):
        p = self.sim / "vms" / name
        return p.read_text().strip() if p.exists() else None

    def run_sh(self, *args, timeout=600, term_ignored=False, lang="C", **scenario):
        env = {"PATH": f"{self.bin}:/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(self.tmp),
               "TMPDIR": str(self.tmp), "MF_SIM": str(self.sim), "LANG": lang, "ORDER_SEED": str(SEED),
               "SIM_GQ_STANDINS": str(GQ_STANDINS)}
        env |= {f"SIM_{k.upper()}": str(v) for k, v in scenario.items()}
        p = subprocess.Popen([BASH, str(self.repo / "run.sh"), *args], env=env, stdout=subprocess.PIPE,
                             stderr=subprocess.STDOUT, text=True, errors="replace", start_new_session=True,
                             preexec_fn=with_term_ignored if term_ignored else as_from_a_terminal)
        (self.sim / "runpid").write_text(f"{p.pid}\n")
        try:
            self.out, _ = p.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            # run.sh and its sampler with it, so no sampler is left looping.
            os.killpg(p.pid, signal.SIGKILL)
            self.out, _ = p.communicate()
            self.fail(f"run.sh did not end within {timeout} s:\n{self.out}")
        return p.returncode

    def wrap_census(self, script):
        """Puts SCRIPT (bash, run with the helper's arguments) in front of the census helper, committed."""
        lib = self.root / "lib"
        (lib / "vm-census.sh").rename(lib / "vm-census-real.sh")
        (lib / "vm-census.sh").write_text(f'#!/bin/bash\n{script}\nexec bash "$(dirname "$0")/vm-census-real.sh" "$@"\n')
        (lib / "vm-census.sh").chmod(0o755)
        self.commit("wrapped census")

    def commit(self, message):
        """Commits the sim tree as it is now, so that a full run, which needs a committed tree, takes the change."""
        git = ["git", "-C", str(self.root), "-c", "user.name=sim", "-c", "user.email=sim@example.invalid"]
        subprocess.run(git + ["add", "-A"], check=True)
        subprocess.run(git + ["commit", "-qm", message], check=True)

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
        # Rests: a settle of the load in each step, one after each boot, and one after each cpu-* step. No
        # census sample was taken again (its 1 s retry): none is read while one of the run's machines starts.
        sleeps = self.lines("sleeps")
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
        # summarize.py, in the VM, judged the run's load records as they are (into the VM's root-owned output).
        self.assertEqual((self.sim / "summarized-load.jsonl").read_bytes(), (res / "load.jsonl").read_bytes())
        self.assertEqual((plan["kind"], plan["reps"], plan["copies"], plan["load_vms"]), ("plan", 5, 10, 3))
        self.assertEqual((plan["order_seed"], plan["cool_s"], plan["boot_settle_s"], plan["calibrate_samples"]),
                         (SEED, 15, 20, 3))
        self.assertEqual(plan["steps"], {"invm": INVM_STEPS, "beside": BESIDE_STEPS})
        self.assertEqual(plan["host"], {"ncpu": 14, "perflevel0_logicalcpu": 10, "perflevel1_logicalcpu": 4})
        self.assertIn("host cores at start: hw.ncpu=14 hw.perflevel0.logicalcpu=10 (performance)",
                      (res / "versions.txt").read_text())
        # the clock services' journal comes from this sim's journalctl, which guest-quiet's stand-in hands it to
        self.assertEqual((res / "timesync-journal.txt").read_text(), "-- No entries --\n")
        # Other machines appear only as counts, in every file; the samples hold the host's busy share.
        samples = (res / "lima-machines-during-run.txt").read_text()
        self.assertIn("  other Lima machines (not named mf-*): 2, of which 0 Running\n", samples)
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
        self.assert_rejected(rc, "the machine list (limactl list) could not be read at the end of the measurement; "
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

    def assert_leak(self, rc, pattern):
        # rejected, with the measurement's log (where the stand-in guest prints the leak) listed under the pattern
        self.assert_rejected(rc, f"[run] the output contains pattern {pattern} (")
        listed = self.out.split(f"contains pattern {pattern} (", 1)[1].split("\n", 1)[1].split("[run]", 1)[0]
        self.assertEqual(listed, "  measure.log\n", self.out)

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
        self.assert_refused(rc, "the machine list (limactl list) could not be read, so it cannot be shown that "
                                "no other machine is running")

    def test_uncommitted_changes_refuse_a_full_run(self):
        (self.repo / "vm" / "new.sh").write_text("echo\n")
        rc = self.run_sh()
        self.assert_refused(rc, "a full run needs a clean tree; uncommitted changes under restore-load/ or in "
                                "../lib/vm-census.sh, ../lib/guest-quiet.sh or ../lib/guest-quiet.py:\n?? vm/new.sh")
        self.assertIsNone(self.state(VM), "the VM was created")

    def test_uncommitted_changes_to_the_census_helper_refuse_a_full_run(self):
        with open(self.root / "lib" / "vm-census.sh", "a") as f:
            f.write("# changed\n")
        rc = self.run_sh()
        self.assert_refused(rc, " M ../lib/vm-census.sh")
        self.assertIsNone(self.state(VM), "the VM was created")

    def test_a_failed_first_census_sample_refuses_a_full_run(self):
        rc = self.run_sh(ps_fails="start")
        self.assert_refused(rc, "the census of the host's virtual machines failed (ps failed), so it cannot show "
                                "what runs beside this run")
        self.assertIsNone(self.state(VM), "the VM was created")
        self.assertEqual(self.census_left(), [], "the census samples were left")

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

    def run_with_term_ignored(self, **scenario):
        """A quick run started with TERM ignored, which must end on its own within the time a run takes here.

        An ignored signal is inherited and bash cannot trap it again, so a process that run.sh ends with TERM and
        then waits for would ignore it, and the run would wait for ever. The sampler sleeps 30 s for a stand-in
        0.1 s, so the whole run takes seconds; one that has to be killed after the timeout fails."""
        t0 = time.monotonic()
        rc = self.run_sh("--quick", timeout=60, term_ignored=True, **scenario)
        self.assertEqual(rc, 0, self.out)
        self.assertLess(time.monotonic() - t0, 45)
        self.assert_nothing_left_running()

    def test_the_sampler_ends_on_the_runs_stop_when_the_run_started_with_term_ignored(self):
        # The run waits for the sampler once the measurement has finished. The steps' top fails at once here, so
        # no watcher is left to end and only the sampler's wait can hold the run up.
        self.run_with_term_ignored(top_fails=1)
        self.assertIn("\nsample ", "\n" + (self.repo / "quick-results" / "lima-machines-during-run.txt").read_text())

    def test_the_step_watcher_ends_on_the_steps_end_when_the_run_started_with_term_ignored(self):
        # The run ends each step's top watcher and waits for it before the next step; every step's busy share
        # comes from it. Every run also has a sampler, so this needs the sampler to end too.
        self.run_with_term_ignored()
        busy = [h["busy_pct"] for h in self.records("host_cpu", self.repo / "quick-results")]
        self.assertEqual(len(busy), 10)
        self.assertTrue(all(b and set(b) == {15.0} for b in busy), busy)

    def test_a_failed_beside_step_stops_its_load_and_the_load_vms(self):
        rc = self.run_sh("--quick", series_fails_at="beside cpu-4 1")
        self.assertEqual(rc, 1, self.out)
        self.assertEqual(self.lines("loads")[-1], f"stop {L1}")
        self.assert_nothing_left_running()
        self.assertEqual(sorted(self.stops()), [VM, L1])
        # The load VM the cleanup stopped trips no census finding, and the census samples are deleted.
        self.assertNotIn("census", self.out)
        self.assertEqual(self.census_left(), [], "the census samples were left")

    def test_an_interrupt_stops_the_load_and_every_vm_the_run_started(self):
        # As when this suite is started with & from a script (INT ignored), under nohup (HUP ignored) or by a parent
        # that ignores TERM: run.sh is still started as from a terminal, so each signal still ends the run.
        for s in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
            self.addCleanup(signal.signal, s, signal.signal(s, signal.SIG_IGN))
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


class Census(Sim):
    """The census of the host's Virtualization.framework VMs (../lib/vm-census.sh), with one repeat of each step.
    Other VMs' loads are shares of its limit far enough from it (0.3, 3) that CPU times in hundredths of a second,
    over runs of a few seconds here, cannot move them across it. This slice's machines are 4 cores busy each while
    they run, so counting any of them as another VM would reject the run."""
    full_reps = 1

    def census_reads(self):
        """Indexes in the call log of the census's machine listings (limactl list with the directory)."""
        return [i for i, c in enumerate(self.calls()) if c.startswith("list ") and "{{.Dir}}" in c]

    def test_an_idle_vm_running_from_the_start_is_accepted_and_reported_anonymously(self):
        self.other_vm(0.3)
        rc = self.run_sh()
        self.assertEqual(rc, 0, self.out)
        versions = (self.repo / "results" / "versions.txt").read_text()
        self.assertIn("  census verdict: pass\n", versions)
        self.assertRegex(versions, r"(?m)^  at the start: other VM 1 started \S+ \S+$")
        self.assertRegex(versions, r"census helper measurements/lib/vm-census.sh \(not in the source hash\): SHA-256 "
                                   r"[0-9a-f]{64}\n")
        self.assertRegex(versions, r"guest-quiet helper measurements/lib/guest-quiet.sh and measurements/lib/guest-quiet.py "
                                   r"\(not in the source hash\): SHA-256 [0-9a-f]{64}, SHA-256 [0-9a-f]{64}\n")
        self.assertIn("uncommitted changes under measurements/restore-load and in measurements/lib/vm-census.sh, "
                      "measurements/lib/guest-quiet.sh and measurements/lib/guest-quiet.py at start: 0\n", versions)
        # The restore VM and the load VMs, all started after the first sample and busy, are this run's own
        # machines: none is new, and none is another VM.
        self.assertIn("  new since the start (not an own VM): none\n", versions)
        self.assertNotIn("other VM 2", versions)
        # The other VM's memory is its footprint (75 MiB), not its resident memory in ps (300 MiB).
        self.assertRegex(versions, r"; other VM 1 [0-9.]+ core 75 MiB\n")
        self.assertNotIn("memory unread", versions)
        # The report names no process id, path or other machine, and no census sample is left behind.
        self.assertNotRegex(versions, PIDS)
        for word in (str(self.tmp), "privatebox", "Virtualization.VirtualMachine.xpc", "qemu"):
            self.assertNotIn(word, versions)
        self.assertEqual(self.census_left(), [], "the census samples were left")

    def test_the_pid_check_finds_a_pid_and_passes_a_hash_and_a_figure(self):
        # The control for the anonymity check above: it must not pass a report that names a pid.
        self.assertRegex("  other VM 1 pid 701 started", PIDS)
        self.assertRegex("701\n", PIDS)
        self.assertNotRegex("SHA-256 a701b500c\n  0.701 core 5012 MiB, 1:5.00\n", PIDS)

    def test_a_busy_vm_rejects_the_run_and_keeps_the_output_as_rejects_do(self):
        self.other_vm(3)
        rc = self.run_sh()
        self.assert_rejected(rc, f"the census found the other virtual machines together over {LIMIT_TEXT} core in a "
                                 "sample interval; the run's timings are not valid")
        self.assertIn("census verdict: reject (other-vm-cpu)", (self.stage() / "versions.txt").read_text())
        self.assertEqual(self.census_left(), [], "the census samples were left")

    def test_a_vm_started_during_the_run_rejects_it(self):
        rc = self.run_sh(new_vm="sample,end")
        self.assert_rejected(rc, "the census found a virtual machine that was not running at the start; the run's "
                                 "timings are not valid")
        self.assertIn("census verdict: reject (new-vm)", (self.stage() / "versions.txt").read_text())

    def test_a_vm_seen_only_by_the_end_sample_rejects_the_run(self):
        # The VM starts once the measurement has finished: only the census sample at the end can see it.
        rc = self.run_sh(new_vm="end")
        self.assert_rejected(rc, "the census found a virtual machine that was not running at the start; the run's "
                                 "timings are not valid")

    def test_the_limit_in_the_message_is_the_helpers(self):
        # A changed limit in the helper reaches the message with no edit to run.sh. The helper's change leaves the
        # tree dirty, so this is a quick run, which notes the finding.
        helper = self.root / "lib" / "vm-census.sh"
        text = helper.read_text()
        self.assertEqual(text.count(f"VM_CENSUS_CPU_LIMIT={LIMIT_TEXT}\n"), 1)
        helper.write_text(text.replace(f"VM_CENSUS_CPU_LIMIT={LIMIT_TEXT}\n", "VM_CENSUS_CPU_LIMIT=2.5\n"))
        self.other_vm(40)
        rc = self.run_sh("--quick")
        self.assertEqual(rc, 0, self.out)
        self.assertIn("[run] note: the census found the other virtual machines together over 2.5 core in a sample "
                      "interval\n", self.out)

    def test_a_failed_census_sample_rejects_the_run(self):
        rc = self.run_sh(ps_fails="sample")
        self.assert_rejected(rc, "a census sample of the host's virtual machines failed; the run's timings are not "
                                 "valid")

    def test_a_quick_run_notes_the_census_findings_and_keeps_its_output(self):
        self.other_vm(3)
        rc = self.run_sh("--quick", new_vm="sample,end")
        self.assertEqual(rc, 0, self.out)
        self.assertIn("[run] note: the census found a virtual machine that was not running at the start\n", self.out)
        self.assertIn("[run] note: the census found the other virtual machines together over", self.out)
        self.assertIn("census verdict: reject (new-vm other-vm-cpu)",
                      (self.repo / "quick-results" / "versions.txt").read_text())

    def test_a_quick_run_goes_on_after_a_failed_first_census_sample(self):
        rc = self.run_sh("--quick", ps_fails="start")
        self.assertEqual(rc, 0, self.out)
        self.assertIn("[run] note: the census of the host's virtual machines failed at the start\n", self.out)
        self.assertIn("[run] note: a census sample of the host's virtual machines failed\n", self.out)

    def test_each_start_and_stop_lies_between_two_census_samples_and_none_is_read_during_it(self):
        # The sample after a start sees the machine holding its disk, so it is this run's own machine from its first
        # sample on, however soon it stops again; a machine half up or half down can be Running in Lima's list before
        # or after its process holds its disk, so no sample is read during a start or stop; and the samples on each
        # side come just before and just after it, so the interval spanning it spans only it. Only the sampler's
        # machine listings may come between.
        rc = self.run_sh("--quick", slow_vm=1)
        self.assertEqual(rc, 0, self.out)
        calls, reads = self.calls(), self.census_reads()
        listing = "list --format {{.Name}} "
        self.assertLess(reads[0], calls.index(f"start --tty=false {VM}"), "no census sample before the first start")
        for begin, end in ((f"start --tty=false {VM}", f"started {VM}"), (f"start --tty=false {L1}", f"started {L1}"),
                           (f"stop {L1}", f"stopped {L1}")):
            b, e = calls.index(begin), calls.index(end)
            self.assertFalse([i for i in reads if b < i < e], calls[b:e + 1])
            before, after = max(i for i in reads if i < b), min(i for i in reads if i > e)
            between = calls[before + 1:b] + calls[e + 1:after]
            self.assertTrue(all(c.startswith(listing) for c in between), (begin, calls[before:after + 1]))

    def test_long_starts_stops_and_setup_are_no_census_gap_nor_is_40_s(self):
        # Each start and stop of this run's machines takes 100 s on the census's clock and the restore VM's setup
        # 600 s: the intervals spanning a start or stop, and the one before the measurement, are not bounded. The
        # sample at the end comes 40 s after the sampler's last, within the 45 s bound.
        rc = self.run_sh(op_span_s=100, setup_s=600, census_late_s=40)
        self.assertEqual(rc, 0, self.out)
        self.assertNotIn("census", self.out)

    def test_a_census_gap_outside_a_start_or_stop_rejects_the_run(self):
        # The sample at the end comes 50 s after the sampler's last: another VM's burst between them would be
        # averaged over 50 s.
        rc = self.run_sh(census_late_s=50)
        self.assert_rejected(rc, "outside a start or stop of this run's machines (more than 45 s), so another VM's "
                                 "burst could be averaged away; the run's timings are not valid")
        self.assertRegex(self.out, r"the census samples left a gap of 5[01] s outside")

    def test_a_census_sample_that_ends_with_no_census_line_rejects_the_run(self):
        # The helper exits 3 with nothing printed (killed, say) once while the measurement runs: the sample is
        # recorded as failed, not as a blank line across which the judge would join two intervals into one. The
        # failed line is timed by the census's clock, so it leaves no census gap, which the date clock would.
        self.wrap_census('[[ $1 == sample && $(cat "$MF_SIM/phase" 2>/dev/null) == measuring && ! -e $MF_SIM/aborted ]] '
                         '&& { touch "$MF_SIM/aborted"; exit 3; }')
        rc = self.run_sh()
        self.assertTrue((self.sim / "aborted").exists(), "no census sample was aborted")
        self.assert_rejected(rc, "a census sample of the host's virtual machines failed; the run's timings are not "
                                 "valid")
        self.assertNotIn("the census samples left a gap", self.out)

    def test_an_aborted_first_census_sample_refuses_a_full_run_and_says_so(self):
        self.wrap_census('[[ $1 == sample && ! -e $MF_SIM/first ]] && { touch "$MF_SIM/first"; exit 3; }')
        rc = self.run_sh()
        self.assert_refused(rc, "the census of the host's virtual machines failed (sample aborted, exit 3), so it "
                                "cannot show what runs beside this run\n")
        self.assertIsNone(self.state(VM), "the VM was created")

    def test_a_first_census_sample_with_no_census_line_refuses_a_full_run(self):
        self.wrap_census('[[ $1 == sample && ! -e $MF_SIM/first ]] && { touch "$MF_SIM/first"; echo stray; exit 0; }')
        rc = self.run_sh()
        self.assert_refused(rc, "the census of the host's virtual machines failed (no census line), so it cannot show "
                                "what runs beside this run\n")

    def test_the_refusal_names_the_failed_samples_reason_only(self):
        # Any other line of the sample stays out of the reason, and is shown after it.
        self.wrap_census('[[ $1 == sample && ! -e $MF_SIM/first ]] && { touch "$MF_SIM/first"; echo "a stray line"; }')
        rc = self.run_sh(ps_fails="start")
        self.assert_refused(rc, "the census of the host's virtual machines failed (ps failed), so it cannot show "
                                "what runs beside this run\n")
        self.assertIn("[run] the census helper printed: a stray line\n", self.out)

    def test_a_census_helper_usage_error_is_named_in_the_refusal(self):
        # A load machine name outside mf-*: the helper refuses its arguments (exit 2) and prints why on stderr, which
        # the refusal shows, as the samples file holding it is removed at exit.
        run = (self.repo / "run.sh").read_text()
        self.assertEqual(run.count("\nLOAD_PREFIX=mf-restore-load-\n"), 1)
        (self.repo / "run.sh").write_text(run.replace("\nLOAD_PREFIX=mf-restore-load-\n", "\nLOAD_PREFIX=rl-load-\n"))
        self.commit("load machines outside mf-*")
        rc = self.run_sh()
        self.assert_refused(rc, "the census of the host's virtual machines failed (sample aborted, exit 2), so it "
                                "cannot show what runs beside this run\n"
                                "[run] the census helper printed: vm-census.sh: VM must be a measurement machine, mf-*\n")
        self.assertIsNone(self.state(VM), "the VM was created")

    def test_a_census_lock_held_too_long_stops_the_run(self):
        # Something holds the lock from measure.sh prepare on, while the sampler lives: the load VM's start waits
        # more than CENSUS_LOCK_WAIT_S (2 s here, at least 8 waits of 0.2 s and their overhead), then the run stops
        # as a failed step.
        run = (self.repo / "run.sh").read_text()
        self.assertEqual(run.count(" CENSUS_LOCK_WAIT_S=20\n"), 1)
        (self.repo / "run.sh").write_text(run.replace(" CENSUS_LOCK_WAIT_S=20\n", " CENSUS_LOCK_WAIT_S=2\n"))
        rc = self.run_sh("--quick", census_lock_stuck=1, timeout=60)
        self.assertTrue((self.sim / "lock_taken").exists(), "the lock was not taken")
        self.assert_rejected_early(rc, "the census lock was held for more than 2 s, so no machine could be started "
                                       "or stopped")
        self.assertGreaterEqual(len(self.lines("census_waits")), 8)
        self.assertNotIn(f"start --tty=false {L1}", self.calls())
        self.assert_nothing_left_running()

    def test_a_load_vm_listed_running_before_it_holds_its_disk_is_sampled_again_and_accepted(self):
        # The census takes the sample again (its 1 s retry), and the second read finds the load VM holding its disk.
        rc = self.run_sh(lsof_late=L1)
        self.assertEqual(rc, 0, self.out)
        self.assertTrue((self.sim / "lsof_late").exists(), "no census read found the load VM's disk unheld")
        self.assertEqual(self.lines("sleeps").count("1"), 1)
        self.assertIn("  census verdict: pass\n", (self.repo / "results" / "versions.txt").read_text())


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


MASK = "systemctl mask apt-daily.timer apt-daily-upgrade.timer unattended-upgrades.service"
GQ_LINE = "guest package state from the measurement's start to its end"


class GuestQuiet(Sim):
    """Ubuntu's automatic package jobs are masked in each VM before it is used, and a run whose VM's packages
    changed under the measurement is rejected (../lib/guest-quiet.sh); each with one repeat of each step."""
    full_reps = 1

    def index(self, pred):
        return [i for i, c in enumerate(self.calls()) if pred(c)]

    def test_each_vm_is_masked_before_its_use_and_compared_from_its_start_to_its_end(self):
        rc = self.run_sh("--quick")
        self.assertEqual(rc, 0, self.out)

        def gq(vm, step):
            return self.index(lambda c: c.startswith(f"shell --workdir / {vm} -- sudo python3 -I -B - {step}"))
        # The restore VM: masked before setup.sh, its start after versions.sh and before measure.sh prepare,
        # its end after measure.sh finish.
        setup, prepare = self.index(lambda c: "vm/setup.sh" in c), self.index(lambda c: "measure.sh prepare" in c)
        finish = self.index(lambda c: "measure.sh finish" in c)
        (quiet,), (start,), (end,) = gq(VM, "quiet"), gq(VM, "start"), gq(VM, "end")
        self.assertLess(quiet, setup[0])
        self.assertLess(max(self.index(lambda c: "vm/versions.sh" in c)), start)
        self.assertLess(start, prepare[0])
        self.assertLess(finish[0], end)
        # The load VM: masked and its start taken before it is first used, its end before it stops.
        (lquiet,), (lstart,), (lend,) = gq(L1, "quiet"), gq(L1, "start"), gq(L1, "end")
        first_use = min(self.index(lambda c: f" {L1} -- " in c and "vm/load.py" in c))
        beside = self.index(lambda c: "measure.sh series" in c and "--arm beside" in c)
        self.assertLess(lquiet, lstart)
        self.assertLess(lstart, first_use)
        self.assertLess(max(beside), lend)
        self.assertLess(lend, self.calls().index(f"stop {L1}"))
        for v in (VM, L1):
            self.assertIn(MASK, self.lines(f"gq/{v}/standin/calls"), v)
        self.assertRegex((self.repo / "quick-results" / "versions.txt").read_text(), rf"{GQ_LINE} \(.*\): unchanged\n")

    def test_restore_vm_packages_changed_during_the_measurement_reject_a_full_run(self):
        rc = self.run_sh(package_change=f"{VM}:dpkg")
        self.assert_rejected(rc, "a VM's package state changed during the measurement or could not be read; "
                                 "the run's timings are not valid:")
        self.assertIn(f"\n{VM}: packages_changed\n", self.out)
        self.assertRegex((self.stage() / "versions.txt").read_text(),
                         rf"{GQ_LINE} \(.*\): changed or not read: {VM}: packages_changed\n")

    def test_a_load_vms_upgrade_during_the_measurement_rejects_a_full_run(self):
        rc = self.run_sh(package_change=f"{L2}:unattended")
        self.assert_rejected(rc, "a VM's package state changed during the measurement")
        reason = f"{L2}: apt_log_changed /var/log/unattended-upgrades/unattended-upgrades.log"
        self.assertIn(f"\n{reason}\n", self.out)
        self.assertIn(f"changed or not read: {reason}\n", (self.stage() / "versions.txt").read_text())

    def test_a_package_change_rejects_a_quick_run_too(self):
        rc = self.run_sh("--quick", package_change=f"{L1}:history")
        self.assertEqual(rc, 1, self.out)
        self.assertIn(f"\n{L1}: apt_log_changed /var/log/apt/history.log\n", self.out)
        self.assertFalse((self.repo / "quick-results").exists(), self.out)
        self.assert_nothing_left_running()

    def test_a_restore_vm_whose_units_cannot_be_masked_is_not_set_up_or_measured(self):
        rc = self.run_sh("--quick", mask_fails_vm=VM)
        self.assert_refused(rc, f"the automatic package jobs of {VM} could not be masked, so it was not used:\n"
                                "not_masked apt-daily.timer")
        self.assertEqual(self.index(lambda c: "vm/setup.sh" in c), [])
        self.assert_nothing_left_running()

    def test_a_load_vm_whose_units_cannot_be_masked_is_not_used_and_the_run_stops(self):
        rc = self.run_sh("--quick", mask_fails_vm=L1)
        self.assert_rejected_early(rc, f"the automatic package jobs of {L1} could not be masked, so it was not used:")
        self.assertEqual(self.index(lambda c: f" {L1} -- " in c and "vm/load.py" in c), [])
        self.assert_nothing_left_running()


if __name__ == "__main__":
    if not IN_GIT:
        print(f"test_run_sim.py: skipped, it needs a git checkout ({SLICE} is not in one)", file=sys.stderr)
    unittest.main()
