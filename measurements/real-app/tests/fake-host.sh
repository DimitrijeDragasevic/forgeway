#!/bin/bash
# Stand-ins for the host tools run.sh calls, for tests/fullrun.sh: limactl (with a fake
# VM whose files live in a folder), pmset, caffeinate and sleep. tests/fullrun.sh links
# this file under each tool's name; it acts by the name it was called as. A VM command
# it does not know fails with "not handled", which tests/fullrun.sh looks for.
#
# Read from the environment (set by the test, one scenario at a time):
#   FAKE            the scenario's folder: state/ and calls.log
#   FAKE_VM_DIR     the fake VM's files (default FAKE/vm); shared to model a second run
#   FAKE_VM_NAME    the VM's name in limactl list (default mf-real-app; mf-real-app-cd for
#                   stages C and D)
#   FAKE_SLICE      the slice copy (for the "slice changed during the run" scenario)
#   FAKE_VM         stopped (default), running or absent: the VM before the run
#   FAKE_LIMA       yq_fail, edit_fail or start_fail
#   FAKE_SETUP      done (default), needed or fail
#   FAKE_INSTALL    reuse (default): install-needed answers current; needed: it answers
#                   needed; crash: it fails as a crash would; fail: the install fails
#   FAKE_NET        close_fail: closing the route fails; open: the route check fails
#   FAKE_BUSY       yes: an earlier stage unit is active
#   FAKE_STAGE      ok (default), failed, planted, word, no_names, no_exit, foreign_exit, stray,
#                   new_name: the catalog list gains a name the sample's leak-names.txt lacks,
#                   interrupt: the stage keeps running and run.sh gets a TERM while it waits,
#                   or interrupt_twice: the same, and a second TERM during the cleanup's scrub,
#                   or interrupt_hang: the same, and the cleanup's scrub hangs for 60 s
#   FAKE_POWER      ac (default) or battery: power at the start of the run
#   FAKE_POWER_END  battery: power turns to battery while the stage runs
#   FAKE_SLEEP      yes: the power log holds a sleep during the stage
#   FAKE_SAMPLE     failed: machine samples fail; other: another machine runs;
#                   stopped: samples show the VM stopped
#   FAKE_CLEANUP    scrub_fail: a scrub after the stage fails; stop_hang: stopping the VM
#                   hangs for 60 s and leaves it running; unit_stop_fail: stopping the
#                   stage unit fails while it still runs (a stage unit that has ended
#                   is gone: its stop exits 5); fault_close_fail: closing the route the fault left
#                   open fails; fetch_fail: the VM cannot say whether a folder exists
#   FAKE_SCRUB      fail: every scrub fails
#                   (test -d exits 2); rm_fail: removing the run's folder in the VM fails
set -uo pipefail
me=$(basename "$0")
st=$FAKE/state
VMD=${FAKE_VM_DIR:-$FAKE/vm}
mkdir -p "$st" "$VMD"
echo "$me $*" >> "$FAKE/calls.log"

# The first call of a run (caffeinate) sets the VM up as the scenario says.
if [[ ! -e $st/init ]]; then
  touch "$st/init"
  case ${FAKE_VM:-stopped} in
    stopped) echo Stopped > "$st/vm-status" ;;
    running) echo Running > "$st/vm-status" ;;
  esac
  if [[ ${FAKE_SETUP:-done} == "done" ]]; then mkdir -p "$VMD/var/lib/mf"; touch "$VMD/var/lib/mf/setup-v2"; fi
fi

