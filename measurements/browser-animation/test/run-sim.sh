#!/usr/bin/env bash
# Usage (on the host, by hand, from a clean checkout; needs bash and git, not the machine): test/run-sim.sh
# Proves run.sh's acceptance, rejection, refusal and recovery by running the real run.sh on committed copies of the
# slice and of ../lib in a temporary directory, with stand-ins for limactl, pmset, caffeinate, for the ps, lsof
# and footprint that the census of the host's virtual machines reads and its clock (perl), and for the id, scutil and readlink of the leak check: an accepted run replaces its
# destination; a rejected, refused or interrupted run leaves it unchanged; accepted results are never deleted before
# their replacement is in place, whichever acceptance step was interrupted or failed; the sources hash covers what is
# sent and run.sh, and a file git ignores is not sent; there is no repeat mode; TERM, INT and HUP end a run at once,
# leaving no process of it (a census sample in progress included), and a machine Running at the start is left Running; a run in a terminal with tostop set (under script) is not stopped
# by its own output; after a KILL the next call says whether the killed run started the machine and whether it is
# Running; the census rejects a full run on a new virtual machine, on other machines over its CPU limit, on a failed
# census sample or on samples further apart than allowed (not counting the machine's start), refuses one whose first
# census sample fails, and only records in a quick run; a full run whose sampler died is rejected; an output that names
# the host user, the host, or the host's time zone or its city, or holds a home path, is rejected, in a text file that
# holds a NUL or after a byte that is not valid UTF-8 too, as is a run whose leak check could not run, and neither the
# UTC a run writes nor a PNG image's bytes are taken for a leak; the guest's automatic package units are masked before
# provisioning and its package state compared from before the measure step to after it (guest stand-ins of
# ../lib/guest-quiet-standins), a changed guest rejecting a full and a quick run and a guest that cannot be masked
# not being measured. Exits 1 if any scenario fails.
unset BA_TEST_SAMPLE_S
SLICE=$(cd "$(dirname "$0")/.." && pwd); W=$(mktemp -d "${TMPDIR:-/tmp}/run-sim.XXXXXX")
LIMIT=$(bash "$SLICE/../lib/vm-census.sh" limit)
# nothing started here outlives the test, whatever a scenario left running
trap 'pkill -f "$W/" 2>/dev/null; rm -rf "$W"' EXIT
mkdir -p "$W/bin"
cat > "$W/bin/limactl" <<'EOF'
#!/usr/bin/env bash
F=$STUB; echo "limactl $*" | cut -c1-160 >> $F/calls
case "$1" in
  --version) if [ -n "${STUB_REAL_VERSION:-}" ]; then echo "limactl version 2.0.0"; else echo "limactl stand-in for test/run-sim.sh"; fi ;;
  list)
    if [[ "$*" == *"{{.Dir}}"* ]]; then  # the census: the machine's state, and its directory where Lima keeps it
      L=${LIMA_HOME:-$HOME/.lima}
      echo "mf-browser-animation|$(cat $F/state)|$L/mf-browser-animation"; [ -e $F/others ] && echo "mf-other|Running|$L/mf-other"; exit 0
    fi
    if [ "$*" = list ]; then echo "NAME STATUS"; echo "mf-browser-animation $(cat $F/state)"; [ -e $F/others ] && echo "mf-other Running"; exit 0; fi
    case "$*" in
      *"{{.Name}} {{.Status}}"*) [ -e $F/listfail ] && { echo "list failed" >&2; exit 1; }; echo "mf-browser-animation $(cat $F/state)"; [ -e $F/others ] && echo "mf-other Running"; echo "mf-idle Stopped" ;;
      *"{{.Status}}"*) cat $F/state ;;
      *) echo "4 CPUs, 4294967296 bytes memory" ;;
    esac ;;
  start) [ -z "${STUB_LATE_START:-}" ] || echo 100 > $F/clock-ahead; echo Running > $F/state ;;  # STUB_LATE_START: the census clock is 100 s on after the start
  stop) echo Stopped > $F/state ;;
  shell)
    case "$*" in
      *" python3 -I -B - "*)  # guest-quiet's helper (../lib/guest-quiet.sh), run as root against the guest stand-ins
        a=("$@"); while [ "${a[0]}" != python3 ]; do a=("${a[@]:1}"); done
        MF_GUEST_QUIET_ROOT=$F/guest PATH="$STUB_HERE/../lib/guest-quiet-standins:$PATH" exec "${a[@]}" ;;
      *"-cf -"*) tar -C $F/out -cf - . ;;
      *measure.sh*)
        date '+%Y-%m-%d %H:%M:%S' > $F/measure-time; echo "$*" > $F/measure-cmd
        echo "measure step output"  # reaches the run's terminal through run.sh's tee
        case "${STUB_DURING:-}" in
          others) touch $F/others ;;
          others-briefly) touch $F/others; sleep 3; rm -f $F/others ;;
          list-fails-briefly) touch $F/listfail; sleep 3; rm -f $F/listfail ;;
          list-fails-after) touch $F/listfail ;;  # from here on: the end listing fails, no sample falls in the run
          vm-appears) echo "702 $(date +%s) $(perl -MTime::HiRes=time -e 'printf "%.3f", time') 0 102400" >> $F/vms ;;  # idle
          ps-fails-briefly) touch $F/psfail; sleep 3; rm -f $F/psfail ;;
          ps-dies-briefly) touch $F/psdie; sleep 3; rm -f $F/psdie ;;
          replaced) mkdir -p "$STUB_HERE/.replaced" ;;
          gq-*) MF_GUEST_QUIET_ROOT=$F/guest python3 -I "$STUB_HERE/../lib/guest-quiet-standins/standin.py" change "${STUB_DURING#gq-}" ;;  # the guest's packages change under the measurement
          term) kill -TERM "$(cat $F/runsh-pid)"; sleep 1 ;;
          long) echo $$ > $F/measure-pid; exec sleep 20 ;;  # a measure step that lasts, for signals sent from outside
          long-slow-census) touch $F/psslow; echo $$ > $F/measure-pid; exec sleep 20 ;;  # the same, census samples of 3 s
          pause) sleep 5 ;;  # a measure step of 5 s, in which the sampler takes more than one sample
          sampler-dies) # KILL the sampler: the child of run.sh that leads a process group of its own, not this step's
            for i in $(seq 50); do [ -s $F/runsh-pid ] && break; sleep 0.1; done  # written by the stand-in caffeinate
            m=$(/bin/ps -o pgid= -p $$ | tr -d " ")
            for g in $(/bin/ps -A -o pid=,ppid=,pgid= | awk -v r="$(cat $F/runsh-pid)" -v m="$m" '$2 == r && $1 == $3 && $3 != m {print $3}'); do
              kill -KILL -- "-$g"; echo "$g" >> $F/sampler-killed
            done; sleep 1 ;;
        esac
        mkdir -p $F/out; echo new > $F/out/table.md; echo '{}' > $F/out/summary.json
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
            V=$F/vm-home; rm -rf $V; mkdir -p $V/ba/vm $V/ba/test; cp "$STUB_HERE/vm/measure.sh" $V/ba/vm/
            echo 'exit 0' > $V/ba/vm/server.sh; echo 'echo "failures: 0"' > $V/ba/test/offline.sh
            export STUB_VM_ZONE=${STUB_ZONE:-Sim_Area/Sim_City} PRETTY_NAME="Ubuntu 24.04.5 LTS"  # no /etc/os-release here
            uname() { case "$*" in -s) echo Linux ;; *) echo "Linux 6.8.0 aarch64" ;; esac; }
            node() { case "${1:-}" in -v) echo v22.11.0 ;; -p) echo stand-in ;; esac; }
            pkill() { :; }; nproc() { echo 4; }; free() { echo "Mem: 3904 1 1"; }
            cat() { if [ "$*" = /etc/timezone ]; then echo "$STUB_VM_ZONE"; else command cat "$@"; fi; }
            readlink() { if [ "$*" = /etc/localtime ]; then echo "/usr/share/zoneinfo/$STUB_VM_ZONE"; else command readlink "$@"; fi; }
            timedatectl() { echo "$STUB_VM_ZONE"; }
            export -f uname node pkill nproc free cat readlink timedatectl
            a="$*"; read -r m h <<<"${a##*vm/measure.sh }"
            (cd $V/ba && HOME=$V bash vm/measure.sh "$m" "$h") > $F/vm-measure.out 2>&1
            command cat $V/ba/res/"$m"/versions.txt > $F/out/versions.txt ;;
          9) printf '{"error":"x\\u0000"}\0\n{"browser":"/x/SimUser.guest/pw"}\n' > $F/out/runs.jsonl ;;
          10) mkdir -p $F/out/examples/a; printf '\211PNG\r\n\032\n\0\0\0\rIHDR\0\0\3\40SimUser\0' > $F/out/examples/a/g1.png ;;
          11) printf '{"error":"caf\351"} {"browser":"/x/SimUser.guest/pw"}\n' > $F/out/runs.jsonl ;;
        esac
        case "${STUB_CHECKS:-ok}" in
          fail) echo "CHECK FAILED: x" > $F/out/checks.txt; exit 1 ;;
          tests-fail) rm -f $F/out/checks.txt $F/out/table.md; echo "failures: 1" > $F/out/tests.txt; exit 1 ;;  # stops before the series
          *) echo "check ok: x" > $F/out/checks.txt ;;
        esac
        exit "${STUB_STATUS:-0}" ;;
      *'tar -C "$HOME/ba" -xf -'*) cat > $F/sync.tar ;;
      *) [ -t 0 ] || cat > /dev/null ;;
    esac ;;
