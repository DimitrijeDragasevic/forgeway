#!/usr/bin/env bash
# Runs run.sh's host side without a VM (RC_TEST_* variables, see run.sh) to
# prove its refusals and rejections, each beside a control that differs only
# in the condition. The slice and ../lib are copied into a throwaway git
# repository, so the clean-tree check sees a commit of its own and the real
# tree is not touched. limactl is a stand-in that only answers list (the
# slice's machine among others) and --version; every call is logged, and the
# test fails if any other call, such as a create, is made. ps, lsof and
# footprint are stand-ins for the census of the host's virtual machines, which
# lists the machines of $tmp/vms.
#   exit 2  a test variable without RC_TEST_VM, before limactl is called at all
#   exit 2  a full run on battery (control: a full run on mains power -> 0)
#   exit 2  a full run with uncommitted changes, in the slice or in the census
#           helper (control: the same, committed -> 0)
#   exit 2  a full run whose first census sample fails
#   exit 2  a run whose limactl list fails, with no machine created (control:
#           a limactl that lists the machine first and is then killed by
#           SIGPIPE writing the rest, as a reader that stops at the first
#           match would leave it -> 0, with no machine created)
#   exit 3  a host sleep inside the run (control: no sleep -> 0)
#   exit 4  the bench past the time limit, its processes gone (control: within the limit -> 0)
#   exit 3  the limit passed and the host also slept
#   exit 5  the code in the VM changed by the bench
#   exit 11 a guest whose package jobs are not masked: no bench runs (control:
#           the guest read before the bench and after it, unchanged -> 0)
#   exit 12 the guest's packages changed under the bench, in a full run and,
#           by an unattended upgrade, in a quick one
#   exit 8  the output cannot be copied out of the VM
#   exit 7  the bench crashed: another exit status, or exit 1 without
#           summary.json; earlier results stay (control: exit 1 with
#           summary.json, a failed check, is accepted and returns 1)
#   exit 6  the output names the local user: in a file, inside an archive,
#           inside an archive in a subdirectory, at the start of an archive of
#           8 MB, and only as the owner in an archive's member headers
#           (control: bench.py's owner filter -> 0), with the paths named
#           relative to the staging directory; after a byte that is not valid
#           UTF-8, in a file and in a .gz, under a UTF-8 locale; and the host's time zone
#           name, whole or its city alone, in a file or an archive (control:
#           a UTC offset -> 0)
#   exit 9  a full run with another virtual machine over the census's CPU
#           limit, one that appeared during the run, or a census sample that
#           failed (controls: the same machine idle -> 0, and a quick run with
#           it busy -> 0, the census recorded); exit 6 when the output also
#           names the user
#   143     run.sh sent SIGTERM while a census sample is in progress: no
#           process of the sample outlives run.sh, and its samples file is gone
# Every rejection (3 to 9 and 12) leaves the output in staging, not in the results
# directory, and no run leaves its census samples behind. The accepted full
# run's host.txt names the commit and the hash; neither the hash nor the copy
# into the VM takes in rejected/ or superseded/ (control: a change to the code
# changes the hash).
# A bench that finishes writes summary.json last, as bench.py does ($done).
# macOS only, like run.sh. About a minute.
set -uo pipefail
here=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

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
# The census's list gets the slice's machine, Stopped: in these runs it never starts.
printf '#!/bin/sh\necho "$*" >> "%s/limactl.log"\ncase "$*" in "list -q") printf "other-machine\\nmf-replay-concurrency\\n"; exit 0;; esac\ncase "$*" in *{{.Dir}}*) echo "mf-replay-concurrency|Stopped|%s/lima/mf-replay-concurrency"; exit 0;; esac\ncase "$1" in list|--version) echo "fake-limactl"; exit 0;; esac\nexit 1\n' "$tmp" "$tmp" > "$tmp/bin/limactl"
# ps, for the census: launchd and the virtual machines of $tmp/vms ("pid
# start-epoch since-epoch cpu-rate rss-kib": rate cores of CPU since
# since-epoch); fails while $tmp/psfail exists. Any other call is the real ps.
cat > "$tmp/bin/ps" <<'EOF'
#!/usr/bin/env bash
[ "$*" = "-A -o pid= -o lstart= -o time= -o rss= -o comm=" ] || exec /bin/ps "$@"
[ ! -e @TMP@/psfail ] || { echo "ps: stand-in failure" >&2; exit 1; }
if [ -e @TMP@/psdie ]; then  # kill the census helper itself (its outermost process), before it prints anything
  p=$PPID
  while pp=$(/bin/ps -o ppid= -p "$p" | tr -d ' ') && [[ $(/bin/ps -o command= -p "$pp") == *vm-census.sh* ]]; do p=$pp; done
  kill -KILL "$p"; exit 1