# A VM path in the fake VM's folder; also maps the paths inside a shell string.
map() { local s=$1 p; for p in /data /opt/mf /var/lib/mf /var/log; do s=${s//$p/$VMD$p}; done; printf '%s' "$s"; }
power() { if [[ -e $st/power-battery ]]; then echo battery; else echo "${FAKE_POWER:-ac}"; fi; }
status() { cat "$st/vm-status" 2>/dev/null; }

case $me in
  caffeinate)
    [[ $1 == -i ]] && shift
    exec /bin/bash "$@" ;;
  sleep)
    # The interrupt scenario: run.sh's own wait for the stage (sleep 10, called from
    # run.sh's shell) sends that shell a TERM, as a Ctrl-C or a kill would.
    if [[ $1 == 10 && -e $st/interrupt ]]; then rm -f "$st/interrupt"; kill -TERM "$PPID"; fi
    exec /bin/sleep 0.2 ;;
  pmset)
    case "$*" in
      "-g batt")
        if [[ $(power) == ac ]]; then echo "Now drawing from 'AC Power'"; else echo "Now drawing from 'Battery Power'"; fi ;;
      "-g log")
        if [[ ${FAKE_SLEEP:-} == yes && -e $st/stage-time ]]; then
          printf '%s +0000 Sleep                \tEntering Sleep state\n' "$(cat "$st/stage-time")"
        fi ;;
      *) echo "fake-host: pmset $* is not handled" >&2; exit 97 ;;
    esac
    exit 0 ;;
  limactl) ;;
  *) echo "fake-host: $me is not handled" >&2; exit 97 ;;
esac

case $1 in
  --version) echo "limactl version 2.3.0"; exit 0 ;;
  list)
    if [[ $3 == *'{{.Name}}'* ]]; then
      [[ ${FAKE_SAMPLE:-} != failed ]] || exit 1
      vm_name=${FAKE_VM_NAME:-mf-real-app}
      if [[ ${FAKE_SAMPLE:-} == stopped ]]; then echo "$vm_name=Stopped"; else echo "$vm_name=$(status)"; fi
      [[ ${FAKE_SAMPLE:-} != other ]] || echo "mf-database-fork=Running"
    else
      status
    fi
    exit 0 ;;
  disk) exit 0 ;;
  create) echo Stopped > "$st/vm-status"; exit 0 ;;
  yq) [[ ${FAKE_LIMA:-} != yq_fail ]] || exit 1; echo '[]'; exit 0 ;;
  edit) [[ ${FAKE_LIMA:-} != edit_fail ]]; exit ;;
  start) [[ ${FAKE_LIMA:-} != start_fail ]] || exit 1; echo Running > "$st/vm-status"; exit 0 ;;
  stop) [[ ${FAKE_CLEANUP:-} != stop_hang ]] || exec /bin/sleep 60; echo Stopped > "$st/vm-status"; exit 0 ;;
  shell) ;;
  *) echo "fake-host: limactl $1 is not handled" >&2; exit 97 ;;
esac

# limactl shell --workdir / VM -- COMMAND...
shift 4; [[ ${1:-} == -- ]] && shift
[[ $(status) == Running ]] || { echo "fake-host: the VM is not running" >&2; exit 98; }
[[ $1 == sudo ]] && shift
cmd=$1; shift

