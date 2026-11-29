#!/usr/bin/env bash
# Runs run.sh's host side without a VM (FF_TEST_* variables, see run.sh) to
# prove its refusals and rejections, each beside a control that differs only
# in the condition. The slice and ../lib are copied into a throwaway git
# repository, so the clean-tree check sees a commit of its own and the real
# tree is not touched. limactl is a stand-in for one machine, mf-fork-filesystems,
# and its disks, kept per arm in $tmp/vm-ARM/lima: list, disk ls, disk create,
# create, start, stop and shell (which runs the command with HOME=$tmp/vm-ARM);
# stop also ends the bench's process group, as stopping a VM does. Any other
# call fails the test. ps, lsof and footprint are stand-ins for the census of
# the host's virtual machines: the machines of $tmp/vms, and the slice's own
# while the stand-in says it is Running.
#   exit 2  a test variable without FF_TEST_VM, before limactl is called at all
#   exit 2  a full run on battery (control: a full run on mains power -> 0)
#   exit 2  a full run with uncommitted changes, in the slice or in the census
#           helper (control: the same, committed -> 0)
#   exit 2  lima.yaml and vm/disks.conf naming different disks
#   exit 2  a machine of another shape, found or as created; a data disk of
#           another size or format, or attached to another machine (control:
#           the machine and its disks found as asked for -> 0, nothing made,
#           with the machine first in a listing that goes on: so a reader of
#           the listing that leaves at its match fails it)
#   exit 0  a reused machine whose old code copy holds a file its user cannot
#           remove (root's, from an earlier run): run.sh clears it as root
#           (sudo is a stand-in that allows only that call)
#   exit 2  limactl list -q failing
#   exit 2  a full run whose first census sample fails
#   exit 10 the provisioning or its checks of ZFS, XFS and Btrfs failed: no bench
#   exit 11 the guest's automatic package jobs cannot be masked: nothing provisioned or run
#           (control: the mask before the provisioning, the package state taken just before the
#           bench and compared just after it, unchanged -> 0)
#   exit 12 the guest's packages, or unattended-upgrades' log, changed during the bench, full and quick
#   exit 3  a host sleep inside the run (control: no sleep -> 0)
#   exit 3  a host sleep log (pmset -g log) that cannot be read
#   exit 4  the bench past the time limit, stopped by run.sh (control: within the limit -> 0)
#   exit 3  the limit passed and the host also slept
#   exit 5  the code in the VM changed by the bench, or copied into it other
#           than hashed (then nothing is provisioned or run)
#   exit 8  the output cannot be copied out of the VM
#   exit 7  the bench crashed: another exit status with summary.json, or exit
#           1 without it; earlier results stay (control: exit 1 with
#           summary.json, a failed check, is accepted and returns 1)
#   exit 6  the output names the local user, also after a byte that is not
#           valid UTF-8 under a UTF-8 locale
#   exit 9  a full run with another virtual machine over the census's CPU
#           limit, one that appeared during the run, a census sample that
#           failed, a census helper killed mid-sample, or a census judge that
#           fails without a reason (controls: the same
#           machine idle -> 0, and a quick run with it busy -> 0, the census
#           recorded); exit 6 when the output also names the user
#   exit 143 a TERM during the bench: the VM is stopped and no output is kept
# Every rejection (3 to 9, 12) leaves the output in staging, not in the results
# directory; every machine started is stopped at the end; no run leaves its
# census samples behind. A quick run gives the bench --quick and lands in
# results-quick/. The accepted full run's host.txt names the commit and the
# hash. A bench that finishes writes summary.json last, as bench.py does ($done).
# macOS only, like run.sh. About two minutes.
set -uo pipefail
here=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'chmod -R u+w "$tmp" 2>/dev/null; rm -rf "$tmp"' EXIT
VM=mf-fork-filesystems
GOOD="4 4294967296 21474836480 vz aarch64 true $VM-xfs,$VM-wal,$VM-zfs,$VM-btrfs,"
GIB=1073741824

# The slice as it is on disk, committed in a repository of its own.
repo="$tmp/repo"
slice="$repo/slice"
mkdir -p "$slice"
(cd "$here" && git ls-files -co --exclude-standard -z -- . | tar --null -T - -cf -) | tar -xf - -C "$slice"
cp -R "$here/../lib" "$repo/lib"
git -C "$repo" init -q
git -C "$repo" add -A
git -C "$repo" -c user.name=test -c user.email=test@example.invalid commit -qm slice