esac
EOF
cat > "$W/bin/pmset" <<'EOF'
#!/usr/bin/env bash
case "$*" in
  "-g batt") printf "Now drawing from '%s'\n -InternalBattery-0 (id=4653155)\t%s; charging; present: true\n" "${STUB_SOURCE:-AC Power}" "${STUB_PCT:-90%}" ;;
  # STUB_SLEPT: the number of Sleep entries logged at the time of the measure step
  "-g log") if [ "${STUB_SLEPT:-0}" -gt 0 ] && [ -f $STUB/measure-time ]; then
              t=$(cat $STUB/measure-time); for ((i = 0; i < STUB_SLEPT; i++)); do echo "$t +0100 Sleep               	Entering Sleep state due to 'Idle Sleep'"; done
            fi ;;
esac
EOF
# ps, for the census: launchd, the machine's VM process (pid 500) while it is Running, and the VMs of $STUB/vms
# ("pid start-epoch since-epoch cpu-rate footprint-kib", using rate cores of CPU since since-epoch), each with a resident
# memory of three times its footprint, as macOS counts a page once per mapping; fails when $STUB/psfail exists. Any
# other call: the real ps.
cat > "$W/bin/ps" <<'EOF'
#!/usr/bin/env bash
[ "$*" = "-A -o pid= -o lstart= -o time= -o rss= -o comm=" ] || exec /bin/ps "$@"
[ ! -e $STUB/psfail ] || { echo "ps: stand-in failure" >&2; exit 1; }
if [ -e $STUB/psdie ]; then  # kill the census helper itself (its outermost process), before it prints anything
  p=$PPID
  while pp=$(/bin/ps -o ppid= -p "$p" | tr -d ' ') && c=$(/bin/ps -o command= -p "$pp") && grep -q vm-census.sh <<<"$c"; do p=$pp; done
  kill -KILL "$p"; exit 1
