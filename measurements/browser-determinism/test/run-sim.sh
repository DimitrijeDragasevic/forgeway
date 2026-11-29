#!/usr/bin/env bash
# Usage (on the host, by hand, from a clean checkout; needs bash, git and python3, not the machine): test/run-sim.sh
# Proves run.sh's acceptance, rejection, refusal and recovery by running the real run.sh on committed copies of the
# slice and of ../lib in a temporary repository, with stand-ins for limactl, pmset, caffeinate, id, scutil and readlink
# and the guest stand-ins of
# ../lib/guest-quiet-standins (the guest's package jobs masked before provisioning, its package state taken before the
# measurement and compared after it, a changed or unquiet guest rejected): an accepted run replaces its
# destination; a rejected, refused or interrupted run leaves it unchanged; accepted results are never deleted before
# their replacement is in place, whichever acceptance step was interrupted or failed; the sources hash covers what is
# sent and run.sh; a repeat replays the first run's recordings, checked against the first run's record of them before
# anything runs (vm/measure.sh), and needs that record and the first run's tryout; TERM, INT and HUP end a run at once
# and a machine Running at the start is left Running; a run in a terminal with tostop set (under script) is not stopped
# by its own output; after a KILL the next call says whether the killed run started the machine and whether it is
# Running; a full run with ../lib/guest-quiet.py uncommitted is refused; an output that names the stand-in user, host,
# time zone or city, or a home directory, is rejected (leak), also after a byte that is not valid UTF-8 under a UTF-8
# locale, and a pattern that cannot be read rejects the run (leak-check-failed); versions.txt records the guest's UTC
# offset and same or different against the host's zone, never the zone's name (a fake zone). Exits 1 if any scenario
# fails.
unset BD_TEST_SAMPLE_S
SLICE=$(cd "$(dirname "$0")/.." && pwd); W=$(mktemp -d "${TMPDIR:-/tmp}/run-sim.XXXXXX")
# nothing started here outlives the test, whatever a scenario left running
trap 'pkill -f "$W/" 2>/dev/null; rm -rf "$W"' EXIT
mkdir -p "$W/bin"
cat > "$W/bin/limactl" <<'EOF'
#!/usr/bin/env bash
F=$STUB; echo "limactl $*" | cut -c1-160 >> $F/calls
case "$1" in
  --version) if [ -n "${STUB_REAL_VERSION:-}" ]; then echo "limactl version 2.0.0"; else echo "limactl stand-in for test/run-sim.sh"; fi ;;
  list)
    if [ "$*" = list ]; then echo "NAME STATUS"; echo "mf-browser-determinism $(cat $F/state)"; [ -e $F/others ] && echo "mf-other Running"; exit 0; fi
    case "$*" in
      *"{{.Name}} {{.Status}}"*) [ -e $F/listfail ] && { echo "list failed" >&2; exit 1; }; echo "mf-browser-determinism $(cat $F/state)"; [ -e $F/others ] && echo "mf-other Running"; echo "mf-idle Stopped" ;;
      *"{{.Status}}"*) cat $F/state ;;
      *) echo "4 CPUs, 4294967296 bytes memory" ;;
    esac ;;
  start) echo Running > $F/state ;;
  stop) echo Stopped > $F/state ;;
  shell)
    case "$*" in
      *" python3 -I -B - "*)  # guest-quiet's helper (../lib/guest-quiet.sh), run as root against the guest stand-ins
        a=("$@"); while [ "${a[0]}" != python3 ]; do a=("${a[@]:1}"); done
        MF_GUEST_QUIET_ROOT=$F/guest PATH="$STUB_HERE/../lib/guest-quiet-standins:$PATH" exec "${a[@]}" ;;
      *"-cf -"*) tar -C $F/out -cf - . ;;
      *measure.sh*)
        date '+%Y-%m-%d %H:%M:%S' > $F/measure-time
        echo "measure step output"  # reaches the run's terminal through run.sh's tee
        case "${STUB_DURING:-}" in
          others) touch $F/others ;;
          others-briefly) touch $F/others; sleep 3; rm -f $F/others ;;
          list-fails-briefly) touch $F/listfail; sleep 3; rm -f $F/listfail ;;
          list-fails-after) touch $F/listfail ;;  # from here on: the end listing fails, no sample falls in the run
          replaced) mkdir -p "$STUB_HERE/.replaced" ;;
          term) kill -TERM "$(cat $F/runsh-pid)"; sleep 1 ;;
          long) echo $$ > $F/measure-pid; exec sleep 20 ;;  # a measure step that lasts, for signals sent from outside
          gq-*) MF_GUEST_QUIET_ROOT=$F/guest python3 -I "$STUB_HERE/../lib/guest-quiet-standins/standin.py" change "${STUB_DURING#gq-}" ;;  # the guest's packages change under the measurement
        esac
        mkdir -p $F/out/har; echo new > $F/out/table.md; echo '[]' > $F/out/summary.json; echo '{}' > $F/out/har/recordings.json
        echo '{}' > $F/out/har-hash.json; echo '{}' > $F/out/tryout.json
        # STUB_LEAK=N: an output that holds a leak pattern of run.sh (the stand-in id, scutil and readlink give 1, 2
        # and 5): 1 in other case, 4 in a nested file, 5 as the zone name (5), the city in other case (6) and the city
        # with spaces (7); 8 the versions.txt that vm/measure.sh writes; 9 the user in a text file that also
        # holds a NUL; 10 a PNG image whose bytes spell the user; 11 the user after a byte that is not valid UTF-8
        case "${STUB_LEAK:-}" in
          1) echo "browser: /x/SimUser.guest/pw" > $F/out/versions.txt ;;
          2) echo "built on sim-host" > $F/out/versions.txt ;;
          3) echo "at /Users/x" > $F/out/versions.txt ;;
          4) mkdir -p $F/out/examples/a; echo "<p>/home/x</p>" > $F/out/examples/a/dom.html ;;
          5) echo "system timezone: Sim_Area/Sim_City" > $F/out/versions.txt ;;
          6) echo "near SIM_CITY" > $F/out/versions.txt ;;
          7) echo "<p>Sim City</p>" > $F/out/examples.html ;;
          8) # the versions.txt that the real vm/measure.sh writes, run in a stand-in VM whose time zone is the host's
            # (STUB_ZONE, as readlink gives it below), readable where an Ubuntu VM keeps it: /etc/timezone, the link
            # /etc/localtime and timedatectl. The commands it would run in the VM are functions here, which win over
            # any command of the path it sets; node, pkill and the server do nothing, and no test or browser runs.
            V=$F/vm-home; rm -rf $V; mkdir -p $V/bd/vm; cp "$STUB_HERE/vm/measure.sh" $V/bd/vm/
            echo 'exit 0' > $V/bd/vm/server.sh
            export STUB_VM_ZONE=${STUB_GUEST_ZONE:-${STUB_ZONE:-Sim_Area/Sim_City}} PRETTY_NAME="Ubuntu 24.04.5 LTS"  # no /etc/os-release here
            uname() { case "$*" in -s) echo Linux ;; *) echo "Linux 6.8.0 aarch64" ;; esac; }
            node() { case "${1:-}" in -v) echo v22.11.0 ;; -p) echo stand-in ;; esac; }
            pkill() { :; }; nproc() { echo 4; }; free() { echo "Mem: 3904 1 1"; }
            cat() { if [ "$*" = /etc/timezone ]; then echo "$STUB_VM_ZONE"; else command cat "$@"; fi; }
            readlink() { if [ "$*" = /etc/localtime ]; then echo "/usr/share/zoneinfo/$STUB_VM_ZONE"; else command readlink "$@"; fi; }
            timedatectl() { echo "$STUB_VM_ZONE"; }
            export -f uname node pkill nproc free cat readlink timedatectl
            a="$*"; m=${a##*vm/measure.sh }
            (cd $V/bd && HOME=$V bash vm/measure.sh "$m") > $F/vm-measure.out 2>&1
            command cat $V/bd/res/"$m"/versions.txt > $F/out/versions.txt ;;
          9) printf '{"error":"x\\u0000"}\0\n{"browser":"/x/SimUser.guest/pw"}\n' > $F/out/runs.jsonl ;;
          10) mkdir -p $F/out/examples/a; printf '\211PNG\r\n\032\n\0\0\0\rIHDR\0\0\3\40SimUser\0' > $F/out/examples/a/g1.png ;;
          11) printf '{"error":"caf\351"} {"browser":"/x/SimUser.guest/pw"}\n' > $F/out/runs.jsonl ;;
        esac
        case "${STUB_CHECKS:-ok}" in
          fail) echo "CHECK FAILED: x" > $F/out/checks.txt; exit 1 ;;
          controls-fail) rm -f $F/out/checks.txt; echo "CHECK FAILED: x" > $F/out/controls-checks.txt; exit 1 ;;  # measure.sh stops before analyze
          tryout-stop) rm -f $F/out/checks.txt $F/out/table.md; echo "tryout: the run stops: x" > $F/out/tryout-stopped.txt; exit 1 ;;  # stops before the controls
          *) echo "check ok: x" > $F/out/checks.txt ;;
        esac
        exit "${STUB_STATUS:-0}" ;;
      *compare.js*) echo compared >> $F/compare; echo "$*" > $F/compare-args ;;
      *"date +%z"*)  # the guest's UTC offset and zone: the host's zone (STUB_ZONE) unless STUB_GUEST_ZONE names another;
        # STUB_GUEST_TZ=fail: the read fails
        [ "${STUB_GUEST_TZ:-}" != fail ] || exit 1
        echo +0100; echo "${STUB_GUEST_ZONE:-${STUB_ZONE:-Sim_Area/Sim_City}}" ;;
      *'find "$HOME/bd/site"'*) cat > $F/sync.tar ;;
      *'"$HOME/bd/first"'*) cat > $F/first.tar ;;
      *) [ -t 0 ] || cat > /dev/null ;;
    esac ;;