mkdir "$tmp/bin"
# The launch uses Linux setsid, which macOS lacks; a stand-in that does the
# same: a new session, so the bench leads its own process group.
printf '#!/bin/sh\nexec perl -MPOSIX -e '"'"'POSIX::setsid() or die "setsid: $!"; exec @ARGV or die "exec: $!"'"'"' "$@"\n' > "$tmp/bin/setsid"
cat > "$tmp/bin/limactl" <<'EOF'
#!/usr/bin/env bash
# The arm's machine: $S/vm holds its shape when it exists, $S/status its state, $S/disks the disks as JSON lines.
S=${FF_TEST_VM:-@TMP@/novm}/lima
mkdir -p "$S"
printf '%s\n' "$*" >> "$S/log"
printf '%s\n' "$*" >> @TMP@/limactl.log
VM=mf-fork-filesystems
status() { cat "$S/status" 2>/dev/null || echo Stopped; }
unexpected() { printf '%s\n' "$*" >> "$S/unexpected"; exit 1; }
case "$1" in
  --version) echo "limactl version fake"; exit 0 ;;
  list)
    # The arm's machine first and the next one a moment later, so a reader that leaves at its first match makes
    # this die of SIGPIPE every time, as a real listing can when the machine is not its last line.
    if [ "$*" = "list -q" ]; then
      [ ! -e "$S/listfail" ] || { echo "limactl: stand-in failure" >&2; exit 1; }
      [ ! -e "$S/vm" ] || { echo "$VM"; /bin/sleep 0.2; }; echo gm-bench-other; exit 0
    fi
    [ "$2" = --format ] || unexpected "$@"
    case "$3" in
      '{{.CPUs}} {{.Memory}} {{.Disk}} {{.VMType}} {{.Arch}} {{.Config.Plain}} {{range .Config.AdditionalDisks}}{{.Name}},{{end}}')
        [ "$4" = "$VM" ] && [ -e "$S/vm" ] || exit 1; cat "$S/vm" ;;
      '{{.Status}}') [ "$4" = "$VM" ] && [ -e "$S/vm" ] || exit 1; status ;;
      '{{.Name}}|{{.Status}}|{{.Dir}}')
        [ ! -e "$S/vm" ] || echo "$VM|$(status)|$LIMA_HOME/$VM"; echo "gm-bench-other|Running|$LIMA_HOME/gm-bench-other" ;;
      '{{.Name}} {{.Status}} {{.VMType}} {{.Arch}} cpus={{.CPUs}} memory={{.Memory}}')
        [ ! -e "$S/vm" ] || echo "$VM $(status) vz aarch64 cpus=4 memory=4294967296"
        echo "gm-bench-other Running vz aarch64 cpus=2 memory=2147483648" ;;
      *) unexpected "$@" ;;
    esac
    exit 0 ;;
  disk)
    if [ "$*" = "disk ls --json" ]; then cat "$S/disks" 2>/dev/null; exit 0; fi
    [ "$2" = create ] && [ "$4" = --size ] && [ "$6" = --format ] && [ "$8" = --tty=false ] && [ $# = 8 ] || unexpected "$@"
    jq -nc --arg n "$3" --argjson s "$(( ${5%GiB} * 1073741824 ))" --arg f "$7" '{name: $n, size: $s, format: $f, instance: ""}' >> "$S/disks"
    exit 0 ;;
  create)
    [ "$2" = "--name=$VM" ] && [ "$3" = --tty=false ] && [ -f "$4" ] && [ $# = 4 ] || unexpected "$@"
    if [ -e "$S/create-shape" ]; then cp "$S/create-shape" "$S/vm"; else echo "@GOOD@" > "$S/vm"; fi
    echo Stopped > "$S/status"
    jq -c --arg vm "$VM" 'if (.name | startswith($vm + "-")) then .instance = $vm else . end' "$S/disks" > "$S/disks.new"
    mv "$S/disks.new" "$S/disks"
    exit 0 ;;
  start)
    [ "$*" = "start --tty=false $VM" ] && [ -e "$S/vm" ] || unexpected "$@"
    echo Running > "$S/status"; date +%s > "$S/started"; exit 0 ;;
  stop)
    [ "$*" = "stop $VM" ] || unexpected "$@"
    [ "$(status)" = Running ] || { echo "not running" >&2; exit 1; }
    pg=$(cat "$FF_TEST_VM/ff/bench.pid" 2>/dev/null) && [ -n "$pg" ] && kill -KILL -- "-$pg" 2>/dev/null
    echo Stopped > "$S/status"; exit 0 ;;
  shell)
    [ "$2" = --workdir=/ ] && [ "$3" = "$VM" ] && [ "$4" = bash ] && [ "$5" = -c ] && [ $# = 6 ] || unexpected "$@"
    [ "$(status)" = Running ] || { echo "instance $VM is not running" >&2; exit 1; }
    # $S/corrupt: the copy of the code into the machine ends with one file other than it was sent
    if [ -e "$S/corrupt" ] && [ "$6" = 'tar -xf - -C ~/ff/code' ]; then
      HOME=$FF_TEST_VM bash -c "$6" && echo x >> "$FF_TEST_VM/ff/code/vm/check.py"; exit
    fi
    HOME=$FF_TEST_VM exec bash -c "$6" ;;
esac
unexpected "$@"
EOF
# ps, for the census: launchd, the virtual machines of $tmp/vms ("pid
# start-epoch since-epoch cpu-rate rss-kib": rate cores of CPU since
# since-epoch) and the arm's own machine, pid 600, while it is Running; fails
# while $tmp/psfail exists. Any other call is the real ps.
cat > "$tmp/bin/ps" <<'EOF'
#!/usr/bin/env bash
[ "$*" = "-A -o pid= -o lstart= -o time= -o rss= -o comm=" ] || exec /bin/ps "$@"
[ ! -e @TMP@/psfail ] || { echo "ps: stand-in failure" >&2; exit 1; }
if [ -e @TMP@/psdie ]; then  # kill the census helper itself (its outermost process), before it prints anything
  p=$PPID
  while pp=$(/bin/ps -o ppid= -p "$p" | tr -d ' ') && /bin/ps -o command= -p "$pp" | grep -q vm-census.sh; do p=$pp; done
  kill -KILL "$p"; exit 1
fi
S=${FF_TEST_VM:-@TMP@/novm}/lima
X=/System/Library/Frameworks/Virtualization.framework/Versions/A/XPCServices/com.apple.Virtualization.VirtualMachine.xpc/Contents/MacOS/com.apple.Virtualization.VirtualMachine
now=$(perl -MTime::HiRes=time -e 'printf "%.3f", time')
echo "    1 Mon Nov 23 09:00:00 2026      1:02.03   1024 /sbin/launchd"
{ cat @TMP@/vms 2>/dev/null; [ "$(cat "$S/status" 2>/dev/null)" != Running ] || echo "600 $(cat "$S/started") 0 0 409600"; } |
  while read -r pid start since rate rss; do
    printf '%5d %s %12s %6d %s\n' "$pid" "$(LC_ALL=C /bin/date -j -r "$start" '+%a %b %e %T %Y')" \
      "$(awk -v r="$rate" -v a="$since" -v b="$now" 'BEGIN { s = r * (b - a); printf "%d:%05.2f", int(s / 60), s - 60 * int(s / 60) }')" "$rss" "$X"
  done
EOF
# sudo, as the VM's user has it, for the commands run.sh runs as root: `sudo -n rm -rf DIR`, which, as root
# would, removes what the user cannot (a directory without write permission stands in for one root owns), and
# guest-quiet's `sudo -n python3 -I -B - STEP [ID]`, run against the guest stand-ins (../lib/guest-quiet-standins) and
# also logged to $GQ_STANDIN_EVENTS, so an arm sees its order among the provisioning's and the bench's. Every
# call is logged; any other call is recorded as unexpected and fails, so no test reaches the host's own sudo.
cat > "$tmp/bin/sudo" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >> @TMP@/sudo.log
if [ "$1" = -n ] && [ "$2" = python3 ] && [ "$3" = -I ] && [ "$4" = -B ] && [ "$5" = - ]; then
  [ -z "${GQ_STANDIN_EVENTS:-}" ] || printf 'sudo %s\n' "$*" >> "$GQ_STANDIN_EVENTS"
  shift; exec "$@"
fi
[ "$1" = -n ] && [ "$2" = rm ] && [ "$3" = -rf ] && [ $# = 4 ] || { printf '%s\n' "$*" >> @TMP@/sudo-unexpected; exit 1; }
[ ! -e "$4" ] || chmod -R u+w "$4"
exec rm -rf "$4"
EOF
# lsof, for the census: pid 600 holds the own machine's disk while it is Running (otherwise lsof's exit 1)
cat > "$tmp/bin/lsof" <<'EOF'
#!/bin/sh
[ "$1" = -t ] && [ "$2" = "$LIMA_HOME/mf-fork-filesystems/disk" ] || exit 1
[ "$(cat "${FF_TEST_VM:-@TMP@/novm}/lima/status" 2>/dev/null)" = Running ] || exit 1
echo 600
EOF
# footprint -f bytes --noCategories -p P..., for the census's memory read: a block for each asked machine that ps
# lists, as footprint prints it, with a footprint of a quarter of its resident memory there (other VM 701: 75 MiB, the
# own machine: 100 MiB), so a figure taken from ps's rss would show. Any other call fails, so no test reaches the
# host's footprint.
cat > "$tmp/bin/footprint" <<'EOF'
#!/usr/bin/env bash
[ "$1 $2 $3" = "-f bytes --noCategories" ] || { echo "footprint stand-in: unexpected $*" >&2; exit 2; }
shift 3; want=" "
while [ $# -ge 2 ] && [ "$1" = -p ]; do want+="$2 "; shift 2; done
[ $# = 0 ] || { echo "footprint stand-in: unexpected $*" >&2; exit 2; }
S=${FF_TEST_VM:-@TMP@/novm}/lima
{ cat @TMP@/vms 2>/dev/null; [ "$(cat "$S/status" 2>/dev/null)" != Running ] || echo "600 - - - 409600"; } |
  while read -r pid _ _ _ rss; do
    [[ $want != *" $pid "* ]] || printf 'com.apple.Virtualization.VirtualMachine [%s]: 64-bit    Footprint: %s B (16384 bytes per page)\n\nAuxiliary data:\n    phys_footprint: %s B\n\n' "$pid" "$((rss * 256))" "$((rss * 256))"
  done
exit 0
EOF
sed -i '' -e "s|@TMP@|$tmp|g" -e "s|@GOOD@|$GOOD|g" "$tmp/bin/limactl" "$tmp/bin/ps" "$tmp/bin/lsof" "$tmp/bin/sudo" "$tmp/bin/footprint"
chmod +x "$tmp/bin/setsid" "$tmp/bin/limactl" "$tmp/bin/ps" "$tmp/bin/lsof" "$tmp/bin/sudo" "$tmp/bin/footprint"
# The census keeps its samples in TMPDIR; none may be left after a run.
mkdir "$tmp/tmpdir"
export TMPDIR="$tmp/tmpdir" LIMA_HOME="$tmp/lima"
CPU_LIMIT=$(bash "$here/../lib/vm-census.sh" limit)
: > "$tmp/limactl.log"
printf "Now drawing from 'AC Power'\n" > "$tmp/ac"
printf "Now drawing from 'Battery Power'\n" > "$tmp/battery"
# The guest's systemctl, journalctl and dpkg for guest-quiet, first on PATH; each arm has its own guest's / (run()),
# and the arms that call run.sh themselves share this one.
STANDINS="$repo/lib/guest-quiet-standins"
export PATH="$STANDINS:$tmp/bin:$PATH" FF_AWAKE=1 MF_GUEST_QUIET_ROOT="$tmp/guest-shared"
python3 -I "$STANDINS/standin.py" make-guest
failed=0
done="echo {} > ~/ff/out/summary.json"

expect() { # name, wanted exit, got exit, extra condition (0 = holds)
  if [ "$3" = "$2" ] && [ "$4" = 0 ]; then echo "ok   $1 (exit $3)"; else echo "FAIL $1: exit $3, wanted $2, condition $4"; failed=1; fi
}
# The bench command for an arm: the arm's commands, then one that prints the
# arguments run.sh appends ("bench args:--quick" for a quick run) and returns
# the arm's exit status.
bench_of() { echo "$1; s=\$?; bench_args() { echo \"bench args:\$*\"; return \$s; }; bench_args"; }
# The provisioning: by default it sees the copied code and records that it ran.
PROVISION_OK="test -f ~/ff/code/vm/filesystems.py && touch ~/ff/provisioned"
# run ARM BENCH [run.sh args]: run.sh against the arm's machine and fake VM
# home $tmp/vm-ARM. LIMIT, PROV, BATT and PMLOG (the sleep log's file) may be set by the caller.
run() {
  local arm=$1 bench=$2; shift 2
  mkdir -p "$tmp/vm-$arm/lima"
  [ -e "$tmp/pmset-$arm" ] || : > "$tmp/pmset-$arm"
  [ -e "$tmp/vm-$arm/guest" ] || MF_GUEST_QUIET_ROOT="$tmp/vm-$arm/guest" python3 -I "$STANDINS/standin.py" make-guest
  MF_GUEST_QUIET_ROOT="$tmp/vm-$arm/guest" FF_TEST_VM="$tmp/vm-$arm" FF_TEST_BENCH="$(bench_of "$bench")" FF_TEST_PROVISION="${PROV:-$PROVISION_OK}" \
    FF_TEST_PMSET_LOG="${PMLOG:-$tmp/pmset-$arm}" FF_TEST_PMSET_BATT="${BATT:-$tmp/ac}" FF_TEST_LIMIT_S="${LIMIT:-3600}" \
    FF_TEST_POLL_S=1 "$slice/run.sh" "$@" > "$tmp/out-$arm" 2>&1
}
# The arm's machine, made before the run with SHAPE (default: lima.yaml's), Stopped.
vm_exists() { mkdir -p "$tmp/vm-$1/lima"; echo "${2:-$GOOD}" > "$tmp/vm-$1/lima/vm"; echo Stopped > "$tmp/vm-$1/lima/status"; }
# A data disk of the arm's: name, GiB, format, machine ("" for none).
disk() { mkdir -p "$tmp/vm-$1/lima"; jq -nc --arg n "$2" --argjson s "$(($3 * GIB))" --arg f "$4" --arg i "$5" \
  '{name: $n, size: $s, format: $f, instance: $i}' >> "$tmp/vm-$1/lima/disks"; }
all_disks() {
  disk "$1" "$VM-xfs" 24 raw "$2"; disk "$1" "$VM-wal" 16 raw "$2"; disk "$1" "$VM-zfs" 40 raw "$2"
  disk "$1" "$VM-btrfs" 32 raw "$2"
}
# limactl calls of an arm that change or use a machine or a disk
changed() { grep -E '^(create|start|shell|disk create)( |$)' "$tmp/vm-$1/lima/log" 2>/dev/null; }
# A bench command that appends a pmset-style Sleep entry dated now to $1.
sleep_entry() {
  echo "printf \"%s +0100 Sleep               \\tEntering Sleep state due to test\\n\" \"\$(date \"+%Y-%m-%d %H:%M:%S\")\" >> $1"
}
# True when the arm's output is only in staging: rejected, but kept.
staged_only() { [ ! -e "$1/results-quick" ] && [ -e "$1/results-quick.incoming/host.txt" ]; }
staged_only_full() { [ ! -e "$1/results" ] && [ -e "$1/results.incoming/host.txt" ]; }
# Another virtual machine, started days ago, using a share of the census's CPU limit from now on.
other_vm() {
  echo "701 1789000000 $(perl -MTime::HiRes=time -e 'printf "%.3f", time') $(awk -v f="$1" -v l="$CPU_LIMIT" 'BEGIN { printf "%.6f", f * l }') 307200" >> "$tmp/vms"
}

# exit 2 for a stray test variable, before limactl is called at all
FF_TEST_PMSET_LOG=/dev/null "$slice/run.sh" --quick > "$tmp/out-stray" 2>&1
s=$?
grep -q "refusing to run: FF_TEST_PMSET_LOG set without FF_TEST_VM" "$tmp/out-stray" && [ ! -s "$tmp/limactl.log" ]
expect "test variable without FF_TEST_VM refused before the VM" 2 "$s" $?

# exit 2 for a full run on battery or with uncommitted changes; the control is
# a full run of the committed slice on mains power, which makes the disks and
# the machine, provisions, runs the full bench and stops the machine
BATT="$tmp/battery" run battery "echo fake bench; $done"
s=$?
grep -q "needs mains power" "$tmp/out-battery" && ! changed battery
expect "full run on battery refused before the VM" 2 "$s" $?
echo "# changed" >> "$slice/vm/bench.py"
run dirty "echo fake bench; $done"
s=$?
grep -q "needs a clean tree" "$tmp/out-dirty" && ! changed dirty
expect "full run with uncommitted changes refused before the VM" 2 "$s" $?
git -C "$repo" checkout -q -- .
run clean "echo fake bench; $done"
s=$?
host="$tmp/vm-clean/results/host.txt"
log="$tmp/vm-clean/lima/log"
hash=$(sed -n 's/^source hash .*: //p' "$host")
grep -q "^source commit: $(git -C "$repo" rev-parse HEAD)$" "$host" &&
  grep -q "^uncommitted changes under slice/ and in ../lib/vm-census.sh, ../lib/guest-quiet.sh and ../lib/guest-quiet.py at start: 0$" "$host" &&
  [ ${#hash} = 64 ] && grep -q "^guest hash before the bench: $hash$" "$host" &&
  grep -q "^guest hash after the bench:  $hash$" "$host" &&
  grep -qx "disk create $VM-xfs --size 24GiB --format raw --tty=false" "$log" &&
  grep -qx "disk create $VM-wal --size 16GiB --format raw --tty=false" "$log" &&
  grep -qx "disk create $VM-zfs --size 40GiB --format raw --tty=false" "$log" &&
  grep -qx "disk create $VM-btrfs --size 32GiB --format raw --tty=false" "$log" &&
  grep -q "^create --name=$VM --tty=false .*/lima.yaml$" "$log" && grep -qx "stop $VM" "$log" &&
  [ -e "$tmp/vm-clean/ff/provisioned" ] && grep -qx "bench args:" "$tmp/vm-clean/results/console.log" &&
  grep -q "fake bench" "$tmp/vm-clean/results/console.log" && [ ! -e "$tmp/vm-clean/results.incoming" ] &&
  grep -q "^machine shape (cpus, memory and disk in bytes, VM type, arch, plain, disks): $GOOD$" "$host" &&
  grep -q "^other Lima machines (not named mf-\*): 1, of which 1 Running$" "$host" && ! grep -q gm-bench-other "$host" &&
  grep -q "^guest package state from the measurement's start to its end (.*): unchanged$" "$host"
expect "control: committed full run on mains power makes its disks and machine and is accepted" 0 "$s" $?

# exit 2 for lima.yaml and vm/disks.conf naming different disks
sed -i '' "s/$VM-wal/$VM-log/" "$slice/vm/disks.conf"
run conf-names "$done" --quick
s=$?
git -C "$repo" checkout -q -- .
grep -q "refusing to run: lima.yaml names the disks $VM-xfs,$VM-wal,$VM-zfs,$VM-btrfs, but vm/disks.conf $VM-xfs,$VM-log,$VM-zfs,$VM-btrfs," \
  "$tmp/out-conf-names" && ! changed conf-names
expect "lima.yaml and vm/disks.conf naming different disks refused before the VM" 2 "$s" $?

# exit 2 for a machine or a disk not as asked for; nothing is changed, made or started
vm_exists reuse; all_disks reuse "$VM"
run reuse "$done" --quick
s=$?
! grep -qE '^(create|disk create)( |$)' "$tmp/vm-reuse/lima/log" && grep -qx "start --tty=false $VM" "$tmp/vm-reuse/lima/log" &&
  [ -e "$tmp/vm-reuse/results-quick/summary.json" ]
expect "control: the machine and its disks found as asked for are used, nothing made" 0 "$s" $?
# A reused machine whose old copy of the code holds a file its user cannot remove, as root's bytecode left by an
# earlier run's provisioning: the copy is cleared as root and the run goes on (as the user alone it stopped with exit 1).
vm_exists root-left; all_disks root-left "$VM"
mkdir -p "$tmp/vm-root-left/ff/code/vm/__pycache__"; touch "$tmp/vm-root-left/ff/code/vm/__pycache__/figures.cpython-312.pyc"
chmod a-w "$tmp/vm-root-left/ff/code/vm/__pycache__"
run root-left "$done" --quick
s=$?
[ -e "$tmp/vm-root-left/results-quick/summary.json" ] && [ ! -e "$tmp/vm-root-left/ff/code/vm/__pycache__" ] &&
  [ -e "$tmp/vm-root-left/ff/provisioned" ] && grep -qx -- "-n rm -rf $tmp/vm-root-left/ff/code" "$tmp/sudo.log"
expect "a reused machine with a file left by root in its old code copy runs, the copy cleared as root" 0 "$s" $?
vm_exists listfail; all_disks listfail "$VM"; touch "$tmp/vm-listfail/lima/listfail"
run listfail "$done" --quick
s=$?
grep -q "refusing to run: limactl list -q failed" "$tmp/out-listfail" && ! changed listfail
expect "machine listing that fails refused, nothing made or started" 2 "$s" $?
for arm in "shape-cpus|2 4294967296 21474836480 vz aarch64 true $VM-xfs,$VM-wal,$VM-zfs,$VM-btrfs," \
           "shape-plain|4 4294967296 21474836480 vz aarch64 false $VM-xfs,$VM-wal,$VM-zfs,$VM-btrfs," \
           "shape-disks|4 4294967296 21474836480 vz aarch64 true $VM-xfs,$VM-wal,$VM-zfs," \
           "shape-disks-wal|4 4294967296 21474836480 vz aarch64 true $VM-xfs,$VM-zfs,$VM-btrfs,"; do
  name=${arm%%|*}
  vm_exists "$name" "${arm#*|}"; all_disks "$name" "$VM"
  run "$name" "$done" --quick
  s=$?
  grep -q "refusing to run: $VM has cpus, memory and disk (bytes), VM type, arch, plain and disks '${arm#*|}'" "$tmp/out-$name" &&
    ! changed "$name"
  expect "machine of another shape refused, not changed or started ($name)" 2 "$s" $?
done
mkdir -p "$tmp/vm-shape-created/lima"
echo "4 2147483648 21474836480 vz aarch64 true $VM-xfs,$VM-wal,$VM-zfs,$VM-btrfs," > "$tmp/vm-shape-created/lima/create-shape"
run shape-created "$done" --quick
s=$?
grep -q "refusing to run: $VM has cpus, memory and disk (bytes), VM type, arch, plain and disks '4 2147483648 " "$tmp/out-shape-created" &&
  ! grep -qE '^(start|shell)( |$)' "$tmp/vm-shape-created/lima/log"
expect "machine created with another shape refused before it starts" 2 "$s" $?
for arm in "disk-size|$VM-wal 8 raw $VM" "disk-format|$VM-wal 16 qcow2 $VM" "disk-other|$VM-wal 16 raw mf-other"; do
  name=${arm%%|*}
  read -r dname gib fmt inst <<<"${arm#*|}"
  vm_exists "$name"; disk "$name" "$VM-xfs" 24 raw "$VM"; disk "$name" "$dname" "$gib" "$fmt" "$inst"; disk "$name" "$VM-zfs" 40 raw "$VM"
  disk "$name" "$VM-btrfs" 32 raw "$VM"
  run "$name" "$done" --quick
  s=$?
  grep -q "refusing to run: the disk $dname has size, format and machine '$((gib * GIB)) $fmt $inst'" "$tmp/out-$name" &&
    ! changed "$name"
  expect "data disk of another size, format or machine refused, not changed ($name)" 2 "$s" $?
done
# the last disk of vm/disks.conf, Btrfs's, checked as the others
vm_exists disk-btrfs; disk disk-btrfs "$VM-xfs" 24 raw "$VM"; disk disk-btrfs "$VM-wal" 16 raw "$VM"
disk disk-btrfs "$VM-zfs" 40 raw "$VM"; disk disk-btrfs "$VM-btrfs" 16 raw "$VM"
run disk-btrfs "$done" --quick
s=$?
grep -q "refusing to run: the disk $VM-btrfs has size, format and machine '$((16 * GIB)) raw $VM'" "$tmp/out-disk-btrfs" &&
  ! changed disk-btrfs
expect "Btrfs data disk of another size refused, not changed" 2 "$s" $?

# exit 10: the provisioning, or its checks of ZFS, XFS and Btrfs, failed; no bench ran
PROV="echo refusing the run: modprobe zfs failed >&2; exit 1" run provision "echo fake bench; $done" --quick
s=$?
grep -q "the provisioning or a check of ZFS, XFS or Btrfs in the VM failed (above); nothing was measured" "$tmp/out-provision" &&
  grep -q "refusing the run: modprobe zfs failed" "$tmp/out-provision" && [ ! -e "$tmp/vm-provision/ff/out" ] &&
  [ ! -e "$tmp/vm-provision/results-quick" ] && [ ! -e "$tmp/vm-provision/results-quick.incoming" ] &&
  grep -qx "stop $VM" "$tmp/vm-provision/lima/log"
expect "failed provisioning refused, no bench run, the VM stopped" 10 "$s" $?

# guest-quiet (../lib/README.md): the automatic package jobs are masked before the provisioning installs packages,
# and the package state is snapshotted after it, just before the bench, and compared just after the bench.
events="$tmp/order-events"
GQ_STANDIN_EVENTS="$events" PROV="echo provision >> $events; $PROVISION_OK" run order "echo bench >> $events; $done" --quick
s=$?
steps=$(sed -nE 's/^sudo -n python3 -I -B - (quiet|start|end).*/\1/p; /^(provision|bench)$/p' "$events" | paste -sd ' ' -)
mask=$(grep -n "^systemctl mask apt-daily.timer apt-daily-upgrade.timer unattended-upgrades.service$" "$events" | cut -d: -f1)
[ "$steps" = "quiet provision start bench end" ] && [ -n "$mask" ] && [ "$mask" -lt "$(grep -n '^provision$' "$events" | cut -d: -f1)" ] &&
  grep -q ": unchanged$" "$tmp/vm-order/results-quick/host.txt"
expect "control: the package jobs masked before the provisioning, the state checked around the bench ($steps)" 0 "$s" $?
# exit 12: an automatic upgrade during the bench (browser-determinism's repeat had 21 packages changed), full and quick
run upgraded "python3 -I $STANDINS/standin.py change dpkg; echo fake bench; $done"
s=$?
staged_only_full "$tmp/vm-upgraded" &&
  grep -q "the guest's package state changed during the bench or could not be read; the run's timings are not valid" "$tmp/out-upgraded" &&
  grep -qx packages_changed "$tmp/out-upgraded" &&
  grep -q "^guest package state from the measurement's start to its end (.*): changed or not read: packages_changed$" \
    "$tmp/vm-upgraded/results.incoming/host.txt"
expect "full run whose guest packages changed during the bench rejected, output only in staging" 12 "$s" $?
run upgraded-quick "python3 -I $STANDINS/standin.py change unattended; echo fake bench; $done" --quick
s=$?
staged_only "$tmp/vm-upgraded-quick" &&
  grep -qx "apt_log_changed /var/log/unattended-upgrades/unattended-upgrades.log" "$tmp/out-upgraded-quick"
expect "quick run whose guest ran unattended-upgrades during the bench rejected, output only in staging" 12 "$s" $?
# exit 11: the units cannot be masked; nothing is provisioned or run, and the VM is stopped
GQ_STANDIN_MASK_FAILS=1 run unmasked "echo fake bench; $done" --quick
s=$?
grep -q "the guest's automatic package jobs could not be masked, so nothing was measured" "$tmp/out-unmasked" &&
  grep -qx "not_masked apt-daily.timer" "$tmp/out-unmasked" && grep -q "Failed to mask unit: Access denied" "$tmp/out-unmasked" &&
  [ ! -e "$tmp/vm-unmasked/ff/provisioned" ] && [ ! -e "$tmp/vm-unmasked/ff/out" ] &&
  [ ! -e "$tmp/vm-unmasked/results-quick.incoming" ] && grep -qx "stop $VM" "$tmp/vm-unmasked/lima/log"
expect "guest whose package jobs cannot be masked refused, nothing provisioned or run, the VM stopped" 11 "$s" $?

# exit 3, and the control without the sleep entry, which is also the quick path
run sleep "$(sleep_entry "$tmp/pmset-sleep"); sleep 1; echo fake bench; $done" --quick
s=$?
staged_only "$tmp/vm-sleep" && grep -q "Entering Sleep state due to test" "$tmp/vm-sleep/results-quick.incoming/host.txt"
expect "host sleep during the run rejected, output only in staging" 3 "$s" $?
run none "sleep 1; echo fake bench; $done" --quick
s=$?
grep -qx "bench args:--quick" "$tmp/vm-none/results-quick/console.log" && [ ! -e "$tmp/vm-none/results-quick.incoming" ] &&
  [ ! -e "$tmp/vm-none/results" ]
expect "control: no sleep, a quick run given --quick, output accepted in results-quick/" 0 "$s" $?
# exit 3 for a sleep log that cannot be read: it cannot show there was no sleep
PMLOG="$tmp/no-such-pmset-log" run pmlog-unreadable "echo fake bench; $done" --quick
s=$?
staged_only "$tmp/vm-pmlog-unreadable" && grep -q "pmset -g log could not be read" "$tmp/out-pmlog-unreadable" &&
  grep -q "^host sleep entries between start and end: unknown (pmset -g log failed)$" \
    "$tmp/vm-pmlog-unreadable/results-quick.incoming/host.txt"
expect "unreadable host sleep log rejected, output only in staging" 3 "$s" $?

# exit 4, its control inside a longer limit, and exit 3 when a sleep accompanies
# the passed limit. The bench records the TERM run.sh sends its process group
# (the stand-in's stop ends the group with KILL, which no trap sees).
term_bench="trap \"touch ~/ff/termed; exit 143\" TERM; sleep 30 & wait"
LIMIT=2 run over "$term_bench" --quick
s=$?
staged_only "$tmp/vm-over" && grep -q "did not finish within 2s" "$tmp/out-over" && [ -e "$tmp/vm-over/ff/termed" ]
expect "bench past the time limit stopped by run.sh, output only in staging" 4 "$s" $?
LIMIT=30 run within "sleep 3; $done" --quick
s=$?
grep -qx 0 "$tmp/vm-within/results-quick/exit-status"
expect "control: bench within the limit accepted" 0 "$s" $?
LIMIT=2 run over-slept "$(sleep_entry "$tmp/pmset-over-slept"); $term_bench" --quick
s=$?
staged_only "$tmp/vm-over-slept" && grep -q "the host slept" "$tmp/out-over-slept" && [ -e "$tmp/vm-over-slept/ff/termed" ]
expect "limit passed during a host sleep reported as the sleep" 3 "$s" $?

# exit 5: the bench changes the code it runs from (control: the arms above)
run tamper "echo x >> ~/ff/code/vm/check.py; $done" --quick
s=$?
staged_only "$tmp/vm-tamper" && grep -q "changed during the bench" "$tmp/out-tamper"
expect "code in the VM changed during the bench rejected" 5 "$s" $?
mkdir -p "$tmp/vm-corrupt/lima" && : > "$tmp/vm-corrupt/lima/corrupt"
run corrupt "$done" --quick
s=$?
grep -q "do not match the source hash" "$tmp/out-corrupt" && [ ! -e "$tmp/vm-corrupt/ff/provisioned" ] &&
  [ ! -e "$tmp/vm-corrupt/ff/out" ] && [ ! -e "$tmp/vm-corrupt/results-quick.incoming" ]
expect "code copied into the VM other than hashed refused before the provisioning and the bench" 5 "$s" $?

# exit 8: a file in the output that the copy out of the VM cannot read
run uncopied "$done; echo x > ~/ff/out/locked; chmod 000 ~/ff/out/locked" --quick
s=$?
staged_only "$tmp/vm-uncopied" && grep -q "could not be copied" "$tmp/out-uncopied"
expect "output that cannot be copied out of the VM rejected" 8 "$s" $?

# exit 7: a crash, by its exit status or by a missing summary.json; the
# results of an earlier run stay. The control: a failed check is a result.
for arm in crash crash-no-summary; do
  mkdir -p "$tmp/vm-$arm/results-quick" && : > "$tmp/vm-$arm/results-quick/earlier"
done
run crash "echo fake bench; $done; (exit 3)" --quick
s=$?
[ -e "$tmp/vm-crash/results-quick/earlier" ] && [ -e "$tmp/vm-crash/results-quick.incoming/host.txt" ] &&
  grep -q "did not finish (exit 3, summary.json present)" "$tmp/out-crash"
expect "crashed bench rejected, earlier results kept" 7 "$s" $?
run crash-no-summary "echo fake bench; (exit 1)" --quick
s=$?
[ -e "$tmp/vm-crash-no-summary/results-quick/earlier" ] && grep -q "exit 1, summary.json missing" "$tmp/out-crash-no-summary"
expect "exit 1 without summary.json rejected as a crash, earlier results kept" 7 "$s" $?
run check-failed "echo fake bench; $done; (exit 1)" --quick
s=$?
grep -qx 1 "$tmp/vm-check-failed/results-quick/exit-status" && [ ! -e "$tmp/vm-check-failed/results-quick.incoming" ]
expect "control: a failed check with summary.json accepted" 1 "$s" $?

# exit 6: the local user's name in a file of the output
run user "$done; id -un > ~/ff/out/who.txt" --quick
s=$?
staged_only "$tmp/vm-user" && grep -q "user; output kept in results-quick.incoming/, not in results-quick/: ./who.txt$" "$tmp/out-user"
expect "output naming the local user rejected" 6 "$s" $?
# The search is by bytes: the name after a byte that is not valid UTF-8 (a
# cp1252 e-acute) is found under a UTF-8 locale too, where a search by
# characters would find no match after the byte.
printf '{"e":"caf\351"} %s\n' "$(id -un)" > "$tmp/user-after-byte"
LC_ALL=en_US.UTF-8 run user-utf8 "$done; cat $tmp/user-after-byte > ~/ff/out/who.txt" --quick
s=$?
staged_only "$tmp/vm-user-utf8" && grep -q "user; output kept in results-quick.incoming/, not in results-quick/: ./who.txt$" "$tmp/out-user-utf8"
expect "output naming the local user after a byte that is not valid UTF-8 rejected, in a UTF-8 locale" 6 "$s" $?

# The census of the Virtualization.framework VMs. Loads are shares of its
# limit far enough from it (0.3, 3) that CPU times in hundredths of a second,
# over the runs of a few seconds here, cannot move them across it. Another
# machine running from the start, idle: accepted; host.txt names it only by
# number and records the helper's hash.
# names_pid FILE: FILE holds one of the stand-in process ids (701, 702, 600) as
# a number of its own, not as digits inside a hash or a figure.
names_pid() { grep -Eq "(^|[^0-9A-Za-z.:])(701|702|600)([^0-9A-Za-z.:]|$)" "$1"; }
printf 'source commit: 3fa701bc600e\n  other VM 1 0.701 core 600.5 MiB\n' > "$tmp/pid-hash"
printf '  other VM pid 701 started\n' > "$tmp/pid-named"
! names_pid "$tmp/pid-hash" && names_pid "$tmp/pid-named"
expect "control: the anonymity check ignores 701 and 600 inside a hash or a figure, and finds pid 701" 0 0 $?
other_vm 0.3
run census-idle "sleep 2; $done"
s=$?
host="$tmp/vm-census-idle/results/host.txt"
grep -q "^  census verdict: pass$" "$host" && grep -q "^  at the start: other VM 1 started " "$host" &&
  ! names_pid "$host" && ! grep -q "$tmp" "$host" &&
  grep -q "^census helper ../lib/vm-census.sh (not in the source hash): SHA-256 [0-9a-f]\{64\}$" "$host" &&
  grep -q "; other VM 1 [0-9.]* core 75 MiB" "$host" && ! grep -q " 300 MiB" "$host" &&
  grep -q "^guest-quiet helper ../lib/guest-quiet.sh and ../lib/guest-quiet.py (not in the source hash): SHA-256 [0-9a-f]\{64\}, SHA-256 [0-9a-f]\{64\}$" "$host"
expect "control: a full run beside an idle virtual machine accepted, reported anonymously, its memory its footprint" 0 "$s" $?
# The same machine busy
: > "$tmp/vms"; other_vm 3
run census-busy "sleep 2; $done"
s=$?
staged_only_full "$tmp/vm-census-busy" && grep -q "rejects the run (other-vm-cpu; limit for the others together $CPU_LIMIT core)" "$tmp/out-census-busy" &&
  grep -q "census verdict: reject (other-vm-cpu)" "$tmp/vm-census-busy/results.incoming/host.txt"
expect "full run beside a busy virtual machine rejected, output only in staging" 9 "$s" $?
run census-quick "sleep 2; $done" --quick
s=$?
grep -q "census verdict: reject (other-vm-cpu)" "$tmp/vm-census-quick/results-quick/host.txt"
expect "control: a quick run beside a busy virtual machine accepted, the census recorded" 0 "$s" $?
run census-and-user "sleep 2; $done; id -un > ~/ff/out/who.txt"
s=$?
grep -q "the output names the local user" "$tmp/out-census-and-user"
expect "output naming the user beside a busy virtual machine reported as naming the user" 6 "$s" $?
# A machine that starts during the run, idle, after the bench has ended: only
# the census at the end can see it. The guest hash taken after the bench (its
# sha256sum, here a stand-in for this arm) starts it.
: > "$tmp/vms"
mkdir "$tmp/newvm-bin"
printf '#!/bin/sh\nif [ -e "%s/vm-census-new-vm/ff/out/exit-status" ] && [ ! -e "%s/newvm-started" ]; then\n  : > "%s/newvm-started"; echo "702 $(date +%%s) $(date +%%s) 0 102400" >> "%s/vms"\nfi\nexec /sbin/sha256sum "$@"\n' \
  "$tmp" "$tmp" "$tmp" "$tmp" > "$tmp/newvm-bin/sha256sum"
chmod +x "$tmp/newvm-bin/sha256sum"
PATH="$tmp/newvm-bin:$PATH" run census-new-vm "sleep 2; $done"
s=$?
staged_only_full "$tmp/vm-census-new-vm" && grep -q "rejects the run (new-vm;" "$tmp/out-census-new-vm"
expect "full run during which a virtual machine started rejected" 9 "$s" $?
# A census sample is taken as the bench starts, before the first poll's sleep,
# so the first judged interval does not reach back over the VM's start and
# provisioning. This arm's ps logs a census taken while the bench runs, and its
# sleep logs each poll's sleep; the bench waits for such a census, so it cannot
# end before one.
: > "$tmp/vms"
mkdir "$tmp/benchstart-bin"
printf '#!/bin/sh\nif [ -e "%s/vm-census-bench-start/ff/out" ] && [ ! -e "%s/vm-census-bench-start/ff/out/exit-status" ]; then\n  echo census >> "%s/benchstart-order"; : > "%s/benchstart-seen"\nfi\nexec "%s/bin/ps" "$@"\n' \
  "$tmp" "$tmp" "$tmp" "$tmp" "$tmp" > "$tmp/benchstart-bin/ps"
printf '#!/bin/sh\necho sleep >> "%s/benchstart-order"\nexec /bin/sleep "$@"\n' "$tmp" > "$tmp/benchstart-bin/sleep"
chmod +x "$tmp/benchstart-bin/ps" "$tmp/benchstart-bin/sleep"
PATH="$tmp/benchstart-bin:$PATH" run census-bench-start "while [ ! -e $tmp/benchstart-seen ]; do /bin/sleep 0.1; done; $done"
s=$?
head -n 1 "$tmp/benchstart-order" | grep -qx census
expect "control: a census sample taken as the bench starts, before the first poll" 0 "$s" $?
# A census sample that fails during the run, and one that fails at the start.
# The failure begins once the first poll has slept, after the sample taken as
# the bench starts, and ends before the bench does, so only the polls' samples
# fail. This arm's sleep marks that the first poll has slept.
: > "$tmp/vms"
mkdir "$tmp/pollslept-bin"
printf '#!/bin/sh\n: > "%s/poll-slept"\nexec /bin/sleep "$@"\n' "$tmp" > "$tmp/pollslept-bin/sleep"
chmod +x "$tmp/pollslept-bin/sleep"
PATH="$tmp/pollslept-bin:$PATH" run census-failed "while [ ! -e $tmp/poll-slept ]; do /bin/sleep 0.1; done; touch $tmp/psfail; /bin/sleep 3; rm -f $tmp/psfail; $done"
s=$?
staged_only_full "$tmp/vm-census-failed" && grep -q "rejects the run (census-failed;" "$tmp/out-census-failed"
expect "full run with a failed census sample rejected" 9 "$s" $?
# A census helper killed during a poll's sample before it prints anything: its exit status makes the sample a failed
# one, where a blank line would be skipped by the judge and the intervals either side of it joined.
rm -f "$tmp/poll-slept"
PATH="$tmp/pollslept-bin:$PATH" run census-killed "while [ ! -e $tmp/poll-slept ]; do /bin/sleep 0.1; done; touch $tmp/psdie; /bin/sleep 3; rm -f $tmp/psdie; $done"
s=$?
staged_only_full "$tmp/vm-census-killed" && grep -q "rejects the run (census-failed;" "$tmp/out-census-killed" &&
  grep -q "failed sample at [0-9:]* (sample aborted, exit 137)" "$tmp/vm-census-killed/results.incoming/host.txt"
expect "full run whose census helper is killed mid-sample rejected as a failed sample" 9 "$s" $?
touch "$tmp/psfail"
run census-failed-start "echo fake bench; $done"
s=$?
rm -f "$tmp/psfail"
grep -q "refusing to run: the census of the host's virtual machines failed (ps failed)" "$tmp/out-census-failed-start" &&
  ! changed census-failed-start
expect "full run whose first census fails refused before the VM" 2 "$s" $?
# The census helper is part of what a full run needs committed
echo "# changed" >> "$repo/lib/vm-census.sh"
run dirty-census "echo fake bench; $done"
s=$?
git -C "$repo" checkout -q -- .
grep -q "needs a clean tree" "$tmp/out-dirty-census" && grep -q "lib/vm-census.sh" "$tmp/out-dirty-census" &&
  ! changed dirty-census
expect "full run with an uncommitted change to the census helper refused before the VM" 2 "$s" $?
# A census judge that fails without printing a reason rejects a full run as census-failed: an empty answer would read
# as a pass. The helper is wrapped, committed, so the tree stays clean, and the commit undone after.
git -C "$repo" mv lib/vm-census.sh lib/vm-census-real.sh
printf '#!/usr/bin/env bash\n[ "$1" != reasons ] || exit 3\nexec "$(dirname "$0")/vm-census-real.sh" "$@"\n' > "$repo/lib/vm-census.sh"
chmod +x "$repo/lib/vm-census.sh"
git -C "$repo" add -A
git -C "$repo" -c user.name=test -c user.email=test@example.invalid commit -qm "judge fails"
run census-judge "echo fake bench; $done"
s=$?
git -C "$repo" reset -q --hard HEAD~1
staged_only_full "$tmp/vm-census-judge" && grep -q "rejects the run (census-failed;" "$tmp/out-census-judge"
expect "full run whose census judge fails without a reason rejected" 9 "$s" $?

# A TERM while the bench runs: run.sh ends through its EXIT trap, which stops
# the machine (and with it the bench), and keeps no output.
mkdir -p "$tmp/vm-term/lima"
FF_TEST_VM="$tmp/vm-term" FF_TEST_BENCH="$(bench_of "sleep 30")" FF_TEST_PROVISION="$PROVISION_OK" \
  FF_TEST_PMSET_LOG=/dev/null FF_TEST_PMSET_BATT="$tmp/ac" FF_TEST_POLL_S=1 "$slice/run.sh" --quick > "$tmp/out-term" 2>&1 &
pid=$!
for _ in $(seq 100); do [ -s "$tmp/vm-term/ff/bench.pid" ] && break; /bin/sleep 0.1; done
pg=$(cat "$tmp/vm-term/ff/bench.pid" 2>/dev/null)
kill -TERM "$pid"
wait "$pid"
s=$?
gone=1
for _ in $(seq 10); do kill -0 -- "-$pg" 2>/dev/null || { gone=0; break; }; /bin/sleep 0.5; done
[ -n "$pg" ] && [ "$gone" = 0 ] && grep -qx Stopped "$tmp/vm-term/lima/status" && grep -qx "stop $VM" "$tmp/vm-term/lima/log" &&
  [ ! -e "$tmp/vm-term/results-quick" ] && [ ! -e "$tmp/vm-term/results-quick.incoming" ]
expect "TERM during the bench: the VM stopped, its bench gone, no output kept" 143 "$s" $?

# No run may leave its census samples behind.
if find "$tmp/tmpdir" -mindepth 1 | grep -q .; then
  echo "FAIL census samples left behind:"; ls -A "$tmp/tmpdir"
  failed=1
fi
# Every machine an arm started is stopped at its end.
for st in "$tmp"/vm-*/lima/status; do
  if ! grep -qx Stopped "$st"; then echo "FAIL a machine left $(cat "$st"): $st"; failed=1; fi
done
# No arm may have asked limactl for anything the stand-in does not answer.
if cat "$tmp"/vm-*/lima/unexpected "$tmp"/novm/lima/unexpected 2>/dev/null | grep -q .; then
  echo "FAIL unexpected limactl calls:"; cat "$tmp"/vm-*/lima/unexpected "$tmp"/novm/lima/unexpected 2>/dev/null
  failed=1
fi
# Nor sudo for anything but the clearing of the code copy.
if [ -s "$tmp/sudo-unexpected" ]; then
  echo "FAIL unexpected sudo calls:"; cat "$tmp/sudo-unexpected"
  failed=1
fi
exit $failed