fi
# STUB_LATE_AFTER_FIRST: the census clock is 100 s on after the first census sample taken while the machine runs, the
# sampler's first (the helper reads its clock before ps)
[ -z "${STUB_LATE_AFTER_FIRST:-}" ] || [ "$(cat $STUB/state)" != Running ] || echo 100 > $STUB/clock-ahead
if [ -e $STUB/psslow ]; then  # a census sample that takes 3 s: this process and its sleep are recorded in slow-pids
  sleep 3 & echo "$$ $!" >> $STUB/slow-pids; wait $!
fi
X=/System/Library/Frameworks/Virtualization.framework/Versions/A/XPCServices/com.apple.Virtualization.VirtualMachine.xpc/Contents/MacOS/com.apple.Virtualization.VirtualMachine
now=$(perl -MTime::HiRes=time -e 'printf "%.3f", time')
echo "    1 Mon Nov 23 09:00:00 2026      1:02.03   1024 /sbin/launchd"
{ [ "$(cat $STUB/state)" != Running ] || echo "500 1790000000 $now 2 4194304"; cat $STUB/vms 2>/dev/null; } |
while read -r pid start since rate kib; do
  printf '%5d %s %12s %6d %s\n' "$pid" "$(LC_ALL=C /bin/date -j -r "$start" '+%a %b %e %T %Y')" \
    "$(awk -v r="$rate" -v a="$since" -v b="$now" 'BEGIN { s = r * (b - a); printf "%d:%05.2f", int(s / 60), s - 60 * int(s / 60) }')" "$((kib * 3))" "$X"