# The stage unit: writes what mf.py stage-a (or stage_cd.py stage-c or stage-d) leaves
# behind; stages C and D also leave a recording, the server's, a browser command's and
# the database's output and the page list in the run's bulk folder, which only the VM's
# scrub removes. The planted catalog name is put together
# here, so that no slice file holds it and the tree scan stays clean.
stage() {
  local line=$1 vr=$2 name run mode rc=0 out priv n planted=qzx letter
  local re='stage-([acd]) /data/profile/([a-z0-9-]+) (full|quick) ([0-9a-z-]+)'
  planted+=gadget; planted+=_ledger
  [[ $line =~ $re ]] || { echo "fake-host: stage line not understood" >&2; exit 96; }
  letter=$(tr '[:lower:]' '[:upper:]' <<<"${BASH_REMATCH[1]}")
  name=${BASH_REMATCH[2]} mode=${BASH_REMATCH[3]} run=${BASH_REMATCH[4]}
  out=$VMD/data/out/$name/$run priv=$VMD/data/private/$name/$run vr=$(map "$vr")
  mkdir -p "$out" "$priv/names" "$vr"
  echo "$letter" > "$st/stage-letter"
  if [[ $letter != A ]]; then
    mkdir -p "$priv.bulk/har/A"; echo '{}' > "$priv.bulk/har/A/r1.har"; echo 'listening' > "$priv.bulk/server-001.log"
    echo 'done' > "$priv.bulk/node-discover.log"; echo '[]' > "$priv.bulk/pages.json"; echo 'ready' > "$priv.bulk/postgres.log"
  fi
  date '+%Y-%m-%d %H:%M:%S' > "$st/stage-time"
  [[ ${FAKE_POWER_END:-} != battery ]] || touch "$st/power-battery"
  echo "PASS run_completed mode=$mode" > "$out/checks.txt"
  echo "Stage $letter, $mode run: every check passed." > "$out/summary.md"
  case ${FAKE_STAGE:-ok} in
    failed) rc=1 ;;
    planted) echo "a table named $planted" >> "$out/summary.md" ;;
    word) echo "a zeppelin" >> "$out/summary.md" ;;
    stray) touch "$FAKE_SLICE/stray" ;;
  esac
  if [[ ${FAKE_STAGE:-ok} != no_names ]]; then
    # The sample's lists are those of its leak-names.txt, as a run of the unchanged
    # sample writes them; another profile's (even with a copy of that file, as the
    # variants of tests/faults.sh have) are a catalog name and a path segment.
    if [[ $name == sample ]]; then
      # shellcheck source=../lib.sh
      . "$FAKE_SLICE/lib.sh"
      for n in $NAMES_LISTS; do decode_names "$VMD/data/profile/$name/leak-names.txt" "$n" > "$priv/names/$n.txt"; done
      [[ ${FAKE_STAGE:-ok} != planted ]] || echo "$planted" >> "$priv/names/catalog.txt"
    else
      echo "$planted" > "$priv/names/catalog.txt"
      echo api > "$priv/names/profile.txt"
      : > "$priv/names/private.txt"; : > "$priv/names/allow.txt"
    fi
    # A schema that gained a name the sample's leak-names.txt does not have yet.
    if [[ ${FAKE_STAGE:-ok} == new_name ]]; then n=qzx; n+=fresh; echo "$n" >> "$priv/names/catalog.txt"; fi
    for n in catalog profile private allow; do
      echo "$n.txt $(grep -c '' "$priv/names/$n.txt") $(shasum -a 256 "$priv/names/$n.txt" | cut -c1-64)"
    done > "$priv/names/manifest.txt"
  fi
  printf '10:00:00 phase restore\n10:00:01 check PASS run_completed\n' > "$vr/stdout"
  case ${FAKE_STAGE:-ok} in
    no_exit) ;;
    interrupt) touch "$st/interrupt" "$st/stage-active" ;;
    interrupt_twice) touch "$st/interrupt" "$st/stage-active" "$st/second-signal" ;;
    interrupt_hang) touch "$st/interrupt" "$st/stage-active" "$st/hang-scrub" ;;
    foreign_exit) echo "another-run 0" > "$vr/exit" ;;
    *) echo "$run $rc" > "$vr/exit" ;;
  esac
}