esac
EOF
cat > "$W/bin/pmset" <<'EOF'
#!/usr/bin/env bash
case "$*" in
  "-g batt") printf "Now drawing from '%s'\n -InternalBattery-0 (id=4653155)\t%s; charging; present: true\n" "${STUB_SOURCE:-AC Power}" "${STUB_PCT:-90%}" ;;
  "-g log") [ "${STUB_SLEPT:-0}" = 1 ] && [ -f $STUB/measure-time ] && echo "$(cat $STUB/measure-time) +0100 Sleep               	Entering Sleep state due to 'Idle Sleep'" ; true ;;
esac
EOF
# id -un and scutil --get LocalHostName, for run.sh's leak check: a user and a host name the stand-in outputs can hold
# (and readlink, below, a time zone); STUB_NONAME makes the host name unreadable. Any other call: the real command.
cat > "$W/bin/id" <<'EOF'
#!/usr/bin/env bash
if [ "$*" = -un ]; then echo simuser; else exec /usr/bin/id "$@"; fi
EOF
cat > "$W/bin/scutil" <<'EOF'
#!/usr/bin/env bash
[ "$*" = "--get LocalHostName" ] || exec /usr/sbin/scutil "$@"
if [ -n "${STUB_NONAME:-}" ]; then echo "LocalHostName: not set" >&2; exit 1; fi
echo sim-host
EOF
# readlink /etc/localtime, the host's time zone for the leak check and the zone comparison: Sim_Area/Sim_City, or
# STUB_ZONE's zone; STUB_ZONE=none makes it unreadable. Any other call: the real command.
cat > "$W/bin/readlink" <<'EOF'
#!/usr/bin/env bash
[ "$*" = /etc/localtime ] || exec /usr/bin/readlink "$@"
[ "${STUB_ZONE:-}" != none ] || exit 1
echo "/var/db/timezone/zoneinfo/${STUB_ZONE:-Sim_Area/Sim_City}"
EOF
cat > "$W/bin/caffeinate" <<'EOF'
#!/usr/bin/env bash
echo "$3" > $STUB/runsh-pid
EOF
chmod +x "$W/bin/"*
# a stand-in mv, put first on the path by the scenarios that need it: fails the acceptance's step STUB_MV_FAIL (journal:
# the journal renamed from its temporary name; 2: the destination moved to .replaced; 3: .staging moved to the
# destination) and moves everything else
mkdir -p "$W/mvfail"
cat > "$W/mvfail/mv" <<'EOF'
#!/usr/bin/env bash
if { [ "$STUB_MV_FAIL" = journal ] && [[ "$1" == */.accepting.tmp ]]; } || { [ "$STUB_MV_FAIL" = 2 ] && [[ "$2" == */.replaced ]]; } ||
   { [ "$STUB_MV_FAIL" = 3 ] && [[ "$1" == */.staging ]] && [[ "$2" != */.rejected/* ]]; }; then
  echo "mv: stand-in failure" >&2; exit 1
fi
exec /bin/mv "$@"
EOF
chmod +x "$W/mvfail/mv"

fails=0
name=no-early-exit-pipes; if python3 -I "$SLICE/test/pipe_guard.py" >"$W/$name.out" 2>&1; then tail -1 "$W/$name.out"; else echo "FAILED: $name"; cat "$W/$name.out"; fails=$((fails+1)); fi
# case <name> <expected exit> <setup function> <run.sh arg> [VAR=value ...]; then checks given as further commands
setup_repo() { # a committed copy of the slice in $H and of ../lib beside it (the guest-quiet helper), in the repository
  # $R; its guest (units not masked) in $F/guest
  R=$W/$1; H=$R/browser-determinism; mkdir -p "$H"; cp -R "$SLICE/run.sh" "$SLICE/site" "$SLICE/harness" "$SLICE/test" "$SLICE/vm" "$H/"
  cp -R "$SLICE/../lib" "$R/lib"
  F=$W/$1.stub; mkdir -p "$F"; echo Stopped > "$F/state"
  MF_GUEST_QUIET_ROOT=$F/guest python3 -I "$R/lib/guest-quiet-standins/standin.py" make-guest
  (cd "$R" && git init -q && git add -A && git -c user.name=t -c user.email=t@t commit -qm x)
}
run() { # name expected-exit arg env...
  local name=$1 want=$2 arg=$3; shift 3
  (cd "$H" || exit 1; env PATH="$W/bin:$PATH" STUB="$F" STUB_HERE="$H" "$@" bash ./run.sh $arg < /dev/null) > "$W/$name.out" 2>&1
  # stdin closed: the stand-in limactl shell reads its stdin to the end, as the real one does, and an inherited open
  # stdin (a background shell's) would never end
  got=$?
  if [ "$got" = "$want" ]; then echo "ok: $name exit $got"; else echo "FAILED: $name exit $got, wanted $want"; tail -5 "$W/$name.out"; fails=$((fails+1)); fi
}
expect() { if eval "$1"; then :; else echo "  FAILED: $name: $1"; fails=$((fails+1)); fi; }
old_results() { mkdir -p "$H/results/har"; echo old > "$H/results/table.md"; echo '[]' > "$H/results/summary.json"; echo '{}' > "$H/results/har/recordings.json"; echo '{}' > "$H/results/har-hash.json"; echo '{}' > "$H/results/tryout.json"; }
rejected() { ls "$H/.rejected" 2>/dev/null | sed 's/^[0-9]*-[0-9]*-//' | paste -sd' ' -; }
vm_started() { grep -q '^limactl start' "$F/calls" 2>/dev/null; }
clean() { [ ! -e "$H/.staging" ] && [ ! -e "$H/.replaced" ] && [ ! -e "$H/.accepting" ]; }

name=quick-accepted; setup_repo $name; run $name 0 --quick
expect '[ "$(cat $H/.quick-results/table.md)" = new ] && clean && [ "$(cat $F/state)" = Stopped ] && grep -q "^commit: " $H/.quick-results/source.txt'
expect '! grep -q "id=" $H/.quick-results/host-power.txt && grep -q "AC Power" $H/.quick-results/host-power.txt && grep -q "^[0-9:]* running: " $H/.quick-results/host-power.txt'
name=full-accepted-replaces; setup_repo $name; old_results; run $name 0 ""
expect '[ "$(cat $H/results/table.md)" = new ] && clean && grep -q "uncommitted changes in site harness test vm run.sh ../lib/guest-quiet.sh ../lib/guest-quiet.py: none" $H/results/source.txt && grep -q "^guest-quiet helper (.*): SHA-256 [0-9a-f]\{64\}, SHA-256 [0-9a-f]\{64\}$" $H/results/source.txt'
name='step-failed'; setup_repo $name; old_results; run $name 3 "" STUB_STATUS=1
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = step-failed ] && clean && [ "$(cat $F/state)" = Stopped ]'
name=checks-failed; setup_repo $name; old_results; run $name 3 "" STUB_CHECKS=fail
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = checks-failed ]'
name=tryout-stopped; setup_repo $name; old_results; run $name 3 "" STUB_CHECKS=tryout-stop
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = tryout-stopped ]'
name=controls-checks-failed; setup_repo $name; old_results; run $name 3 "" STUB_CHECKS=controls-fail
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = checks-failed ]'
name=host-slept; setup_repo $name; old_results; run $name 3 "" STUB_SLEPT=1
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = host-slept ]'
name=not-alone-at-start; setup_repo $name; old_results; touch $F/others; run $name 5 ""
expect '[ "$(cat $H/results/table.md)" = old ] && ! vm_started && clean && [ ! -e $H/.rejected ]'
name=quick-not-refused-when-others-run; setup_repo $name; touch $F/others; run $name 0 --quick
name=not-alone-at-end; setup_repo $name; old_results; run $name 3 "" STUB_DURING=others
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = not-alone ]'
# another machine Running in a middle sample only, gone again before the end listing
name=not-alone-in-a-sample; setup_repo $name; old_results; run $name 3 "" STUB_DURING=others-briefly BD_TEST_SAMPLE_S=1
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = not-alone ] && [ ! -e $F/others ]'
expect 'p=$(ls -d $H/.rejected/*)/host-power.txt; grep -q "^[0-9:]* running: .*mf-other" $p && ! grep -q mf-other <<<"$(sed -n "/^machines at end/,/^machines running/p" $p)"'
# the test-only interval with a real limactl: refused before anything is touched
name=test-variable-refused-with-real-limactl; setup_repo $name; old_results; run $name 2 --quick STUB_REAL_VERSION=1 BD_TEST_SAMPLE_S=1
expect '! vm_started && [ ! -e $H/.staging ] && [ ! -e $H/.quick-results ] && grep -q "BD_TEST_SAMPLE_S is set but limactl is not the stand-in" $W/$name.out'
name=replacement-during-run; setup_repo $name; old_results; run $name 3 "" STUB_DURING=replaced
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = replacement-in-progress ] && [ -e $H/.replaced ]'
name=interrupted; setup_repo $name; old_results; run $name 143 "" STUB_DURING=term
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = interrupted ] && clean && [ "$(cat $F/state)" = Stopped ]'
# signals sent to run.sh alone, from outside, during a measure step of 20 s. run.sh is started by its full path, so
# any process of it (the sampler is a subshell of run.sh) is found by that path.
# INT and HUP are set back to their default first: a command started with & by a shell without job control has INT
# ignored, a test run under nohup has HUP ignored, and bash cannot trap a signal that was ignored when it started.
start_bg() { # env...
  (cd "$H" || exit 1; exec perl -e '$SIG{INT} = "DEFAULT"; $SIG{HUP} = "DEFAULT"; exec @ARGV' env PATH="$W/bin:$PATH" STUB="$F" STUB_HERE="$H" "$@" bash "$H/run.sh" < /dev/null) > "$W/$name.out" 2>&1 &
  BG=$!; for i in $(seq 100); do [ -s "$F/measure-pid" ] && [ -s "$F/runsh-pid" ] && return; sleep 0.1; done
  echo "  FAILED: $name: the measure step did not start"; fails=$((fails+1))
}
# a machine Running at the start is left Running: at a normal end, and after TERM
name=running-at-start-left-running; setup_repo $name; echo Running > $F/state; run $name 0 --quick
expect '[ "$(cat $F/state)" = Running ] && ! grep -q "^limactl stop" $F/calls && ! vm_started && clean'
# KILL cannot be trapped: the sampler (at the default 30 s sampling interval too) and the measure step end themselves
# once run.sh is gone
name=killed-nothing-survives; setup_repo $name; old_results; start_bg STUB_DURING=long
kill -KILL "$(cat $F/runsh-pid)"; sleep 3
expect '! pgrep -f "$H/run.sh" >/dev/null && ! kill -0 "$(cat $F/measure-pid)" 2>/dev/null'
pkill -f "$H/run.sh"; kill "$(cat $F/measure-pid)" 2>/dev/null; wait $BG 2>/dev/null
# the next call after that KILL refuses (.staging is left) and says the earlier run did not end, that it started the
# machine, that the machine is Running now, and how to stop it
name=after-kill-refusal-names-machine; [ "$(cat $F/state)" = Running ] || { echo "FAILED: $name: the killed run did not leave the machine Running"; fails=$((fails+1)); }
rm -f $F/calls; run $name 6 ""
expect 'grep -q "did not end" $W/$name.out && grep -q "it started the machine mf-browser-determinism" $W/$name.out && grep -q "mf-browser-determinism is Running now" $W/$name.out && grep -q "limactl stop mf-browser-determinism" $W/$name.out && ! vm_started'
# TERM is acted on at once: run.sh exits 143 within seconds, the measure step and the sampler are ended, the machine it
# started is stopped, and the output is kept as interrupted with the destination unchanged
# waitfor pid seconds: true once pid has ended, waiting at most that long
waitfor() { local i=0; while kill -0 $1 2>/dev/null && [ $i -lt $2 ]; do sleep 1; i=$((i + 1)); done; ! kill -0 $1 2>/dev/null; }
# (INT and HUP the same, with exits 130 and 129; with the machine Running at the start, it is left Running)
signal_case() { # signal expected-exit machine-state-at-start
  setup_repo $name; old_results; echo "$3" > $F/state; start_bg STUB_DURING=long
  t0=$(date +%s); kill -$1 "$(cat $F/runsh-pid)"; wait $BG; got=$?; took=$(( $(date +%s) - t0 ))
  if [ "$got" = $2 ] && [ "$took" -lt 10 ]; then echo "ok: $name exit $got after ${took}s"; else echo "FAILED: $name exit $got after ${took}s, wanted $2 within 10 s"; fails=$((fails+1)); fi
  expect '! kill -0 "$(cat $F/measure-pid)" 2>/dev/null && ! pgrep -f "$H/run.sh" >/dev/null'
  expect '[ "$(cat $H/results/table.md)" = old ] && [ ! -e $H/results/repeat ] && [ "$(rejected)" = interrupted ] && clean'
  pkill -f "$H/run.sh"; kill "$(cat $F/measure-pid)" 2>/dev/null
}
name=term-acted-on-at-once; signal_case TERM 143 Stopped; expect '[ "$(cat $F/state)" = Stopped ]'
name=int-acted-on-at-once; signal_case INT 130 Stopped; expect '[ "$(cat $F/state)" = Stopped ]'
name=hup-acted-on-at-once; signal_case HUP 129 Stopped; expect '[ "$(cat $F/state)" = Stopped ]'
name=term-machine-running-at-start-left-running; signal_case TERM 143 Running; expect '[ "$(cat $F/state)" = Running ] && ! grep -q "^limactl stop" $F/calls'
# a measure step whose group was stopped (STOP) is still ended by TERM: cleanup continues the group after the TERM
name=term-ends-a-stopped-step; setup_repo $name; old_results; start_bg STUB_DURING=long
kill -STOP -- "-$(ps -o pgid= -p "$(cat $F/measure-pid)" | tr -d ' ')"; kill -TERM "$(cat $F/runsh-pid)"
if waitfor $BG 10; then wait $BG; got=$?; [ "$got" = 143 ] && echo "ok: $name exit 143" || { echo "FAILED: $name exit $got, wanted 143"; fails=$((fails+1)); }
else echo "FAILED: $name still running 10 s after TERM"; fails=$((fails+1)); fi
expect '! kill -0 "$(cat $F/measure-pid)" 2>/dev/null && ! pgrep -f "$H/run.sh" >/dev/null && [ "$(cat $F/state)" = Stopped ] && [ "$(rejected)" = interrupted ]'
pkill -CONT -f "$W/"; pkill -f "$H/run.sh"; kill "$(cat $F/measure-pid)" 2>/dev/null
# a run started in a terminal with tostop set (a write to the terminal from a background process group stops that
# group): the measure step, which runs in a group of its own and writes to the terminal through tee, is not stopped, so
# the run ends normally; and INT ends a run there at once. script gives the run a terminal of its own.
pty_run() { # stty-setting env...
  local setting=$1; shift
  (cd "$H" || exit 1; exec perl -e '$SIG{INT} = "DEFAULT"; exec @ARGV' script -q /dev/null /bin/bash -c "stty $setting; exec env PATH='$W/bin:$PATH' STUB='$F' STUB_HERE='$H' $* /bin/bash '$H/run.sh' --quick") < /dev/null > "$W/$name.out" 2>&1 &
  BG=$!
}
name=tostop-terminal-run-ends; setup_repo $name; pty_run tostop
if waitfor $BG 20; then echo "ok: $name ended"; else echo "FAILED: $name still running after 20 s"; fails=$((fails+1)); fi
expect '[ "$(cat $H/.quick-results/table.md 2>/dev/null)" = new ] && clean && [ "$(cat $F/state)" = Stopped ] && grep -q "measure step output" $W/$name.out'
pkill -f "$H/run.sh"; pkill -f "$W/bin/"; wait $BG 2>/dev/null
name=tostop-terminal-int-ends; setup_repo $name; pty_run tostop STUB_DURING=long
for i in $(seq 100); do [ -s "$F/measure-pid" ] && [ -s "$F/runsh-pid" ] && break; sleep 0.1; done
# Ctrl-C: INT to the terminal's foreground group, which is run.sh's (the measure step's group is another)
kill -INT -- "-$(ps -o pgid= -p "$(cat $F/runsh-pid)" | tr -d ' ')"
if waitfor $BG 10; then echo "ok: $name ended after INT"; else echo "FAILED: $name still running 10 s after INT"; fails=$((fails+1)); fi
expect '! pgrep -f "$H/run.sh" >/dev/null && ! kill -0 "$(cat $F/measure-pid)" 2>/dev/null && [ "$(cat $F/state)" = Stopped ] && [ "$(rejected)" = interrupted ] && clean'
pkill -f "$H/run.sh"; pkill -f "$W/bin/"; kill "$(cat $F/measure-pid)" 2>/dev/null; wait $BG 2>/dev/null
name=leftover-staging; setup_repo $name; old_results; mkdir $H/.staging; run $name 6 ""
expect '[ -e $H/.staging ] && [ "$(cat $H/results/table.md)" = old ] && ! vm_started && grep -q "did not end" $W/$name.out && grep -q "did not start the machine" $W/$name.out && grep -q "mf-browser-determinism is Stopped now" $W/$name.out'
name=leftover-replaced; setup_repo $name; old_results; mkdir $H/.replaced; run $name 6 ""
expect '[ -e $H/.replaced ] && [ "$(cat $H/results/table.md)" = old ] && ! vm_started && grep -q "no acceptance in progress" $W/$name.out'
# acceptance interrupted at each step: journal written / old results moved aside / new results moved in / .replaced deleted
for step in 1 2 3 4; do
  name=recover-after-step-$step; setup_repo $name; old_results; mkdir $H/.staging; echo new > $H/.staging/table.md; echo results > $H/.accepting
  [ $step -ge 2 ] && mv $H/results $H/.replaced
  [ $step -ge 3 ] && mv $H/.staging $H/results
  [ $step -ge 4 ] && rm -rf $H/.replaced
  run $name 6 ""
  expect '[ "$(cat $H/results/table.md)" = new ] && clean && ! vm_started'
done
name=recover-repeat; setup_repo $name; old_results; mkdir $H/.staging; echo rep > $H/.staging/table.md; echo results/repeat > $H/.accepting; run $name 6 ""
expect '[ "$(cat $H/results/repeat/table.md)" = rep ] && [ "$(cat $H/results/table.md)" = old ] && clean'
name=dirty-full-refused; setup_repo $name; echo "// x" >> $H/harness/lib.js; run $name 2 ""
expect '! vm_started && grep -q "needs committed sources" $W/$name.out'
name=dirty-quick-allowed; setup_repo $name; echo "// x" >> $H/harness/lib.js; run $name 0 --quick
expect 'grep -q "M browser-determinism/harness/lib.js" $H/.quick-results/source.txt'
# the guest-quiet helper runs in the guest in every run: a full run needs it committed too
name=dirty-guest-quiet-refused; setup_repo $name; echo "# x" >> $R/lib/guest-quiet.py; run $name 2 ""
expect '! vm_started && grep -q "needs committed sources" $W/$name.out && grep -q "M lib/guest-quiet.py" $W/$name.out'
# an output naming the host user, the host, its time zone or city, or a home directory is rejected, in a full and in a
# quick run; the run's messages name the file and the pattern's number, never the text matched
for n in 1 2 3 4 5 6 7; do
  name=leak-pattern-$n; setup_repo $name; old_results; run $name 3 "" STUB_LEAK=$n
  expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = leak ] && ! grep -qiE "simuser|sim-host|/Users/x|/home/x|sim.city|sim_area" $W/$name.out'
done
expect 'grep -q "^leak: versions.txt holds pattern 3$" $W/leak-pattern-3.out && grep -q "^leak: examples/a/dom.html holds pattern 4$" $W/leak-pattern-4.out'
# the zone name and its city both hit versions.txt: one line
expect '[ "$(grep -c "^leak: " $W/leak-pattern-5.out)" = 1 ] && grep -q "^leak: versions.txt holds pattern 5$" $W/leak-pattern-5.out && grep -q "^leak: examples.html holds pattern 5$" $W/leak-pattern-7.out'
# a text file that holds a NUL is still searched: grep -I would take it for binary and skip it
name=leak-in-a-file-with-a-nul; setup_repo $name; old_results; run $name 3 "" STUB_LEAK=9
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = leak ] && grep -q "^leak: runs.jsonl holds pattern 1$" $W/$name.out'
# the same after a byte that is not valid UTF-8, under a UTF-8 locale: a search by characters would find no match
name=leak-after-an-invalid-utf8-byte; setup_repo $name; old_results; run $name 3 "" STUB_LEAK=11 LC_ALL=en_US.UTF-8
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = leak ] && grep -q "^leak: runs.jsonl holds pattern 1$" $W/$name.out'
# a PNG image whose bytes spell a pattern is not searched: the screenshots' compressed pixels could by chance
name=png-image-not-searched; setup_repo $name; old_results; run $name 0 "" STUB_LEAK=10
expect '[ "$(cat $H/results/table.md)" = new ] && [ -e $H/results/examples/a/g1.png ]'
# versions.txt from the real vm/measure.sh in a VM whose zone is the host's (a fake zone with a place), and run.sh's
# line on the guest's zone: the UTC offset and "same", never the zone's name or its city, so the run is accepted
name=zone-offset-only; setup_repo $name; old_results; run $name 0 "" STUB_LEAK=8
expect '[ "$(cat $H/results/table.md)" = new ] && grep -q "^cpus: 4 " $H/results/versions.txt && ! grep -qiE "sim.area|sim.city" $H/results/versions.txt && grep -qx "guest UTC offset: +0100; guest time zone against the host.s: same (every browser context sets UTC)" $H/results/versions.txt'
# a guest in another zone: "different", and its name is not written either
name=zone-differs; setup_repo $name; old_results; run $name 0 "" STUB_LEAK=8 STUB_GUEST_ZONE=Fake_Land/Fake_Town
expect '[ "$(cat $H/results/table.md)" = new ] && ! grep -qiE "fake.land|fake.town" $H/results/versions.txt && grep -q "guest time zone against the host.s: different " $H/results/versions.txt'
# a guest zone that cannot be read: "not read", nothing else
name=zone-guest-not-read; setup_repo $name; old_results; run $name 0 "" STUB_GUEST_TZ=fail
expect 'grep -qx "guest UTC offset: not read; guest time zone against the host.s: not read (every browser context sets UTC)" $H/results/versions.txt'
name=zone-without-a-place; setup_repo $name; old_results; run $name 0 "" STUB_LEAK=8 STUB_ZONE=Etc/UTC
expect '[ "$(cat $H/results/table.md)" = new ] && grep -q "^cpus: 4 " $H/results/versions.txt && grep -q "against the host.s: same " $H/results/versions.txt'
name=zone-unreadable; setup_repo $name; old_results; run $name 3 "" STUB_ZONE=none
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = leak-check-failed ] && grep -q "pattern 5 could not be read" $W/$name.out'
name=leak-in-a-quick-run; setup_repo $name; run $name 3 --quick STUB_LEAK=2
expect '[ ! -e $H/.quick-results ] && [ "$(rejected)" = leak ] && grep -q "^leak: versions.txt holds pattern 2$" $W/$name.out'
# a pattern that cannot be read: the check did not run, and the run is rejected
name=leak-check-failed; setup_repo $name; old_results; run $name 3 "" STUB_NONAME=1
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = leak-check-failed ] && grep -q "pattern 2 could not be read" $W/$name.out'
name=low-battery; setup_repo $name; run $name 4 --quick STUB_SOURCE="Battery Power" STUB_PCT=40%
expect '! vm_started'
name=full-on-battery; setup_repo $name; run $name 4 "" STUB_SOURCE="Battery Power" STUB_PCT=90%
name=repeat-needs-first; setup_repo $name; run $name 2 --repeat
name=repeat-other-sources; setup_repo $name; old_results; echo "sources hash (x): abc" > $H/results/source.txt; run $name 2 --repeat
expect 'grep -q "sources differ" $W/$name.out && ! vm_started'
name=repeat-accepted; setup_repo $name; run full-first 0 ""; rm -f $F/calls; run $name 0 --repeat
expect '[ "$(cat $H/results/repeat/table.md)" = new ] && [ -f $H/results/summary.json ] && [ -f $H/results/source.txt ] && [ "$(cat $F/compare)" = compared ] && clean'
expect 'l=$(tar -tf $F/first.tar); grep -q "har/recordings.json" <<<"$l" && grep -qx "har-hash.json" <<<"$l" && grep -qx "tryout.json" <<<"$l" && grep -q "measure.sh full first/har" $F/calls'
expect 'grep -q -- "compare.js --first first --repeat res/full --out res/full/comparison.md" $F/compare-args'
name=full-replaces-repeat; run $name 0 ""
expect '[ ! -e $H/results/repeat ] && [ "$(cat $H/results/table.md)" = new ]'
# a listing of the machines that fails is a failed sample: a full run refuses at its start and is rejected after one
name=list-fails-at-start; setup_repo $name; old_results; touch $F/listfail; run $name 5 ""
expect '! vm_started && grep -q "could not list the machines" $W/$name.out'
name=list-fails-in-a-sample; setup_repo $name; old_results; run $name 3 "" STUB_DURING=list-fails-briefly BD_TEST_SAMPLE_S=1
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = sample-failed ] && grep -q "^[0-9:]* sample failed$" $H/.rejected/*/host-power.txt'
# only the listing at the end fails, every sample succeeded: still a failed sample
name=list-fails-at-end; setup_repo $name; old_results; run $name 3 "" STUB_DURING=list-fails-after
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = sample-failed ] && ! grep -q "sample failed" $H/.rejected/*/host-power.txt'
# the journal is written under a temporary name; a stale temporary journal never stops a run, a journal naming
# something other than a destination is refused with nothing moved
name=stale-journal-tmp; setup_repo $name; echo results > $H/.accepting.tmp; run $name 0 --quick
expect '[ ! -e $H/.accepting.tmp ] && [ "$(cat $H/.quick-results/table.md)" = new ] && clean'
name=journal-not-a-destination; setup_repo $name; old_results; mkdir $H/.staging; echo .. > $H/.accepting; run $name 6 ""
expect '[ -e $H/.staging ] && [ "$(cat $H/results/table.md)" = old ] && grep -q "not a destination" $W/$name.out && ! vm_started'
# a move of the acceptance that fails (2: old results aside, 3: new results in) stops it with nothing lost; the next
# start finishes it
for step in 2 3; do
  name=accept-move-fails-at-step-$step; setup_repo $name; old_results
  (cd "$H" || exit 1; env PATH="$W/mvfail:$W/bin:$PATH" STUB="$F" STUB_HERE="$H" STUB_MV_FAIL=$step bash ./run.sh < /dev/null) > "$W/$name.out" 2>&1; got=$?
  if [ "$got" = 6 ]; then echo "ok: $name exit 6"; else echo "FAILED: $name exit $got, wanted 6"; tail -5 "$W/$name.out"; fails=$((fails+1)); fi
  expect 'grep -q "the acceptance did not finish; nothing was deleted" $W/$name.out && [ "$(cat $H/.staging/table.md)" = new ] && [ "$(cat $H/results/table.md $H/.replaced/table.md 2>/dev/null)" = old ] && [ -e $H/.accepting ]'
  rm -f $F/calls; run $name-then-recovered 6 ""
  expect '[ "$(cat $H/results/table.md)" = new ] && clean && ! vm_started'
done
# the journal cannot be renamed into place: the acceptance never began, the destination is unchanged, the output is
# kept as rejected, and no journal is left for the next start to act on
name=journal-write-fails; setup_repo $name; old_results
(cd "$H" || exit 1; env PATH="$W/mvfail:$W/bin:$PATH" STUB="$F" STUB_HERE="$H" STUB_MV_FAIL=journal bash ./run.sh < /dev/null) > "$W/$name.out" 2>&1; got=$?
if [ "$got" = 6 ]; then echo "ok: $name exit 6"; else echo "FAILED: $name exit $got, wanted 6"; tail -5 "$W/$name.out"; fails=$((fails+1)); fi
expect '[ "$(cat $H/results/table.md)" = old ] && clean && [ ! -e $H/.accepting.tmp ] && [ "$(rejected)" = journal-failed ] && grep -q "RUN NOT ACCEPTED (journal-failed)" $W/$name.out && ! grep -q "run again to finish" $W/$name.out'
name=all-four-present; setup_repo $name; old_results; mkdir $H/.staging $H/.replaced; echo results > $H/.accepting; run $name 6 ""
expect '[ -e $H/.staging ] && [ -e $H/.replaced ] && [ -e $H/.accepting ] && [ "$(cat $H/results/table.md)" = old ] && grep -q "all exist; sort them out by hand" $W/$name.out && ! vm_started'
# a full run has fixed numbers: measure.sh refuses RUNS, MODES and CONC before it touches anything
for v in RUNS MODES CONC; do
  name=measure-full-refuses-$v; (env HOME=$W/no-home $v=3 bash "$SLICE/vm/measure.sh" full) > "$W/$name.out" 2>&1; got=$?
  if [ "$got" = 2 ] && grep -q "a full run takes no $v" "$W/$name.out"; then echo "ok: $name exit 2"; else echo "FAILED: $name exit $got, wanted 2"; fails=$((fails+1)); fi
done
# sources: a file git ignores is neither hashed nor sent, so it does not block a repeat; a committed change to run.sh does
name=repeat-ignores-ignored-file; setup_repo $name; run full-first-$name 0 ""; echo x > $H/harness/scratch.tmp; echo browser-determinism/harness/scratch.tmp >> $R/.git/info/exclude; rm -f $F/sync.tar; run $name 0 --repeat
expect '[ "$(cat $H/results/repeat/table.md)" = new ] && l=$(tar -tf $F/sync.tar) && grep -q "harness/lib.js" <<<"$l" && ! grep -q scratch.tmp <<<"$l"'
name=repeat-run-sh-changed; setup_repo $name; run full-first-$name 0 ""; echo "# x" >> $H/run.sh; (cd $H && git -c user.name=t -c user.email=t@t commit -qam y); rm -f $F/calls; run $name 2 --repeat
expect 'grep -q "sources differ" $W/$name.out && ! vm_started'
name=repeat-needs-recordings; setup_repo $name; old_results; rm -rf $H/results/har; run $name 2 --repeat
expect 'grep -q "replays the recordings of the full run" $W/$name.out && ! vm_started'
name=repeat-needs-har-hash; setup_repo $name; old_results; rm $H/results/har-hash.json; run $name 2 --repeat
expect 'grep -q "results/har-hash.json is missing" $W/$name.out && ! vm_started'
name=repeat-needs-tryout; setup_repo $name; old_results; rm $H/results/tryout.json; run $name 2 --repeat
expect 'grep -q "results/tryout.json is missing" $W/$name.out && ! vm_started'
# measure.sh with an earlier run's recordings checks them against that run's har-hash.json before anything else: a
# changed or a missing recording exits 2 with nothing deleted, started or created; the same recordings pass the check
# (and, on this host, stop at the guard that keeps the rest of the script inside the VM)
M=$W/measure-home; mkdir -p "$M/bd/first/har/app" "$M/bd/res"; cp -R "$SLICE/harness" "$M/bd/"; echo keep > "$M/bd/res/marker"
printf '%s\n' "const Module = require('module'), load = Module._load;" "Module._load = function (req, ...a) { return req === 'playwright' ? { chromium: {} } : load.call(this, req, ...a); };" > "$W/pw-stub.js"
echo '{"visits":1,"pages":{"app":{"orders":[{"rec":"r1"},{"rec":"r2"}]}}}' > "$M/bd/first/har/recordings.json"; echo one > "$M/bd/first/har/app/r1.har"; echo two > "$M/bd/first/har/app/r2.har"
(cd "$M/bd" && NODE_OPTIONS="--require $W/pw-stub.js" node harness/recordings.js --hash first/har > first/har-hash.json)
measure_from() { (env HOME="$M" NODE_OPTIONS="--require $W/pw-stub.js" bash "$SLICE/vm/measure.sh" full first/har) > "$W/$name.out" 2>&1; }
for change in changed missing; do
  name=measure-refuses-$change-recording
  if [ $change = changed ]; then echo TWO > "$M/bd/first/har/app/r2.har"; else rm "$M/bd/first/har/app/r2.har"; fi
  measure_from; got=$?
  if [ "$got" = 2 ]; then echo "ok: $name exit 2"; else echo "FAILED: $name exit $got, wanted 2"; tail -3 "$W/$name.out"; fails=$((fails+1)); fi
  expect 'grep -q "not the ones the earlier run recorded; nothing was run" $W/$name.out && grep -q "app/r2.har" $W/$name.out && [ "$(cat $M/bd/res/marker)" = keep ] && [ ! -e $M/bd/out ]'
  echo two > "$M/bd/first/har/app/r2.har"
done
name=measure-accepts-same-recordings; measure_from; got=$?
if [ "$got" = 2 ] && grep -q "recordings: the first run's" "$W/$name.out" && grep -q "runs inside the VM" "$W/$name.out"; then echo "ok: $name"; else echo "FAILED: $name exit $got"; tail -3 "$W/$name.out"; fails=$((fails+1)); fi
expect '[ "$(cat $M/bd/res/marker)" = keep ]'
# guest-quiet (../lib/guest-quiet.sh), against the guest stand-ins of ../lib/guest-quiet-standins in $F/guest. An
# unchanged guest: its units masked before provisioning, its state taken before vm/measure.sh and compared after it, the
# verdict in host-power.txt. line_of PATTERN: the first line of the stand-in limactl's calls that holds it.
line_of() { awk -v p="$1" 'index($0, p) { print NR; exit }' $F/calls; }
name=guest-quiet-masked-then-compared; setup_repo $name; old_results; run $name 0 ""
expect 'grep -q "^systemctl mask apt-daily.timer apt-daily-upgrade.timer unattended-upgrades.service$" $F/guest/standin/calls && grep -q "^guest package state from the measurement.s start to its end (.*): unchanged$" $H/results/host-power.txt'
expect 'q=$(line_of " - quiet") p=$(line_of provision.sh) s=$(line_of " - start ") m=$(line_of measure.sh) e=$(line_of " - end ") && [ "$q" -lt "$p" ] && [ "$p" -lt "$s" ] && [ "$s" -lt "$m" ] && [ "$m" -lt "$e" ]'
# a repeat: the state is taken before the first run's recordings are copied in, and compared after the measure step
name=guest-quiet-repeat; setup_repo $name; run full-first-$name 0 ""; rm -f $F/calls; run $name 0 --repeat
expect 's=$(line_of " - start ") c=$(line_of "\"\$HOME/bd/first\"") m=$(line_of measure.sh) e=$(line_of " - end ") && [ "$s" -lt "$c" ] && [ "$c" -lt "$m" ] && [ "$m" -lt "$e" ] && grep -q ": unchanged$" $H/results/repeat/host-power.txt'
# the guest's packages change under the measurement: a full run is rejected, the reason printed and recorded
name=guest-changed-full; setup_repo $name; old_results; run $name 3 "" STUB_DURING=gq-dpkg
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = guest-changed ] && grep -qx packages_changed $W/$name.out && grep -q "^guest package state .*: changed or not read: packages_changed$" $H/.rejected/*/host-power.txt'
# an unattended upgrade under a quick run: rejected too
name=guest-changed-quick; setup_repo $name; run $name 3 --quick STUB_DURING=gq-unattended
expect '[ ! -e $H/.quick-results ] && [ "$(rejected)" = guest-changed ] && grep -qx "apt_log_changed /var/log/unattended-upgrades/unattended-upgrades.log" $W/$name.out'
# an apt job that ran under a repeat (the kind of change that voided the first repeat): the repeat is rejected
name=guest-changed-repeat; setup_repo $name; run full-first-$name 0 ""; run $name 3 --repeat STUB_DURING=gq-invocation
expect '[ ! -e $H/results/repeat ] && [ "$(rejected)" = guest-changed ] && grep -q "^apt_job_ran " $W/$name.out'
# the units cannot be masked: the guest is neither provisioned nor measured, and the run is rejected as not quiet (and
# copy-failed, as after any step that fails before vm/measure.sh: there is no output in the VM to copy)
name=guest-not-quiet; setup_repo $name; old_results; run $name 3 "" GQ_STANDIN_MASK_FAILS=1
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = guest-not-quiet+copy-failed ] && [ -z "$(line_of measure.sh)" ] && [ -z "$(line_of provision.sh)" ] && grep -qx "not_masked apt-daily.timer" $W/$name.out && grep -q "not compared, the measurement did not start" $H/.rejected/*/host-power.txt'
echo "failures: $fails"; exit $((fails > 0))