done
EOF
# footprint -f bytes --noCategories -p P..., for the census: of the VMs the ps stand-in lists, a block for each one
# asked for, as footprint prints it, with its footprint in bytes (the machine's 4 GiB). Any other call fails, so no
# call reaches the host's footprint.
cat > "$W/bin/footprint" <<'EOF'
#!/usr/bin/env bash
[ "$1 $2 $3" = "-f bytes --noCategories" ] || { echo "footprint stand-in: unexpected $*" >&2; exit 2; }
shift 3; want=" "
while [ $# -ge 2 ] && [ "$1" = -p ]; do want+="$2 "; shift 2; done
[ $# = 0 ] || { echo "footprint stand-in: unexpected $*" >&2; exit 2; }
{ [ "$(cat $STUB/state)" != Running ] || echo "500 - - - 4194304"; cat $STUB/vms 2>/dev/null; } |
while read -r pid _ _ _ kib; do
  [[ $want != *" $pid "* ]] || printf 'com.apple.Virtualization.VirtualMachine [%s]: 64-bit    Footprint: %s B (16384 bytes per page)\n\nAuxiliary data:\n    phys_footprint: %s B\n\n' "$pid" "$((kib * 1024))" "$((kib * 1024))"
done
exit 0
EOF
# lsof -t FILE, for the census: the machine's VM process holds its disk while it is Running; like lsof, exit 1 when no
# process holds the file
cat > "$W/bin/lsof" <<'EOF'
#!/usr/bin/env bash
if [ "$*" = "-t ${LIMA_HOME:-$HOME/.lima}/mf-browser-animation/disk" ] && [ "$(cat $STUB/state)" = Running ]; then echo 500; exit 0; fi
exit 1
EOF
# id -un and scutil --get LocalHostName, for run.sh's leak check: a user and a host name the stand-in outputs can hold
# (and readlink, below, a time zone);
# STUB_NONAME makes the host name unreadable. Any other call: the real command.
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
# readlink /etc/localtime, for the leak check's time zone: Sim_Area/Sim_City, or STUB_ZONE's zone; STUB_ZONE=none
# makes it unreadable. Any other call: the real command.
cat > "$W/bin/readlink" <<'EOF'
#!/usr/bin/env bash
[ "$*" = /etc/localtime ] || exec /usr/bin/readlink "$@"
[ "${STUB_ZONE:-}" != none ] || exit 1
echo "/var/db/timezone/zoneinfo/${STUB_ZONE:-Sim_Area/Sim_City}"
EOF
# perl, for the census helper's clock (its one perl call): the real time, or that many seconds on once a scenario
# has written $STUB/clock-ahead, so a gap between census samples is made without waiting it out. Any other call: the
# real perl.
cat > "$W/bin/perl" <<'EOF'
#!/usr/bin/env bash
[[ $* == '-MTime::HiRes=time -e printf "%.3f\n", time' ]] || exec /usr/bin/perl "$@"
a=0; [ ! -e $STUB/clock-ahead ] || a=$(cat $STUB/clock-ahead)
exec /usr/bin/perl -MTime::HiRes=time -e 'printf "%.3f\n", time + $ARGV[0]' "$a"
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
# case <name> <expected exit> <setup function> <run.sh arg> [VAR=value ...]; then checks given as further commands
setup_repo() { # a committed copy of the slice in $H and of ../lib beside it, in the repository $R
  R=$W/$1; H=$R/browser-animation; mkdir -p "$H"; cp -R "$SLICE/run.sh" "$SLICE/site" "$SLICE/harness" "$SLICE/test" "$SLICE/vm" "$H/"
  cp -R "$SLICE/../lib" "$R/lib"
  F=$W/$1.stub; mkdir -p "$F"; echo Stopped > "$F/state"
  MF_GUEST_QUIET_ROOT=$F/guest python3 -I "$R/lib/guest-quiet-standins/standin.py" make-guest  # the guest, units not masked
  (cd "$R" && git init -q && git add -A && git -c user.name=t -c user.email=t@t commit -qm x)
}
# another virtual machine, started days ago, using a share of the census's CPU limit from now on
other_vm() { echo "701 1789000000 $(perl -MTime::HiRes=time -e 'printf "%.3f", time') $(awk -v f="$1" -v l="$LIMIT" 'BEGIN { printf "%.6f", f * l }') 307200" >> "$F/vms"; }
run() { # name expected-exit arg env...
  local name=$1 want=$2 arg=$3; shift 3
  (cd "$H" || exit; env PATH="$W/bin:$PATH" STUB="$F" STUB_HERE="$H" "$@" bash ./run.sh $arg < /dev/null) > "$W/$name.out" 2>&1
  # stdin closed: the stand-in limactl shell reads its stdin to the end, as the real one does, and an inherited open
  # stdin (a background shell's) would never end
  got=$?
  if [ "$got" = "$want" ]; then echo "ok: $name exit $got"; else echo "FAILED: $name exit $got, wanted $want"; tail -5 "$W/$name.out"; fails=$((fails+1)); fi
}
expect() { if eval "$1"; then :; else echo "  FAILED: $name: $1"; fails=$((fails+1)); fi; }
old_results() { mkdir -p "$H/results"; echo old > "$H/results/table.md"; echo '{}' > "$H/results/summary.json"; }
rejected() { ls "$H/.rejected" 2>/dev/null | sed 's/^[0-9]*-[0-9]*-//' | paste -sd' ' -; }
vm_started() { grep -q '^limactl start' "$F/calls" 2>/dev/null; }
clean() { [ ! -e "$H/.staging" ] && [ ! -e "$H/.replaced" ] && [ ! -e "$H/.accepting" ]; }

name=quick-accepted; setup_repo $name; run $name 0 --quick
expect '[ "$(cat $H/.quick-results/table.md)" = new ] && clean && [ "$(cat $F/state)" = Stopped ] && grep -q "^commit: " $H/.quick-results/source.txt'
# the measure step is given the sources hash that source.txt records, for summary.json
expect 'h=$(sed -n "s/^sources hash .*: \([0-9a-f]\{64\}\)$/\1/p" $H/.quick-results/source.txt) && [ -n "$h" ] && grep -q "vm/measure.sh quick $h\$" $F/measure-cmd'
expect '! grep -q "id=" $H/.quick-results/host-power.txt && grep -q "AC Power" $H/.quick-results/host-power.txt && grep -q "^[0-9:]* running: " $H/.quick-results/host-power.txt'
name=full-accepted-replaces; setup_repo $name; old_results; run $name 0 ""
expect '[ "$(cat $H/results/table.md)" = new ] && clean && grep -q "uncommitted changes in site harness test vm run.sh ../lib/vm-census.sh ../lib/guest-quiet.sh ../lib/guest-quiet.py: none" $H/results/source.txt && grep -q "^guest-quiet helper (.*): SHA-256 [0-9a-f]\{64\}, SHA-256 [0-9a-f]\{64\}$" $H/results/source.txt'
name="step-failed"; setup_repo $name; old_results; run $name 3 "" STUB_STATUS=1
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = step-failed ] && clean && [ "$(cat $F/state)" = Stopped ]'
name=checks-failed; setup_repo $name; old_results; run $name 3 "" STUB_CHECKS=fail
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = checks-failed ]'
# a failed offline test in the VM stops the step before the series: a failed step, not a failed check
name=tests-failed; setup_repo $name; old_results; run $name 3 "" STUB_CHECKS=tests-fail
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = step-failed ] && grep -q "failures: 1" $H/.rejected/*/tests.txt'
name=repeat-is-not-a-mode; setup_repo $name; old_results; run $name 2 --repeat
expect '[ "$(cat $H/results/table.md)" = old ] && ! vm_started && grep -q "usage: run.sh \[--quick\]" $W/$name.out'
name=host-slept; setup_repo $name; old_results; run $name 3 "" STUB_SLEPT=1
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = host-slept ]'
# more Sleep entries than a pipe holds (3000 lines, about 270 KB): a reader that leaves at the first line would kill the
# writer with SIGPIPE, and under pipefail the sleep would be missed and the run accepted
name=host-slept-many-entries; setup_repo $name; old_results; run $name 3 "" STUB_SLEPT=3000
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = host-slept ] && [ "$(grep -c "Entering Sleep" $H/.rejected/*/host-power.txt)" = 3000 ]'
# an output naming the host user, the host, its time zone or city, or a home directory is rejected, in a full and in a
# quick run; the run's messages name the file and the pattern's number, never the text matched
for n in 1 2 3 4 5 6 7; do
  name=leak-pattern-$n; setup_repo $name; old_results; run $name 3 "" STUB_LEAK=$n
  expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = leak ] && ! grep -qiE "simuser|sim-host|/Users/x|/home/x|sim.city|sim_area" $W/$name.out'