case $cmd in
  mkdir|chmod|rm|test|cat|tail)
    [[ ${FAKE_CLEANUP:-} != fetch_fail || $cmd != test || $1 != -d ]] || exit 2
    [[ ${FAKE_CLEANUP:-} != rm_fail || $cmd != rm || ${*: -1} != /var/lib/mf/run/* ]] || exit 1
    args=(); for a in "$@"; do args+=("$(map "$a")"); done
    "$cmd" "${args[@]}" ;;
  tar)
    dir='' x=0
    while (($#)); do case $1 in -C) dir=$2; shift ;; -xf) x=1 ;; esac; shift; done
    if ((x)); then mkdir -p "$(map "$dir")"; tar -C "$(map "$dir")" -xf -; else tar -C "$(map "$dir")" -cf - .; fi ;;
  sh)
    [[ $1 == -c ]] || exit 97
    sh -c "$(map "$2")" ;;
  python3)
    case $3 in
      scrub)
        # The second interrupt: the scrub after the stage (the cleanup's) sends run.sh a
        # TERM. The cleanup runs it under a time limit, so run.sh is its grandparent.
        if [[ -e $st/second-signal ]]; then
          rm -f "$st/second-signal"
          p=$PPID; [[ $(ps -o comm= -p "$p") != *perl* ]] || p=$(ps -o ppid= -p "$p" | tr -d ' ')
          kill -TERM "$p"
        fi
        # A cleanup's scrub that hangs, until its time limit ends it.
        if [[ -e $st/hang-scrub ]]; then rm -f "$st/hang-scrub"; exec /bin/sleep 60; fi
        [[ ${FAKE_CLEANUP:-} != scrub_fail || ! -e $st/stage-time ]] || exit 1
        [[ ${FAKE_SCRUB:-} != fail ]] || exit 1
        exit 0 ;;
      install-needed)   # 10 needed, 11 current, as mf.py answers
        case ${FAKE_INSTALL:-reuse} in
          reuse) exit 11 ;;
          crash) echo "fake-host: install-needed crashed" >&2; exit 1 ;;
          *) exit 10 ;;
        esac ;;
      *) echo "fake-host: mf.py $3 is not handled" >&2; exit 97 ;;
    esac ;;
  bash)
    if [[ $1 == -c ]]; then   # setup, the route fault and its repair
      if [[ $2 == *setup.sh* ]]; then
        [[ ${FAKE_SETUP:-} != fail ]] || exit 1
        mkdir -p "$VMD/var/lib/mf"; touch "$VMD/var/lib/mf/setup-v2"
      fi
      if [[ $2 =~ setup-cd\.sh\ ([0-9a-f]+) ]]; then   # stages C and D: the marker names its key
        mkdir -p "$VMD/var/lib/mf"; touch "$VMD/var/lib/mf/setup-cd-${BASH_REMATCH[1]}"
        echo "${BASH_REMATCH[1]}" >> "$st/setup-cd"
      fi
      [[ ${FAKE_CLEANUP:-} != fault_close_fail || $2 != *"net.sh close"* ]] || exit 1
      exit 0
    fi
    case $2 in
      state) echo closed ;;
      open) : ;;
      close) [[ ${FAKE_NET:-} != close_fail ]] || exit 1; [[ -z ${3:-} ]] || echo "window destinations 2" ;;
      check) echo "route closed: probes blocked 16"; [[ ${FAKE_NET:-} != open ]] ;;
      *) echo "fake-host: net.sh $2 is not handled" >&2; exit 97 ;;
    esac ;;
  systemctl)
    case $1 in
      list-units) [[ ${FAKE_BUSY:-} != yes ]] || echo "mf-stage-a-earlier.service loaded active running" ;;
      is-active) [[ -e $st/stage-active ]] || exit 3 ;;
      # A stage unit that has ended is collected: its stop exits 5, as systemd's does.
      stop)
        if [[ ${2:-} == mf-stage-* ]]; then
          [[ ${FAKE_CLEANUP:-} != unit_stop_fail ]] || exit 1
          [[ -e $st/stage-active ]] || exit 5
          rm -f "$st/stage-active"
        fi ;;
      show)  # show -p ActiveState --value UNIT
        if [[ -e $st/stage-active ]]; then echo active; else echo inactive; fi ;;
      *) echo "fake-host: systemctl $1 is not handled" >&2; exit 97 ;;
    esac ;;
  systemd-run)
    unit='' outfile=''
    for a in "$@"; do case $a in --unit=*) unit=${a#--unit=} ;; StandardOutput=file:*) outfile=${a#StandardOutput=file:} ;; esac; done
    case $unit in
      mf-netwin-install)
        [[ ${FAKE_INSTALL:-} != fail ]] || exit 1
        a=("$@"); n=${#a[@]}   # ... mf.py install /data/profile/NAME RUN_NAME COMMIT fresh|reuse
        mkdir -p "$(dirname "$(map "$outfile")")" "$VMD/data/app/$(basename "${a[n-4]}")"
        echo "${a[n-2]} ${a[n-1]}" > "$st/install-args"   # the commit and fresh|reuse
        echo "10:00:00 install done" > "$(map "$outfile")" ;;
      mf-stage-*) stage "${*: -1}" "$(dirname "$outfile")" ;;
      *) echo "fake-host: unit $unit is not handled" >&2; exit 97 ;;
    esac ;;
  *) echo "fake-host: VM command $cmd is not handled" >&2; exit 97 ;;
esac