fi
if [ -e @TMP@/psslow ]; then  # a sample in progress for about 3 s: note this process and the census helper above it
  echo $$ >> @TMP@/slow-pids
  p=$$
  while p=$(/bin/ps -o ppid= -p "$p" | tr -d ' ') && [[ $(/bin/ps -o command= -p "$p") == *vm-census.sh* ]]; do echo "$p" >> @TMP@/slow-pids; done
  exec /bin/sleep 3
fi
X=/System/Library/Frameworks/Virtualization.framework/Versions/A/XPCServices/com.apple.Virtualization.VirtualMachine.xpc/Contents/MacOS/com.apple.Virtualization.VirtualMachine
now=$(perl -MTime::HiRes=time -e 'printf "%.3f", time')
echo "    1 Mon Nov 23 09:00:00 2026      1:02.03   1024 /sbin/launchd"
cat @TMP@/vms 2>/dev/null | while read -r pid start since rate rss; do
  printf '%5d %s %12s %6d %s\n' "$pid" "$(LC_ALL=C /bin/date -j -r "$start" '+%a %b %e %T %Y')" \
    "$(awk -v r="$rate" -v a="$since" -v b="$now" 'BEGIN { s = r * (b - a); printf "%d:%05.2f", int(s / 60), s - 60 * int(s / 60) }')" "$rss" "$X"