done
expect 'grep -q "^leak: versions.txt holds pattern 3$" $W/leak-pattern-3.out && grep -q "^leak: examples/a/dom.html holds pattern 4$" $W/leak-pattern-4.out'
# a text file that holds a NUL is still searched: grep -I would take it for binary and skip it
name=leak-in-a-file-with-a-nul; setup_repo $name; old_results; run $name 3 "" STUB_LEAK=9
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = leak ] && grep -q "^leak: runs.jsonl holds pattern 1$" $W/$name.out'
# the same after a byte that is not valid UTF-8, under a UTF-8 locale: a search by characters would find no match
name=leak-after-an-invalid-utf8-byte; setup_repo $name; old_results; run $name 3 "" STUB_LEAK=11 LC_ALL=en_US.UTF-8
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = leak ] && grep -q "^leak: runs.jsonl holds pattern 1$" $W/$name.out'
# boundary pin: a run must still accept a PNG image whose bytes spell a pattern, now that text files holding a NUL are
# searched (grep -a). grep -I skipped it before; this fails if the 8-byte PNG signature skip in run.sh's leak check
# is removed or no longer matches.
name=png-image-still-not-searched; setup_repo $name; old_results; run $name 0 "" STUB_LEAK=10
expect '[ "$(cat $H/results/table.md)" = new ] && [ -e $H/results/examples/a/g1.png ]'
# the zone name and its city both hit versions.txt: one line
expect '[ "$(grep -c "^leak: " $W/leak-pattern-5.out)" = 1 ] && grep -q "^leak: versions.txt holds pattern 5$" $W/leak-pattern-5.out && grep -q "^leak: examples.html holds pattern 5$" $W/leak-pattern-7.out'
# the versions.txt vm/measure.sh writes in a VM whose zone is the host's, a zone with a place and Etc/UTC: accepted, so
# it names no zone with a place. The line with the VM's CPUs, which holds the time zone, must be there: a stand-in VM
# that wrote no versions.txt would show nothing.
name=zone-offset-only; setup_repo $name; old_results; run $name 0 "" STUB_LEAK=8
expect '[ "$(cat $H/results/table.md)" = new ] && grep -q "^cpus: 4 " $H/results/versions.txt'
name=zone-without-a-place; setup_repo $name; old_results; run $name 0 "" STUB_LEAK=8 STUB_ZONE=Etc/UTC
expect '[ "$(cat $H/results/table.md)" = new ] && grep -q "^cpus: 4 " $H/results/versions.txt'
name=zone-unreadable; setup_repo $name; old_results; run $name 3 "" STUB_ZONE=none
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = leak-check-failed ] && grep -q "pattern 5 could not be read" $W/$name.out'
name=leak-in-a-quick-run; setup_repo $name; run $name 3 --quick STUB_LEAK=2
expect '[ ! -e $H/.quick-results ] && [ "$(rejected)" = leak ] && grep -q "^leak: versions.txt holds pattern 2$" $W/$name.out'
# a pattern that cannot be read: the check did not run, and the run is rejected
name=leak-check-failed; setup_repo $name; old_results; run $name 3 "" STUB_NONAME=1
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = leak-check-failed ] && grep -q "pattern 2 could not be read" $W/$name.out'
name=not-alone-at-start; setup_repo $name; old_results; touch $F/others; run $name 5 ""
expect '[ "$(cat $H/results/table.md)" = old ] && ! vm_started && clean && [ ! -e $H/.rejected ]'
name=quick-not-refused-when-others-run; setup_repo $name; touch $F/others; run $name 0 --quick
name=not-alone-at-end; setup_repo $name; old_results; run $name 3 "" STUB_DURING=others
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = not-alone ]'
# another machine Running in a middle sample only, gone again before the end listing
name=not-alone-in-a-sample; setup_repo $name; old_results; run $name 3 "" STUB_DURING=others-briefly BA_TEST_SAMPLE_S=1
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = not-alone ] && [ ! -e $F/others ]'
expect 'p=$(ls -d $H/.rejected/*)/host-power.txt; grep -q "^[0-9:]* running: .*mf-other" $p && ! grep -q mf-other <<<"$(sed -n "/^machines at end/,/^machines running/p" $p)"'
# the test-only interval with a real limactl: refused before anything is touched
name=test-variable-refused-with-real-limactl; setup_repo $name; old_results; run $name 2 --quick STUB_REAL_VERSION=1 BA_TEST_SAMPLE_S=1
expect '! vm_started && [ ! -e $H/.staging ] && [ ! -e $H/.quick-results ] && grep -q "BA_TEST_SAMPLE_S is set but limactl is not the stand-in" $W/$name.out'
name=replacement-during-run; setup_repo $name; old_results; run $name 3 "" STUB_DURING=replaced
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = replacement-in-progress ] && [ -e $H/.replaced ]'
name=interrupted; setup_repo $name; old_results; run $name 143 "" STUB_DURING=term
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = interrupted ] && clean && [ "$(cat $F/state)" = Stopped ]'
# signals sent to run.sh alone, from outside, during a measure step of 20 s. run.sh is started by its full path, so
# any process of it (the sampler is a subshell of run.sh) is found by that path.
# INT and HUP are set back to their default first: a command started with & by a shell without job control has INT
# ignored, a test run under nohup has HUP ignored, and bash cannot trap a signal that was ignored when it started.
start_bg() { # env...
  (cd "$H" || exit; exec perl -e '$SIG{INT} = "DEFAULT"; $SIG{HUP} = "DEFAULT"; exec @ARGV' env PATH="$W/bin:$PATH" STUB="$F" STUB_HERE="$H" "$@" bash "$H/run.sh" < /dev/null) > "$W/$name.out" 2>&1 &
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
expect 'grep -q "did not end" $W/$name.out && grep -q "it started the machine mf-browser-animation" $W/$name.out && grep -q "mf-browser-animation is Running now" $W/$name.out && grep -q "limactl stop mf-browser-animation" $W/$name.out && ! vm_started'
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
  expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = interrupted ] && clean'
  pkill -f "$H/run.sh"; kill "$(cat $F/measure-pid)" 2>/dev/null
}
name=term-acted-on-at-once; signal_case TERM 143 Stopped; expect '[ "$(cat $F/state)" = Stopped ]'
name=int-acted-on-at-once; signal_case INT 130 Stopped; expect '[ "$(cat $F/state)" = Stopped ]'
name=hup-acted-on-at-once; signal_case HUP 129 Stopped; expect '[ "$(cat $F/state)" = Stopped ]'
name=term-machine-running-at-start-left-running; signal_case TERM 143 Running; expect '[ "$(cat $F/state)" = Running ] && ! grep -q "^limactl stop" $F/calls'
# a census sample in progress when TERM comes (samples of 3 s, one each second) ends with the run: once run.sh has
# exited, no process of the run is left, neither the sampler's shell, the census helper, nor what the helper runs
none_alive() { local p; for p in $(cat "$1" 2>/dev/null); do ! kill -0 "$p" 2>/dev/null || return 1; done; }
name=term-ends-a-census-sample-in-progress; setup_repo $name; old_results; start_bg STUB_DURING=long-slow-census BA_TEST_SAMPLE_S=1
for i in $(seq 100); do [ -s $F/slow-pids ] && break; sleep 0.1; done
kill -TERM "$(cat $F/runsh-pid)"; wait $BG; got=$?
if [ "$got" = 143 ] && [ -s $F/slow-pids ]; then echo "ok: $name exit 143 during a census sample"; else echo "FAILED: $name exit $got, wanted 143 during a census sample"; fails=$((fails+1)); fi
expect '! pgrep -f "$H/" >/dev/null && none_alive $F/slow-pids && ! kill -0 "$(cat $F/measure-pid)" 2>/dev/null && [ "$(rejected)" = interrupted ] && clean'
pkill -f "$H/"; kill "$(cat $F/measure-pid)" 2>/dev/null; rm -f $F/psslow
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
  (cd "$H" || exit; exec perl -e '$SIG{INT} = "DEFAULT"; exec @ARGV' script -q /dev/null /bin/bash -c "stty $setting; exec env PATH='$W/bin:$PATH' STUB='$F' STUB_HERE='$H' $* /bin/bash '$H/run.sh' --quick") < /dev/null > "$W/$name.out" 2>&1 &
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
expect '[ -e $H/.staging ] && [ "$(cat $H/results/table.md)" = old ] && ! vm_started && grep -q "did not end" $W/$name.out && grep -q "did not start the machine" $W/$name.out && grep -q "mf-browser-animation is Stopped now" $W/$name.out'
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
name=dirty-full-refused; setup_repo $name; echo "// x" >> $H/harness/lib.js; run $name 2 ""
expect '! vm_started && grep -q "needs committed sources" $W/$name.out'
name=dirty-quick-allowed; setup_repo $name; echo "// x" >> $H/harness/lib.js; run $name 0 --quick
expect 'grep -q "M browser-animation/harness/lib.js" $H/.quick-results/source.txt'
name=low-battery; setup_repo $name; run $name 4 --quick STUB_SOURCE="Battery Power" STUB_PCT=40%
expect '! vm_started'
name=full-on-battery; setup_repo $name; run $name 4 "" STUB_SOURCE="Battery Power" STUB_PCT=90%
# a listing of the machines that fails is a failed sample: a full run refuses at its start and is rejected after one
name=list-fails-at-start; setup_repo $name; old_results; touch $F/listfail; run $name 5 ""
expect '! vm_started && grep -q "could not list the machines" $W/$name.out'
name=list-fails-in-a-sample; setup_repo $name; old_results; run $name 3 "" STUB_DURING=list-fails-briefly BA_TEST_SAMPLE_S=1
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
  (cd "$H" || exit; env PATH="$W/mvfail:$W/bin:$PATH" STUB="$F" STUB_HERE="$H" STUB_MV_FAIL=$step bash ./run.sh < /dev/null) > "$W/$name.out" 2>&1; got=$?
  if [ "$got" = 6 ]; then echo "ok: $name exit 6"; else echo "FAILED: $name exit $got, wanted 6"; tail -5 "$W/$name.out"; fails=$((fails+1)); fi
  expect 'grep -q "the acceptance did not finish; nothing was deleted" $W/$name.out && [ "$(cat $H/.staging/table.md)" = new ] && [ "$(cat $H/results/table.md $H/.replaced/table.md 2>/dev/null)" = old ] && [ -e $H/.accepting ]'
  rm -f $F/calls; run $name-then-recovered 6 ""
  expect '[ "$(cat $H/results/table.md)" = new ] && clean && ! vm_started'
done
# the journal cannot be renamed into place: the acceptance never began, the destination is unchanged, the output is
# kept as rejected, and no journal is left for the next start to act on
name=journal-write-fails; setup_repo $name; old_results
(cd "$H" || exit; env PATH="$W/mvfail:$W/bin:$PATH" STUB="$F" STUB_HERE="$H" STUB_MV_FAIL=journal bash ./run.sh < /dev/null) > "$W/$name.out" 2>&1; got=$?
if [ "$got" = 6 ]; then echo "ok: $name exit 6"; else echo "FAILED: $name exit $got, wanted 6"; tail -5 "$W/$name.out"; fails=$((fails+1)); fi
expect '[ "$(cat $H/results/table.md)" = old ] && clean && [ ! -e $H/.accepting.tmp ] && [ "$(rejected)" = journal-failed ] && grep -q "RUN NOT ACCEPTED (journal-failed)" $W/$name.out && ! grep -q "run again to finish" $W/$name.out'
name=all-four-present; setup_repo $name; old_results; mkdir $H/.staging $H/.replaced; echo results > $H/.accepting; run $name 6 ""
expect '[ -e $H/.staging ] && [ -e $H/.replaced ] && [ -e $H/.accepting ] && [ "$(cat $H/results/table.md)" = old ] && grep -q "all exist; sort them out by hand" $W/$name.out && ! vm_started'
# a full run has a fixed number: measure.sh refuses RUNS before it touches anything, and so a missing sources hash;
# outside the VM (here, the host) any run stops at the guard that keeps the rest of the script inside the VM, with
# nothing created
name=measure-full-refuses-RUNS; (env HOME=$W/no-home RUNS=3 bash "$SLICE/vm/measure.sh" full) > "$W/$name.out" 2>&1; got=$?
if [ "$got" = 2 ] && grep -q "a full run takes no RUNS" "$W/$name.out"; then echo "ok: $name exit 2"; else echo "FAILED: $name exit $got, wanted 2"; fails=$((fails+1)); fi
name=measure-needs-sources-hash; (env HOME=$W/no-home bash "$SLICE/vm/measure.sh" quick) > "$W/$name.out" 2>&1; got=$?
if [ "$got" = 2 ] && grep -q "must be the sources hash" "$W/$name.out"; then echo "ok: $name exit 2"; else echo "FAILED: $name exit $got, wanted 2"; fails=$((fails+1)); fi
name=measure-outside-vm; (env HOME=$W/no-home bash "$SLICE/vm/measure.sh" quick "$(printf '%064d' 0)") > "$W/$name.out" 2>&1; got=$?
if [ "$got" = 2 ] && grep -q "runs inside the VM" "$W/$name.out"; then echo "ok: $name exit 2"; else echo "FAILED: $name exit $got, wanted 2"; fails=$((fails+1)); fi
expect '[ ! -e $W/no-home ]'
# sources: a file git ignores is neither hashed nor sent, so it does not block a full run; a tracked file is sent
name=ignored-file-not-sent; setup_repo $name; echo x > $H/harness/scratch.tmp; echo browser-animation/harness/scratch.tmp >> $R/.git/info/exclude; run $name 0 ""
expect '[ "$(cat $H/results/table.md)" = new ] && l=$(tar -tf $F/sync.tar) && grep -qx "harness/lib.js" <<<"$l" && grep -qx "test/offline.sh" <<<"$l" && ! grep -q scratch.tmp <<<"$l"'