done
EOF
sed -i '' "s|@TMP@|$tmp|g" "$tmp/bin/ps"
# lsof, for the census: no process holds the slice's machine, which never starts here (lsof's exit 1)
printf '#!/bin/sh\nexit 1\n' > "$tmp/bin/lsof"
# footprint -f bytes --noCategories -p P..., for the census's memory read: a block for each asked machine of
# $tmp/vms, as footprint prints it, with a footprint of a quarter of its resident memory in ps (other VM 701: 75 MiB),
# so a figure taken from ps's rss would show. Any other call fails, so no test reaches the host's footprint.
cat > "$tmp/bin/footprint" <<'EOF'
#!/usr/bin/env bash
[ "$1 $2 $3" = "-f bytes --noCategories" ] || { echo "footprint stand-in: unexpected $*" >&2; exit 2; }
shift 3; want=" "
while [ $# -ge 2 ] && [ "$1" = -p ]; do want+="$2 "; shift 2; done
[ $# = 0 ] || { echo "footprint stand-in: unexpected $*" >&2; exit 2; }
cat @TMP@/vms 2>/dev/null | while read -r pid _ _ _ rss; do
  [[ $want != *" $pid "* ]] || printf 'com.apple.Virtualization.VirtualMachine [%s]: 64-bit    Footprint: %s B (16384 bytes per page)\n\nAuxiliary data:\n    phys_footprint: %s B\n\n' "$pid" "$((rss * 256))" "$((rss * 256))"
done
exit 0
EOF
sed -i '' "s|@TMP@|$tmp|g" "$tmp/bin/footprint"
chmod +x "$tmp/bin/setsid" "$tmp/bin/limactl" "$tmp/bin/ps" "$tmp/bin/lsof" "$tmp/bin/footprint"
# The census keeps its samples in TMPDIR; none may be left after a run.
mkdir "$tmp/tmpdir"
export TMPDIR="$tmp/tmpdir" LIMA_HOME="$tmp/lima"
CPU_LIMIT=$(bash "$here/../lib/vm-census.sh" limit)
: > "$tmp/limactl.log"
printf "Now drawing from 'AC Power'\n" > "$tmp/ac"
printf "Now drawing from 'Battery Power'\n" > "$tmp/battery"
# Each arm's guest, for guest-quiet (run.sh runs it on the host here): its files under $tmp/vm-ARM/guest, read by
# the stand-ins for systemctl, journalctl and dpkg first on PATH. Its units start masked, as vm/provision.sh leaves
# them, unless the arm sets UNPROVISIONED.
STANDINS="$repo/lib/guest-quiet-standins"
export PATH="$STANDINS:$tmp/bin:$PATH" RC_AWAKE=1
failed=0
done="echo {} > ~/rc/out/summary.json"

expect() { # name, wanted exit, got exit, extra condition (0 = holds)
  if [ "$3" = "$2" ] && [ "$4" = 0 ]; then echo "ok   $1 (exit $3)"; else echo "FAIL $1: exit $3, wanted $2, condition $4"; failed=1; fi
}
# make_guest DIR: an arm's guest-quiet guest, once; its units masked unless UNPROVISIONED is set.
make_guest() {
  [ ! -e "$1" ] || return 0
  MF_GUEST_QUIET_ROOT="$1" python3 -I "$STANDINS/standin.py" make-guest
  [ -n "${UNPROVISIONED:-}" ] || MF_GUEST_QUIET_ROOT="$1" GQ_STANDIN_EVENTS=/dev/null \
    "$STANDINS/systemctl" mask apt-daily.timer apt-daily-upgrade.timer unattended-upgrades.service
}
# run ARM BENCH [run.sh args]: run.sh against a fresh fake VM home $tmp/vm-ARM.
# LIMIT, PMSET_LOG and BATT may be set by the caller.
run() {
  local arm=$1 bench=$2; shift 2
  mkdir -p "$tmp/vm-$arm"
  [ -e "$tmp/pmset-$arm" ] || : > "$tmp/pmset-$arm"
  make_guest "$tmp/vm-$arm/guest"
  MF_GUEST_QUIET_ROOT="$tmp/vm-$arm/guest" RC_TEST_VM="$tmp/vm-$arm" RC_TEST_BENCH="$bench" RC_TEST_PMSET_LOG="$tmp/pmset-$arm" \
    RC_TEST_PMSET_BATT="${BATT:-$tmp/ac}" RC_TEST_LIMIT_S="${LIMIT:-3600}" RC_TEST_POLL_S=1 \
    "$slice/run.sh" "$@" > "$tmp/out-$arm" 2>&1
}
# A bench command that appends a pmset-style Sleep entry dated now to $1.
sleep_entry() {
  echo "printf \"%s +0100 Sleep               \\tEntering Sleep state due to test\\n\" \"\$(date \"+%Y-%m-%d %H:%M:%S\")\" >> $1"
}
# True when no process of the bench's process group is left (allowing it 5 s to exit).
group_gone() {
  local pg; pg=$(cat "$1/rc/bench.pid" 2>/dev/null) || return 1
  [ -n "$pg" ] || return 1
  for _ in 1 2 3 4 5 6 7 8 9 10; do kill -0 -- "-$pg" 2>/dev/null || return 0; sleep 0.5; done
  return 1
}
# True when the arm's output is only in staging: rejected, but kept.
staged_only() { [ ! -e "$1/results-quick" ] && [ -e "$1/results-quick.incoming/host.txt" ]; }
staged_only_full() { [ ! -e "$1/results" ] && [ -e "$1/results.incoming/host.txt" ]; }
# Another virtual machine, started days ago, using a share of the census's CPU limit from now on.
other_vm() {
  echo "701 1789000000 $(perl -MTime::HiRes=time -e 'printf "%.3f", time') $(awk -v f="$1" -v l="$CPU_LIMIT" 'BEGIN { printf "%.6f", f * l }') 307200" >> "$tmp/vms"
}

# exit 2 for a stray test variable, before limactl is called at all
RC_TEST_PMSET_LOG=/dev/null "$slice/run.sh" --quick > "$tmp/out-stray" 2>&1
s=$?
grep -q "refusing to run: RC_TEST_PMSET_LOG set without RC_TEST_VM" "$tmp/out-stray" && [ ! -s "$tmp/limactl.log" ]
expect "test variable without RC_TEST_VM refused before the VM" 2 "$s" $?

# exit 2 for a full run on battery or with uncommitted changes; the control is
# a full run of the committed slice on mains power, whose host.txt names them
BATT="$tmp/battery" run battery "echo fake bench; $done"
s=$?
grep -q "needs mains power" "$tmp/out-battery" && [ ! -e "$tmp/vm-battery/rc" ]
expect "full run on battery refused before the VM" 2 "$s" $?
echo "# changed" >> "$slice/vm/bench.py"
run dirty "echo fake bench; $done"
s=$?
grep -q "needs a clean tree" "$tmp/out-dirty" && [ ! -e "$tmp/vm-dirty/rc" ]
expect "full run with uncommitted changes refused before the VM" 2 "$s" $?
git -C "$repo" checkout -q -- .
run clean "echo fake bench; $done"
s=$?
host="$tmp/vm-clean/results/host.txt"
hash=$(sed -n 's/^source hash .*: //p' "$host")
grep -q "^source commit: $(git -C "$repo" rev-parse HEAD)$" "$host" &&
  grep -q "^uncommitted changes under slice/ and in ../lib/vm-census.sh, ../lib/guest-quiet.sh and ../lib/guest-quiet.py at start: 0$" "$host" &&
  [ ${#hash} = 64 ] && grep -q "^guest hash before the bench: $hash$" "$host" &&
  grep -q "^guest hash after the bench:  $hash$" "$host" &&
  grep -q "^guest package state from the measurement's start to its end (.*): unchanged$" "$host" &&
  grep -q "fake bench" "$tmp/vm-clean/results/console.log" && [ ! -e "$tmp/vm-clean/results.incoming" ]
expect "control: committed full run on mains power accepted, commit and hash recorded" 0 "$s" $?
# The kept output under rejected/ and superseded/ is neither hashed nor copied in: a committed change to a REASON.txt
# there leaves the source hash as it was, and the VM gets neither directory. A change to the code changes the hash.
for d in rejected superseded; do
  f=$(cd "$slice" && git ls-files -- "$d/*/REASON.txt")
  echo "# changed" >> "$slice/${f%%$'\n'*}"
done
git -C "$repo" -c user.name=test -c user.email=test@example.invalid commit -qam archive
run archive "echo fake bench; $done"
s=$?
c=1
if [ "$(sed -n 's/^source hash .*: //p' "$tmp/vm-archive/results/host.txt")" = "$hash" ] &&
  [ -e "$tmp/vm-archive/rc/code/vm/bench.py" ] && [ ! -e "$tmp/vm-archive/rc/code/rejected" ] &&
  [ ! -e "$tmp/vm-archive/rc/code/superseded" ]; then c=0; fi
expect "kept output under rejected/ and superseded/ is neither in the source hash nor copied in" 0 "$s" "$c"
echo "# changed" >> "$slice/vm/analysis.py"
git -C "$repo" -c user.name=test -c user.email=test@example.invalid commit -qam code
run code "echo fake bench; $done"
s=$?
c=1
if [ "$(sed -n 's/^source hash .*: //p' "$tmp/vm-code/results/host.txt")" != "$hash" ]; then c=0; fi
expect "control: a committed change to the code changes the source hash" 0 "$s" "$c"
git -C "$repo" reset -q --hard HEAD~2

# exit 3, and the control without the sleep entry
run sleep "$(sleep_entry "$tmp/pmset-sleep"); sleep 1; echo fake bench; $done" --quick
s=$?
staged_only "$tmp/vm-sleep" && grep -q "Entering Sleep state due to test" "$tmp/vm-sleep/results-quick.incoming/host.txt"
expect "host sleep during the run rejected, output only in staging" 3 "$s" $?
run none "sleep 1; echo fake bench; $done" --quick
s=$?
grep -q "fake bench" "$tmp/vm-none/results-quick/console.log" && [ ! -e "$tmp/vm-none/results-quick.incoming" ]
expect "control: no sleep, output accepted" 0 "$s" $?

# exit 4, its control inside a longer limit, and exit 3 when a sleep accompanies the passed limit
LIMIT=2 run over "sleep 30" --quick
s=$?
staged_only "$tmp/vm-over" && grep -q "did not finish within 2s" "$tmp/out-over" && group_gone "$tmp/vm-over"
expect "bench past the time limit stopped, its processes gone, output only in staging" 4 "$s" $?
LIMIT=30 run within "sleep 3; $done" --quick
s=$?
grep -qx 0 "$tmp/vm-within/results-quick/exit-status"
expect "control: bench within the limit accepted" 0 "$s" $?
LIMIT=2 run over-slept "$(sleep_entry "$tmp/pmset-over-slept"); sleep 30" --quick
s=$?
staged_only "$tmp/vm-over-slept" && grep -q "the host slept" "$tmp/out-over-slept" && group_gone "$tmp/vm-over-slept"
expect "limit passed during a host sleep reported as the sleep" 3 "$s" $?

# exit 5: the bench changes the code it runs from (control: the arms above)
run tamper "echo x >> ~/rc/code/vm/analysis.py; $done" --quick
s=$?
staged_only "$tmp/vm-tamper" && grep -q "changed during the bench" "$tmp/out-tamper"
expect "code in the VM changed during the bench rejected" 5 "$s" $?

# exit 11 and 12: guest-quiet (../lib/guest-quiet.sh). The guest is read before the bench starts and again after it
# ends (control: the order arm); a guest whose units are not masked runs no bench; a package change under the bench
# rejects a full run and a quick one.
events="$tmp/order-events"
GQ_STANDIN_EVENTS="$events" run order "echo bench >> $events; $done" --quick
s=$?
first_bench=$(grep -n '^bench$' "$events" | cut -d: -f1)
[ -n "$first_bench" ] && [ "$first_bench" -gt 1 ] && [ "$(wc -l < "$events")" -gt "$first_bench" ] &&
  grep -q "^guest package state from the measurement's start to its end (.*): unchanged$" \
    "$tmp/vm-order/results-quick/host.txt"
expect "control: the guest's package state taken before the bench and compared after it, unchanged" 0 "$s" $?
UNPROVISIONED=1 run unmasked "echo bench > ~/bench-ran; $done" --quick
s=$?
grep -q "the guest is not quiet as the bench is to start, so nothing was run:" "$tmp/out-unmasked" &&
  grep -qx "not_masked apt-daily.timer" "$tmp/out-unmasked" && [ ! -e "$tmp/vm-unmasked/bench-ran" ] &&
  [ ! -e "$tmp/vm-unmasked/results-quick" ] && [ ! -e "$tmp/vm-unmasked/results-quick.incoming" ]
expect "guest with its package jobs not masked runs no bench" 11 "$s" $?
run upgraded "python3 -I $STANDINS/standin.py change dpkg; echo fake bench; $done"
s=$?
staged_only_full "$tmp/vm-upgraded" && grep -qx "packages_changed" "$tmp/out-upgraded" &&
  grep -q "^guest package state .*: changed or not read: packages_changed$" "$tmp/vm-upgraded/results.incoming/host.txt"
expect "full run whose guest packages changed under the bench rejected, output only in staging" 12 "$s" $?
run upgraded-quick "python3 -I $STANDINS/standin.py change unattended; echo fake bench; $done" --quick
s=$?
staged_only "$tmp/vm-upgraded-quick" &&
  grep -qx "apt_log_changed /var/log/unattended-upgrades/unattended-upgrades.log" "$tmp/out-upgraded-quick"
expect "quick run whose guest ran an unattended upgrade under the bench rejected" 12 "$s" $?

# exit 8: a file in the output that the copy out of the VM cannot read
run uncopied "$done; echo x > ~/rc/out/locked; chmod 000 ~/rc/out/locked" --quick
s=$?
staged_only "$tmp/vm-uncopied" && grep -q "could not be copied" "$tmp/out-uncopied"
expect "output that cannot be copied out of the VM rejected" 8 "$s" $?

# exit 7: a crash, by its exit status or by a missing summary.json; the
# results of an earlier run stay. The control: a failed check is a result.
for arm in crash crash-no-summary; do
  mkdir -p "$tmp/vm-$arm/results-quick" && : > "$tmp/vm-$arm/results-quick/earlier"
done
run crash "echo fake bench; (exit 3)" --quick
s=$?
[ -e "$tmp/vm-crash/results-quick/earlier" ] && [ -e "$tmp/vm-crash/results-quick.incoming/host.txt" ] &&
  grep -q "did not finish (exit 3, summary.json missing)" "$tmp/out-crash"
expect "crashed bench rejected, earlier results kept" 7 "$s" $?
run crash-no-summary "echo fake bench; (exit 1)" --quick
s=$?
[ -e "$tmp/vm-crash-no-summary/results-quick/earlier" ] && grep -q "exit 1, summary.json missing" "$tmp/out-crash-no-summary"
expect "exit 1 without summary.json rejected as a crash, earlier results kept" 7 "$s" $?
run check-failed "echo fake bench; $done; (exit 1)" --quick
s=$?
grep -qx 1 "$tmp/vm-check-failed/results-quick/exit-status" && [ ! -e "$tmp/vm-check-failed/results-quick.incoming" ]
expect "control: a failed check with summary.json accepted" 1 "$s" $?

# exit 6: the local user's name in a file, inside an archive, inside an
# archive in a subdirectory, and at the start of an archive too large for one
# pipe buffer (a reader that stops at the first match ends tar with SIGPIPE).
run user "$done; id -un > ~/rc/out/who.txt" --quick
s=$?
staged_only "$tmp/vm-user" && grep -q "time zone; output kept in results-quick.incoming/, not in results-quick/: ./who.txt$" "$tmp/out-user"
expect "output naming the local user rejected" 6 "$s" $?
run user-tar "$done; mkdir ~/w && id -un > ~/w/who.txt && tar -C ~/w -czf ~/rc/out/recordings.tar.gz who.txt" --quick
s=$?
staged_only "$tmp/vm-user-tar" && grep -q ": ./recordings.tar.gz$" "$tmp/out-user-tar"
expect "output naming the local user inside an archive rejected" 6 "$s" $?
run user-subtar "$done; mkdir ~/w ~/rc/out/sub && id -un > ~/w/who.txt && tar -C ~/w -czf ~/rc/out/sub/x.tar.gz who.txt" --quick
s=$?
staged_only "$tmp/vm-user-subtar" && grep -q ": ./sub/x.tar.gz$" "$tmp/out-user-subtar"
expect "output naming the local user inside an archive in a subdirectory rejected" 6 "$s" $?
run user-bigtar "$done; mkdir ~/w && id -un > ~/w/who.txt && head -c 8000000 /dev/urandom > ~/w/big && tar -C ~/w -czf ~/rc/out/recordings.tar.gz who.txt big" --quick
s=$?
staged_only "$tmp/vm-user-bigtar" && grep -q ": ./recordings.tar.gz$" "$tmp/out-user-bigtar"
expect "output naming the local user at the start of an 8 MB archive rejected" 6 "$s" $?
run user-badtar "$done; echo not gzip > ~/rc/out/recordings.tar.gz" --quick
s=$?
staged_only "$tmp/vm-user-badtar" && grep -q ": ./recordings.tar.gz (unreadable)$" "$tmp/out-user-badtar"
expect "unreadable archive rejected as possibly naming the local user" 6 "$s" $?
# A compressed file that is not a tar archive (bench.py's runs.jsonl.gz) is
# searched decompressed too, and one that cannot be read counts as naming them.
run user-gz "$done; id -un > ~/rc/out/runs.jsonl && gzip -n ~/rc/out/runs.jsonl" --quick
s=$?
staged_only "$tmp/vm-user-gz" && grep -q ": ./runs.jsonl.gz$" "$tmp/out-user-gz"
expect "output naming the local user inside a compressed file rejected" 6 "$s" $?
run user-badgz "$done; echo not gzip > ~/rc/out/runs.jsonl.gz" --quick
s=$?
staged_only "$tmp/vm-user-badgz" && grep -q ": ./runs.jsonl.gz (unreadable)$" "$tmp/out-user-badgz"
expect "unreadable compressed file rejected as possibly naming the local user" 6 "$s" $?
run clean-gz "$done; echo {} > ~/rc/out/runs.jsonl && gzip -n ~/rc/out/runs.jsonl" --quick
s=$?
c=1
if [ -e "$tmp/vm-clean-gz/results-quick/runs.jsonl.gz" ] && [ ! -e "$tmp/vm-clean-gz/results-quick.incoming" ]; then c=0; fi
expect "control: a compressed file naming neither accepted" 0 "$s" "$c"
# The search is by bytes: the name after a byte that is not valid UTF-8 (a
# cp1252 e-acute) is found under a UTF-8 locale too, in a file and in a .gz,
# where a search by characters would find no match after the byte.
printf '{"e":"caf\351"} %s\n' "$(id -un)" > "$tmp/user-after-byte"
LC_ALL=en_US.UTF-8 run user-utf8 "$done; cat $tmp/user-after-byte > ~/rc/out/who.txt" --quick
s=$?
staged_only "$tmp/vm-user-utf8" && grep -q "time zone; output kept in results-quick.incoming/, not in results-quick/: ./who.txt$" "$tmp/out-user-utf8"
expect "output naming the local user after a byte that is not valid UTF-8 rejected, in a UTF-8 locale" 6 "$s" $?
LC_ALL=en_US.UTF-8 run user-utf8-gz "$done; cat $tmp/user-after-byte > ~/rc/out/runs.jsonl && gzip -n ~/rc/out/runs.jsonl" --quick
s=$?
staged_only "$tmp/vm-user-utf8-gz" && grep -q ": ./runs.jsonl.gz$" "$tmp/out-user-utf8-gz"
expect "output naming the local user after a byte that is not valid UTF-8 inside a compressed file rejected, in a UTF-8 locale" 6 "$s" $?

# exit 6 also for the host's time zone name, whole or its city part alone in
# another case, in a file or inside an archive; a UTC offset is accepted
# (control). A host in UTC has no zone name, so these arms need another zone.
# The bench commands read the names from files: RC_TEST_BENCH takes no single
# quotes, and this keeps the names out of the commands run.sh logs.
zone=$(readlink /etc/localtime | sed 's|.*zoneinfo/||')
printf '%s\n' "$zone" > "$tmp/zone-name"
printf '%s\n' "${zone##*/}" | tr '[:lower:]' '[:upper:]' > "$tmp/zone-city"
case "$zone" in
  "" | UTC | Etc/UTC) echo "FAIL the zone arms need a host time zone other than UTC"; failed=1 ;;
  *)
    run zone "$done; cat $tmp/zone-name > ~/rc/out/versions.txt" --quick
    s=$?
    staged_only "$tmp/vm-zone" && grep -q "time zone; output kept in results-quick.incoming/, not in results-quick/: ./versions.txt$" "$tmp/out-zone"
    expect "output naming the host's time zone rejected" 6 "$s" $?
    run zone-city "$done; cat $tmp/zone-city > ~/rc/out/versions.txt" --quick
    s=$?
    staged_only "$tmp/vm-zone-city" && grep -q ": ./versions.txt$" "$tmp/out-zone-city"
    expect "output naming only the city of the host's time zone, in another case, rejected" 6 "$s" $?
    run zone-tar "$done; mkdir ~/w && cp $tmp/zone-name ~/w/pg.jsonl && tar -C ~/w -czf ~/rc/out/recordings.tar.gz pg.jsonl" --quick
    s=$?
    staged_only "$tmp/vm-zone-tar" && grep -q ": ./recordings.tar.gz$" "$tmp/out-zone-tar"
    expect "output naming the host's time zone inside an archive rejected" 6 "$s" $?
    run zone-offset "$done; date +%z > ~/rc/out/versions.txt; echo TimeZone UTC >> ~/rc/out/versions.txt" --quick
    s=$?
    c=1
    if [ -e "$tmp/vm-zone-offset/results-quick/versions.txt" ] && [ ! -e "$tmp/vm-zone-offset/results-quick.incoming" ]; then c=0; fi
    expect "control: a UTC offset and the UTC zone accepted" 0 "$s" "$c" ;;
esac

# The recordings archive as bench.py writes it (tarfile.add), where the user's
# name is only in the member headers' owner fields: without bench.py's filter
# it is rejected; with it (control) accepted. bench.py is imported behind a
# stand-in psycopg2, which the host lacks.
mkdir "$tmp/py" && : > "$tmp/py/psycopg2.py"
cat > "$tmp/archive.py" <<EOF
import sys, tarfile
sys.path[:0] = ["$tmp/py", "$slice/vm"]
import bench
src, out, owner = sys.argv[1], sys.argv[2], sys.argv[3]
with tarfile.open(out, "w:gz") as t:
    t.add(src, arcname="rec0", filter=None if owner == "owner" else bench.anonymous)
EOF
rec="mkdir -p ~/w/rec0 && echo calls > ~/w/rec0/calls.jsonl && python3 -I $tmp/archive.py ~/w/rec0 ~/rc/out/recordings.tar.gz"
run user-owner "$done; $rec owner" --quick
s=$?
staged_only "$tmp/vm-user-owner" && grep -q ": ./recordings.tar.gz$" "$tmp/out-user-owner"
expect "archive naming the local user only as member owner rejected" 6 "$s" $?
run anonymous "$done; $rec anonymous" --quick
s=$?
c=1
if [ -e "$tmp/vm-anonymous/results-quick/recordings.tar.gz" ] && [ ! -e "$tmp/vm-anonymous/results-quick.incoming" ]; then c=0; fi
expect "control: the same archive with bench.py's owner filter accepted" 0 "$s" "$c"

# The census of the Virtualization.framework VMs. Loads are shares of its
# limit far enough from it (0.3, 3) that CPU times in hundredths of a second,
# over the runs of a few seconds here, cannot move them across it. Another
# machine running from the start, idle: accepted; host.txt names it only by
# number and records the helper's hash.
# names_pid FILE: FILE holds one of the stand-in process ids (701, 500) as a
# number of its own, not as digits inside a hash or a figure.
names_pid() { grep -Eq "(^|[^0-9A-Za-z.:])(701|500)([^0-9A-Za-z.:]|$)" "$1"; }
printf 'source commit: 3fa701bc500e\n  other VM 1 0.701 core 500.5 MiB\n' > "$tmp/pid-hash"
printf '  other VM pid 701 started\n' > "$tmp/pid-named"
! names_pid "$tmp/pid-hash" && names_pid "$tmp/pid-named"
expect "control: the anonymity check ignores 701 and 500 inside a hash or a figure, and finds pid 701" 0 0 $?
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
run census-and-user "sleep 2; $done; id -un > ~/rc/out/who.txt"
s=$?
grep -q "the output names the local user" "$tmp/out-census-and-user"
expect "output naming the user beside a busy virtual machine reported as naming the user" 6 "$s" $?
# A machine that starts during the run, idle, after the bench has ended: only
# the census at the end can see it. The guest hash taken after the bench (its
# sha256sum, here a stand-in for this arm) starts it.
: > "$tmp/vms"
mkdir "$tmp/newvm-bin"
printf '#!/bin/sh\nif [ -e "%s/vm-census-new-vm/rc/out/exit-status" ] && [ ! -e "%s/newvm-started" ]; then\n  : > "%s/newvm-started"; echo "702 $(date +%%s) $(date +%%s) 0 102400" >> "%s/vms"\nfi\nexec /sbin/sha256sum "$@"\n' \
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
printf '#!/bin/sh\nif [ -e "%s/vm-census-bench-start/rc/out" ] && [ ! -e "%s/vm-census-bench-start/rc/out/exit-status" ]; then\n  echo census >> "%s/benchstart-order"; : > "%s/benchstart-seen"\nfi\nexec "%s/bin/ps" "$@"\n' \
  "$tmp" "$tmp" "$tmp" "$tmp" "$tmp" > "$tmp/benchstart-bin/ps"
printf '#!/bin/sh\necho sleep >> "%s/benchstart-order"\nexec /bin/sleep "$@"\n' "$tmp" > "$tmp/benchstart-bin/sleep"
chmod +x "$tmp/benchstart-bin/ps" "$tmp/benchstart-bin/sleep"
PATH="$tmp/benchstart-bin:$PATH" run census-bench-start "while [ ! -e $tmp/benchstart-seen ]; do /bin/sleep 0.1; done; $done"
s=$?
first=$(head -n 1 "$tmp/benchstart-order")
grep -qx census <<<"$first"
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
  [ ! -e "$tmp/vm-census-failed-start/rc" ]
expect "full run whose first census fails refused before the VM" 2 "$s" $?
# The census helper is part of what a full run needs committed
echo "# changed" >> "$repo/lib/vm-census.sh"
run dirty-census "echo fake bench; $done"
s=$?
git -C "$repo" checkout -q -- .
grep -q "needs a clean tree" "$tmp/out-dirty-census" && grep -q "lib/vm-census.sh" "$tmp/out-dirty-census" &&
  [ ! -e "$tmp/vm-dirty-census/rc" ]
expect "full run with an uncommitted change to the census helper refused before the VM" 2 "$s" $?

# Lima's list of machines. A limactl whose list -q writes the slice's machine
# first and then more than a pipe holds, dying of SIGPIPE once its reader has
# gone, as Go's limactl does (awk, by exec, does the same): a reader that stops
# at the first match would see the list fail and create the machine, which the
# stand-in refuses (exit 1) and the limactl log below shows. And a limactl
# whose list -q fails: the run is refused before the VM.
mkdir "$tmp/lima-pipe-bin" "$tmp/lima-fail-bin"
printf '#!/bin/sh\nif [ "$*" = "list -q" ]; then\n  echo "$*" >> "%s/limactl.log"\n  exec awk '"'"'BEGIN { print "mf-replay-concurrency"; for (i = 0; i < 100000; i++) print "other-machine-" i }'"'"'\nfi\nexec "%s/bin/limactl" "$@"\n' \
  "$tmp" "$tmp" > "$tmp/lima-pipe-bin/limactl"
printf '#!/bin/sh\nif [ "$*" = "list -q" ]; then echo "$*" >> "%s/limactl.log"; echo "limactl: stand-in failure" >&2; exit 1; fi\nexec "%s/bin/limactl" "$@"\n' \
  "$tmp" "$tmp" > "$tmp/lima-fail-bin/limactl"
chmod +x "$tmp/lima-pipe-bin/limactl" "$tmp/lima-fail-bin/limactl"
# The stand-in is a fair adversary: a reader that leaves after the first line kills it.
"$tmp/lima-pipe-bin/limactl" list -q | head -n 1 > /dev/null
killed=${PIPESTATUS[0]}
PATH="$tmp/lima-pipe-bin:$PATH" run lima-long-list "echo fake bench; $done" --quick
s=$?
[ "$killed" != 0 ] && grep -q "fake bench" "$tmp/vm-lima-long-list/results-quick/console.log"
expect "control: a machine listed first by a limactl then killed by SIGPIPE is found, not created" 0 "$s" $?
PATH="$tmp/lima-fail-bin:$PATH" run lima-list-failed "echo fake bench; $done" --quick
s=$?
grep -q "refusing to run: limactl list failed" "$tmp/out-lima-list-failed" && [ ! -e "$tmp/vm-lima-list-failed/rc" ]
expect "run whose limactl list fails refused before the VM, no machine created" 2 "$s" $?

# A run stopped by a signal (SIGTERM to run.sh alone, as kill sends it) while
# a census sample is in progress: no process of the sample may outlive run.sh,
# and run.sh still removes its samples file. The bench sets the census's ps
# stand-in to take about 3 s and to note its own pid and the census helper's,
# so the slow sample is one taken after the bench started; the signal comes
# once one is under way.
: > "$tmp/slow-pids"
mkdir -p "$tmp/vm-signalled"; : > "$tmp/pmset-signalled"
make_guest "$tmp/vm-signalled/guest"
MF_GUEST_QUIET_ROOT="$tmp/vm-signalled/guest" RC_TEST_VM="$tmp/vm-signalled" RC_TEST_BENCH="touch $tmp/psslow; $done" RC_TEST_PMSET_LOG="$tmp/pmset-signalled" \
  RC_TEST_PMSET_BATT="$tmp/ac" RC_TEST_LIMIT_S=3600 RC_TEST_POLL_S=1 \
  "$slice/run.sh" --quick > "$tmp/out-signalled" 2>&1 &
rp=$!
for _ in $(seq 100); do [ ! -s "$tmp/slow-pids" ] || break; sleep 0.1; done
sampling=1; [ -s "$tmp/slow-pids" ] && sampling=0
kill -TERM "$rp"
wait "$rp"
s=$?
left=$(while read -r p; do if kill -0 "$p" 2>/dev/null; then echo "$p"; fi; done < "$tmp/slow-pids")
c=1
if [ "$sampling" = 0 ] && [ -z "$left" ] && [ -z "$(find "$tmp/tmpdir" -name 'mf-replay-concurrency-census.*')" ]; then c=0; fi
[ -z "$left" ] || echo "     left after run.sh ended: $(/bin/ps -o pid=,command= -p "$(echo "$left" | paste -sd, -)" | tr '\n' ';')"
expect "run.sh stopped by SIGTERM during a census sample leaves no process of the sample" 143 "$s" "$c"
rm -f "$tmp/psslow"
# Whatever was left ends within its 3 s, before the checks below.
for _ in $(seq 50); do [ -n "$(while read -r p; do kill -0 "$p" 2>/dev/null && echo "$p"; done < "$tmp/slow-pids")" ] || break; sleep 0.1; done

# No run may leave its census samples behind.
if [ -n "$(find "$tmp/tmpdir" -mindepth 1)" ]; then
  echo "FAIL census samples left behind:"; ls -A "$tmp/tmpdir"
  failed=1
fi

# No arm may have asked limactl for more than its list and version.
if grep -vqE '^(list|--version)( |$)' "$tmp/limactl.log"; then
  echo "FAIL limactl was asked for more than list and --version:"; grep -vE '^(list|--version)( |$)' "$tmp/limactl.log"
  failed=1
fi
exit $failed