# the census of the Virtualization.framework VMs on the host. Loads are shares of its limit far enough from it
# (0.3, 3) that CPU times in hundredths of a second, over the runs of about a second here, cannot move them across it.
# Another machine running at the start, idle, and the slice's machine Running at the start: accepted; the report in
# host-power.txt names the other only by number, and the samples, which hold process ids, are not kept.
# names_pid FILE: FILE holds one of the stand-in process ids (701, 500) as a number of its own, not as digits inside
# a hash or a figure.
names_pid() { grep -Eq "(^|[^0-9A-Za-z.:])(701|500)([^0-9A-Za-z.:]|$)" "$1"; }
name=census-anonymity-check
printf 'commit: 3fa701bc500e\n  other VM 1 0.701 core 500.5 MiB\n' > $W/pid-hash; printf '  other VM pid 701 started\n' > $W/pid-named
expect '! names_pid $W/pid-hash && names_pid $W/pid-named'
name=census-other-vm-idle-accepted; setup_repo $name; old_results; echo Running > $F/state; other_vm 0.3; run $name 0 ""
expect 'p=$H/results/host-power.txt; grep -q "census verdict: pass" $p && grep -q "^  at the start: mf-browser-animation (own) started .*, other VM 1 started" $p && grep -q "; mf-browser-animation [0-9.]* core 4096 MiB$" $p && grep -q "; other VM 1 [0-9.]* core 300 MiB;" $p'
expect '! grep -q "$W" $H/results/host-power.txt && ! names_pid $H/results/host-power.txt && [ ! -e $H/results/.census ] && grep -q "^vm census helper .*: SHA-256 [0-9a-f]\{64\}$" $H/results/source.txt'
# the same machine busy: over the limit
name=census-other-vm-busy; setup_repo $name; old_results; other_vm 3; run $name 3 ""
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = other-vm-cpu ] && grep -q "others together [0-9.]* core (over the limit)" $H/.rejected/*/host-power.txt && [ ! -e $H/.rejected/*/.census ]'
# a machine that appears during the run, idle
name=census-new-vm; setup_repo $name; old_results; run $name 3 "" STUB_DURING=vm-appears
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = new-vm ] && grep -q "new since the start (not the own VM): other VM 1" $H/.rejected/*/host-power.txt'
# a census sample that fails during the run
name=census-failed-in-a-sample; setup_repo $name; old_results; run $name 3 "" STUB_DURING=ps-fails-briefly BA_TEST_SAMPLE_S=1
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = census-failed ] && grep -q "failed sample at [0-9:]* (ps failed)" $H/.rejected/*/host-power.txt'
# the census helper is killed during a sample before it prints: the exit status makes it a failed sample, not a blank line
# that the judge would skip and bridge
name=census-helper-killed-in-a-sample; setup_repo $name; old_results; run $name 3 "" STUB_DURING=ps-dies-briefly BA_TEST_SAMPLE_S=1
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = census-failed ] && grep -q "failed sample at [0-9:]* (sample aborted, exit 137)" $H/.rejected/*/host-power.txt'
# census samples further apart than the 45 s allowed: samples every 1 s, and the census clock 100 s on after the
# sampler's first, so that only the first interval counted, from the sampler's first sample to its second, is over the
# bound: rejected, so that interval counts
name=census-gap-over-the-bound; setup_repo $name; old_results; run $name 3 "" STUB_LATE_AFTER_FIRST=1 STUB_DURING=pause BA_TEST_SAMPLE_S=1
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = sample-gap ] && [ "$(grep -c "^sample-gap: " $W/$name.out)" = 1 ] && grep -Eq "^sample-gap: [0-9]+\.[0-9] s between the census samples of [0-9:]+ and [0-9:]+, over 45 s$" $W/$name.out'
# boundary pin: a run must still accept the 100 s on the census clock from the baseline sample to the sampler's first,
# across the machine's start, which is not a gap; samples every 1 s. Before the gap check there was nothing to reject;
# this fails if the check also counts the interval from the baseline (n > 2 lowered to n > 1 in run.sh).
name=census-gap-across-the-start-still-accepted; setup_repo $name; old_results; run $name 0 "" STUB_LATE_START=1 STUB_DURING=pause BA_TEST_SAMPLE_S=1
expect '[ "$(cat $H/results/table.md)" = new ] && vm_started && [ "$(cat $F/clock-ahead)" = 100 ]'
# the sampler killed during the measure step: it is gone at the end, so it sampled nothing since; rejected
name=sampler-died; setup_repo $name; old_results; run $name 3 "" STUB_DURING=sampler-dies
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = sampler-died ] && [ "$(wc -l < $F/sampler-killed)" -eq 1 ]'
# the first census sample fails: a full run refuses before the machine starts; a quick run goes on and records it
name=census-fails-at-start; setup_repo $name; old_results; touch $F/psfail; run $name 5 ""
expect '! vm_started && clean && [ ! -e $H/.rejected ] && grep -q "could not take the census of the virtual machines (ps failed)" $W/$name.out'
# a quick run records the census and is not judged by it
name=quick-census-recorded-not-judged; setup_repo $name; other_vm 3; run $name 0 --quick
expect 'grep -q "census verdict: reject (other-vm-cpu)" $H/.quick-results/host-power.txt'
# the census helper is part of what a full run needs committed
name=dirty-census-helper-refused; setup_repo $name; echo "# x" >> $R/lib/vm-census.sh; run $name 2 ""
expect '! vm_started && grep -q "needs committed sources" $W/$name.out && grep -q "lib/vm-census.sh" $W/$name.out'

# guest-quiet (../lib/guest-quiet.sh), against the guest stand-ins of ../lib/guest-quiet-standins in $F/guest. An
# unchanged guest: its units masked before provisioning, its state taken before vm/measure.sh and compared after it, the
# verdict in host-power.txt. line_of PATTERN: the first line of the stand-in limactl's calls that holds it.
line_of() { grep -n -F -- "$1" $F/calls | head -1 | cut -d: -f1; }
name=guest-quiet-masked-then-compared; setup_repo $name; old_results; run $name 0 ""
expect 'grep -q "^systemctl mask apt-daily.timer apt-daily-upgrade.timer unattended-upgrades.service$" $F/guest/standin/calls && grep -q "^guest package state from the measurement.s start to its end (.*): unchanged$" $H/results/host-power.txt'
expect 'q=$(line_of " - quiet") p=$(line_of provision.sh) s=$(line_of " - start ") m=$(line_of measure.sh) e=$(line_of " - end ") && [ "$q" -lt "$p" ] && [ "$p" -lt "$s" ] && [ "$s" -lt "$m" ] && [ "$m" -lt "$e" ]'
# the guest's packages change under the measurement: a full run is rejected, the reason printed and recorded
name=guest-changed-full; setup_repo $name; old_results; run $name 3 "" STUB_DURING=gq-dpkg
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = guest-changed ] && grep -qx packages_changed $W/$name.out && grep -q "^guest package state .*: changed or not read: packages_changed$" $H/.rejected/*/host-power.txt'
# an unattended upgrade under a quick run: rejected too
name=guest-changed-quick; setup_repo $name; run $name 3 --quick STUB_DURING=gq-unattended
expect '[ ! -e $H/.quick-results ] && [ "$(rejected)" = guest-changed ] && grep -qx "apt_log_changed /var/log/unattended-upgrades/unattended-upgrades.log" $W/$name.out'
# the units cannot be masked: the guest is neither provisioned nor measured, and the run is rejected as not quiet (and
# copy-failed, as after any step that fails before vm/measure.sh: there is no output in the VM to copy)
name=guest-not-quiet; setup_repo $name; old_results; run $name 3 "" GQ_STANDIN_MASK_FAILS=1
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = guest-not-quiet+copy-failed ] && [ ! -e $F/measure-cmd ] && [ -z "$(line_of provision.sh)" ] && grep -qx "not_masked apt-daily.timer" $W/$name.out && grep -q "not compared, the measurement did not start" $H/.rejected/*/host-power.txt'
echo "failures: $fails"; exit $((fails > 0))
