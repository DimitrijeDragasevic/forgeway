#!/usr/bin/env bash
# Fork-filesystems measurement. Runs everything inside the Lima VM
# mf-fork-filesystems (created from lima.yaml on first use, reused after, with
# its four data disks from vm/disks.conf) and brings the raw output back.
# Nothing is installed on the host and no host directory is mounted in the VM:
# the tracked files go in and the results come out through limactl shell.
#
#   run.sh           full run: pgbench-1gb, 5 repetitions (time limit 5 hours) -> results/
#   run.sh --quick   every unit on a small subject, 2 repetitions (limit 40 min) -> results-quick/
#
# Either form works from any directory. The VM is stopped when the script ends,
# whether it succeeds or not (an interrupt or a TERM included).
#
# Exit status: the bench's (0, or 1 when a check of vm/check.py failed);
# 2 refused before the VM is started (a stray test variable, a full run off
# mains power, with uncommitted changes, or whose first census of the host's
# virtual machines failed; lima.yaml and vm/disks.conf naming different disks;
# a VM or a data disk whose shape is not the one asked for; limactl or jq
# missing); 10 the provisioning in the VM or one of its checks of ZFS, XFS and
# Btrfs failed, so nothing was measured; 11 the guest's automatic package jobs
# could not be masked, or the guest was not quiet as the bench was to start
# (../lib/README.md, "guest-quiet"), so nothing was measured; 3 the host slept
# during the run, or pmset -g log could not be read; 12 the guest's package
# state changed during the bench or could not be read (any run, a quick one
# too); 4 the bench passed the time limit; 5 the code in the VM is not the code hashed on the
# host, before or after the bench; 8 the output could not be copied out of the
# VM; 7 the bench did not finish (an exit status other than 0 or 1, or no
# summary.json); 6 the output names the local user; 9 (a full run only) the
# census found a virtual machine new since the start, the other virtual
# machines over its CPU limit, or a census sample that failed. When more than
# one of 3 to 9 and 12 applies, the first in the order 3, 12, 4, 5, 8, 7, 6, 9
# is given. With 3 to 9 and 12 the output is kept in results*.incoming/, not results*/.
set -euo pipefail
SELF="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"
HERE=$(dirname "$SELF")
cd "$HERE"

# For test/exits.sh only, which runs the host side against a stand-in limactl:
# FF_TEST_VM is a directory that stands in for the VM's home (and holds the
# results), FF_TEST_BENCH and FF_TEST_PROVISION replace the bench and the
# provisioning commands (no single quotes), FF_TEST_PMSET_LOG and
# FF_TEST_PMSET_BATT files replace the output of pmset -g log and pmset -g
# batt, FF_TEST_LIMIT_S the time limit and FF_TEST_POLL_S the polling
# interval. A real run must not have its checks changed by a stray variable,
# so any of them without FF_TEST_VM is refused.
stray=$(compgen -e | grep '^FF_TEST_' || true)
if [ -z "${FF_TEST_VM:-}" ] && [ -n "$stray" ]; then
  echo "refusing to run: $(echo "$stray" | tr '\n' ' ')set without FF_TEST_VM; these variables are for test/exits.sh only" >&2
  exit 2
fi

# Keep the host awake: while the host sleeps the VM is paused.
if [ -z "${FF_AWAKE:-}" ] && command -v caffeinate >/dev/null; then
  FF_AWAKE=1 exec caffeinate -i "$SELF" "$@"
fi

VM=mf-fork-filesystems
QUICK=
DEST=results
LIMIT_S=18000 # the bench is abandoned after this long
case "${1:-}" in
  "") ;;
  --quick) QUICK=--quick DEST=results-quick LIMIT_S=2400 ;;
  *) echo "usage: $0 [--quick]" >&2; exit 2 ;;
esac
DEST="$HERE/$DEST"

FAKE=${FF_TEST_VM:-}
LIMIT_S=${FF_TEST_LIMIT_S:-$LIMIT_S}
POLL_S=${FF_TEST_POLL_S:-15}
BENCH=${FF_TEST_BENCH:-"python3 -I ~/ff/code/vm/bench.py ~/ff/out"}
PROVISION=${FF_TEST_PROVISION:-"bash ~/ff/code/vm/provision.sh"}
for tool in limactl jq; do
  command -v "$tool" >/dev/null || { echo "refusing to run: $tool not found" >&2; exit 2; }
done

# The battery's id is a hardware serial: it is dropped before anything is written.
batt() {
  { if [ -n "${FF_TEST_PMSET_BATT:-}" ]; then cat "$FF_TEST_PMSET_BATT"; else pmset -g batt; fi; } 2>/dev/null |
    sed -E 's/\(id=[0-9]+\)/(id removed)/'
}
pmlog() { if [ -n "${FF_TEST_PMSET_LOG:-}" ]; then cat "$FF_TEST_PMSET_LOG"; else pmset -g log; fi; }

# A Mac on battery that has idle-slept keeps returning to sleep, so a full run
# starts only on mains power.
POWER_START=$(batt || true)
if [ -z "$QUICK" ] && [[ $(head -1 <<<"$POWER_START") != *"'AC Power'"* ]]; then
  echo "refusing to run: a full run needs mains power; pmset says: $(head -1 <<<"$POWER_START")" >&2
  exit 2
fi

# Which code makes the run: the commit, the number of uncommitted changes under
# this directory and in the census helper (git status: changed and untracked
# files, not ignored ones; a full run needs 0, so its results name a commit),
# and one SHA-256 over every tracked file of this directory outside results/
# and README.md. Only those files are copied in: the README describes the
# method and is not run. The census helper runs on the host and judges the
# host, not the bench, so it is not in the hash; host.txt records its own. The
# guest-quiet helper below runs in the guest in every run but lives in ../lib:
# a full run needs it committed too, and host.txt records its two hashes.
CENSUS=$HERE/../lib/vm-census.sh
# shellcheck source=../lib/guest-quiet.sh
. "$HERE/../lib/guest-quiet.sh"
tracked() { git -C "$HERE" ls-files -z -- . ':!results' ':!README.md'; }
SRC_COMMIT=$(git -C "$HERE" rev-parse HEAD)
SRC_DIRTY=$(git -C "$HERE" status --porcelain -- . ../lib/vm-census.sh ../lib/guest-quiet.sh ../lib/guest-quiet.py | wc -l | tr -d ' ')
SRC_HASH=$(tracked | (cd "$HERE" && xargs -0 shasum -a 256) | shasum -a 256 | cut -d' ' -f1)
if [ -z "$QUICK" ] && [ "$SRC_DIRTY" != 0 ]; then
  echo "refusing to run: a full run needs a clean tree; uncommitted changes under ${HERE##*/}/ or in ../lib/vm-census.sh, ../lib/guest-quiet.sh or ../lib/guest-quiet.py:" >&2
  git -C "$HERE" status --short -- . ../lib/vm-census.sh ../lib/guest-quiet.sh ../lib/guest-quiet.py >&2
  exit 2
fi

# The census of the Virtualization.framework VMs on the host, Colima's and
# Docker Desktop's included (../lib/README.md): its first sample now, before
# the VM starts, then one when the bench starts, one at each poll and one at
# the end. The samples hold process ids, so they stay in a file of their own
# outside the output, deleted at exit; their anonymous report goes to host.txt.
CENSUS_SAMPLES=$(mktemp "${TMPDIR:-/tmp}/mf-fork-filesystems-census.XXXXXX")
trap 'rm -f "$CENSUS_SAMPLES"' EXIT
# An interrupt or a TERM ends the script through its EXIT trap, so the VM is stopped then too.
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
if ! "$CENSUS" sample "$VM" > "$CENSUS_SAMPLES"; then
  if [ -z "$QUICK" ]; then
    echo "refusing to run: the census of the host's virtual machines failed ($(sed 's/^.* failed //' "$CENSUS_SAMPLES")), so it cannot show what runs beside the bench" >&2
    exit 2
  fi
  echo "note: the census of the host's virtual machines failed at the start" >&2
fi
# Appends one census sample to CENSUS_SAMPLES, whole. A helper that exits non-zero without printing its own "failed"
# line (killed, or aborted before it printed) leaves a blank or partial line that the judge would skip, joining the
# intervals either side of it; a failed line in the helper's format is appended then, so the judge counts a failed sample.
census() {
  local c rc=0
  c=$("$CENSUS" sample "$VM" 2>&1) || rc=$?
  if [ "$rc" -ne 0 ] && ! grep -q '^census [^ ]* [^ ]* [^ ]* failed' <<<"$c"; then
    c+="${c:+$'\n'}census $(date +%s) $(date '+%Y-%m-%d %H:%M:%S') failed sample aborted, exit $rc"
  fi
  printf '%s\n' "$c" >> "$CENSUS_SAMPLES"
}

# The machine's shape, as lima.yaml asks for it and as limactl list gives it:
# CPUs, memory and root disk in bytes, VM type, architecture, plain mode, and
# the additional disks in order. run.sh does not change or delete a machine or
# a disk, so one of another shape refuses the run.
yaml_shape() {
  awk 'function b(v) { return v ~ /^[0-9]+GiB$/ ? sprintf("%.0f", int(v) * 1073741824) : "unreadable" }
       /^[^ #-]/ {inside = ($1 == "additionalDisks:")}
       /^cpus:/ {c = $2} /^memory:/ {m = b($2)} /^disk:/ {d = b($2)}
       /^vmType:/ {t = $2} /^arch:/ {a = $2} /^plain:/ {p = $2}
       inside && /^- name:/ {n = n $3 ","}
       END {print c, m, d, t, a, p, n}' "$1"
}
conf_disks() { awk '!/^#/ && NF == 3 {printf "%s,", $2}' "$HERE/vm/disks.conf"; }
WANT=$(yaml_shape "$HERE/lima.yaml")
if [ "${WANT##* }" != "$(conf_disks)" ]; then
  echo "refusing to run: lima.yaml names the disks ${WANT##* } but vm/disks.conf $(conf_disks)" >&2
  exit 2
fi
shape_check() {
  local have
  have=$(limactl list --format '{{.CPUs}} {{.Memory}} {{.Disk}} {{.VMType}} {{.Arch}} {{.Config.Plain}} {{range .Config.AdditionalDisks}}{{.Name}},{{end}}' "$VM" 2>/dev/null) || have=unreadable
  if [ "$have" != "$WANT" ]; then
    echo "refusing to run: $VM has cpus, memory and disk (bytes), VM type, arch, plain and disks '$have', but lima.yaml asks for '$WANT'" >&2
    echo "run.sh does not change or delete a machine; to have the next run make it again: limactl delete $VM" >&2
    exit 2
  fi
}
# Each data disk exists with its size in vm/disks.conf, raw, used by no other
# machine; a missing one is made.
disk_check() {
  local name gib have
  while read -r _ name gib; do
    have=$(limactl disk ls --json 2>/dev/null |
      jq -r --arg n "$name" 'select(.name == $n) | "\(.size) \(.format) \(if (.instance // "") == "" then "-" else .instance end)"') || {
      echo "refusing to run: limactl disk ls --json could not be read" >&2; exit 2; }
    if [ -z "$have" ]; then
      limactl disk create "$name" --size "${gib}GiB" --format raw --tty=false
      continue
    fi
    case "$have" in
      "$((gib * 1073741824)) raw -" | "$((gib * 1073741824)) raw $VM") ;;
      *)
        echo "refusing to run: the disk $name has size, format and machine '$have', but vm/disks.conf asks for $((gib * 1073741824)) raw, used by $VM or none" >&2
        echo "run.sh does not change or delete a disk; to have the next run make it again: limactl disk delete $name" >&2
        exit 2 ;;
    esac
  done < <(awk '!/^#/ && NF == 3' "$HERE/vm/disks.conf")
}

# The listing is read whole before it is searched: under pipefail, grep -q
# leaving at its first match would let limactl die of SIGPIPE on its next line,
# and the machine would be taken as missing and created again.
if ! machine_names=$(limactl list -q 2>/dev/null); then
  echo "refusing to run: limactl list -q failed, so whether $VM exists is unknown" >&2
  exit 2
fi
if grep -qx "$VM" <<<"$machine_names"; then
  shape_check
  disk_check
else
  disk_check
  limactl create --name="$VM" --tty=false "$HERE/lima.yaml"
  shape_check
fi
trap 'rm -f "$CENSUS_SAMPLES"; limactl stop "$VM" >/dev/null 2>&1 || true' EXIT
if [ "$(limactl list --format '{{.Status}}' "$VM")" != Running ]; then
  limactl start --tty=false "$VM"
fi
in_vm() { limactl shell --workdir=/ "$VM" bash -c "$1"; }
# Its arguments as root in the VM, standard input passed through: for guest-quiet,
# whose arguments hold no spaces or quotes.
as_root_in_vm() { in_vm "sudo -n $*"; }
[ -z "$FAKE" ] || DEST="$FAKE/$(basename "$DEST")"

# Lima's machines: those named mf-* with their state, and only a count of the
# others, so no other machine's name, and no directory (which holds the user
# name), reaches the results.
machines() {
  limactl list --format '{{.Name}} {{.Status}} {{.VMType}} {{.Arch}} cpus={{.CPUs}} memory={{.Memory}}' 2>/dev/null |
    awk '$1 ~ /^mf-/ {print; next} {n++; if ($2 == "Running") r++}
         END {printf "other Lima machines (not named mf-*): %d, of which %d Running\n", n, r}'
}
START=$(date '+%Y-%m-%d %H:%M:%S')
VMS_START=$(machines || true)

# The tracked files go to ~/ff/code with no extended attributes, macOS
# metadata or host owner names; the same hash is then taken over the copies:
# what runs is what was hashed.
# The old copy is removed as root, so that a file root left in it on an earlier
# run (bytecode of the provisioning's Python, before it ran with -B) cannot stop
# a run on a reused VM.
in_vm 'sudo -n rm -rf ~/ff/code && mkdir -p ~/ff/code'
tracked | (cd "$HERE" && COPYFILE_DISABLE=1 tar --null -T - --no-xattrs --no-mac-metadata --no-acls \
  --uid 0 --gid 0 --uname root --gname root -cf -) | in_vm 'tar -xf - -C ~/ff/code'
guest_hash() { tracked | in_vm 'cd ~/ff/code && xargs -0 sha256sum | sha256sum | cut -d" " -f1'; }
GUEST_BEFORE=$(guest_hash)
if [ "$GUEST_BEFORE" != "$SRC_HASH" ]; then
  echo "the files in the VM do not match the source hash ($GUEST_BEFORE against $SRC_HASH); nothing was run" >&2
  exit 5
fi
# Ubuntu's automatic package jobs are masked before the provisioning installs
# packages, and the guest's package state is compared from the bench's start
# to its end (../lib/README.md, "guest-quiet"). A guest that cannot be quieted
# is not measured; one whose packages changed rejects the run, a quick one too.
GQ_ID=fork-filesystems-$$
if ! gq_out=$(gq_run quiet -- as_root_in_vm); then
  echo "the guest's automatic package jobs could not be masked, so nothing was measured:" >&2
  printf '%s\n' "$gq_out" >&2
  exit 11
fi
# The packages, then the checks that ZFS, XFS and Btrfs are what the measurement
# needs (vm/filesystems.py): a failure refuses the run, and no filesystem is
# ever left out of it.
if ! in_vm "$PROVISION"; then
  echo "the provisioning or a check of ZFS, XFS or Btrfs in the VM failed (above); nothing was measured" >&2
  exit 10
fi
if ! gq_out=$(gq_run start "$GQ_ID" -- as_root_in_vm); then
  echo "the guest is not quiet at the bench's start, so nothing was measured:" >&2
  printf '%s\n' "$gq_out" >&2
  exit 11
fi

# The bench runs detached inside the VM and the host only polls for its exit
# status, so a dropped SSH session (the host sleeping, for one) does not end
# the run. setsid makes the bench's shell lead its own process group, whose
# number it writes to ~/ff/bench.pid (outside the output); a bench past its
# limit is stopped by that group alone. Only the setsid command goes in the
# background (the braces), so no shell holds the session open.
in_vm "rm -rf ~/ff/out ~/ff/bench.pid && mkdir -p ~/ff/out && { setsid nohup bash -c 'echo \$\$ > ~/ff/bench.pid; { $BENCH $QUICK; } > ~/ff/out/console.log 2>&1; echo \$? > ~/ff/out/exit-status' >/dev/null 2>&1 < /dev/null & }"
# A census sample as the bench starts. The first judged interval runs from the
# start sample to this one and so covers the VM's start and provisioning; this
# sample keeps that interval apart from the bench's own intervals.
census
shown=0
began=$SECONDS
timed_out=
until in_vm 'test -f ~/ff/out/exit-status' 2>/dev/null; do
  if [ $((SECONDS - began)) -gt "$LIMIT_S" ]; then
    timed_out=1
    in_vm 'kill -TERM -- -"$(cat ~/ff/bench.pid)" 2>/dev/null || true' || true
    break
  fi
  sleep "$POLL_S"
  census
  n=$(in_vm "wc -l < ~/ff/out/console.log" 2>/dev/null || echo "$shown")
  if [ "$n" -gt "$shown" ]; then in_vm "sed -n '$((shown + 1)),${n}p' ~/ff/out/console.log" 2>/dev/null && shown=$n; fi
done
in_vm "sed -n '$((shown + 1)),\$p' ~/ff/out/console.log" || true
status=$(in_vm 'cat ~/ff/out/exit-status 2>/dev/null' || true)
gq_reasons=$(gq_run end "$GQ_ID" -- as_root_in_vm) || true
GUEST_AFTER=$(guest_hash || true)
END=$(date '+%Y-%m-%d %H:%M:%S')
census

# The output lands in a staging directory and replaces $DEST only once every
# check below has accepted it, so a rejected run never sits in results/.
# Messages name these by their last component, not by a path under the
# user's home.
STAGE="$DEST.incoming"
KEPT="output kept in ${STAGE##*/}/, not in ${DEST##*/}/"
rm -rf "$STAGE" && mkdir -p "$STAGE"
copied=1
in_vm 'tar -C ~/ff/out -cf - .' | tar -xf - -C "$STAGE" || copied=

slept=
sleeplog_ok=1
if logtext=$(pmlog 2>/dev/null); then
  slept=$(awk -v s="$START" -v e="$END" 'substr($0,1,19) >= s && substr($0,1,19) <= e && $4 == "Sleep"' <<<"$logtext")
else
  sleeplog_ok=0
fi
{
  echo "host: $(sysctl -n machdep.cpu.brand_string 2>/dev/null || echo unknown), $(sysctl -n hw.ncpu 2>/dev/null) CPUs, $(( $(sysctl -n hw.memsize 2>/dev/null || echo 0) / 1073741824 )) GiB"
  echo "host OS: $(sw_vers -productName 2>/dev/null) $(sw_vers -productVersion 2>/dev/null) ($(uname -sr))"
  echo "lima: $(limactl --version 2>/dev/null)"
  echo "machine shape (cpus, memory and disk in bytes, VM type, arch, plain, disks): $WANT"
  echo "data disks (role, Lima disk, GiB):"; awk '!/^#/ && NF == 3 {print "  " $0}' "$HERE/vm/disks.conf"
  echo "run start $START"
  echo "run end   $END"
  echo "source commit: $SRC_COMMIT"
  echo "uncommitted changes under ${HERE##*/}/ and in ../lib/vm-census.sh, ../lib/guest-quiet.sh and ../lib/guest-quiet.py at start: $SRC_DIRTY"
  echo "source hash (SHA-256 over the sha256sum lines of the tracked files outside results/ and README.md): $SRC_HASH"
  echo "census helper ../lib/vm-census.sh (not in the source hash): SHA-256 $(shasum -a 256 "$CENSUS" | cut -d' ' -f1)"
  echo "guest-quiet helper ../lib/guest-quiet.sh and ../lib/guest-quiet.py (not in the source hash): $(gq_hashes)"
  echo "guest hash before the bench: $GUEST_BEFORE"
  echo "guest hash after the bench:  $GUEST_AFTER"
  gq_record "$gq_reasons"
  echo "power at start:"; echo "$POWER_START"
  echo "power at end:"; batt || true
  echo "Lima machines at start:"; echo "$VMS_START"
  echo "Lima machines at end:"; machines || true
  "$CENSUS" report "$VM" "$CENSUS_SAMPLES" || true
  if ((sleeplog_ok)); then
    echo "host sleep entries between start and end (pmset -g log): ${slept:-none}"
  else
    echo "host sleep entries between start and end: unknown (pmset -g log failed)"
  fi
  [ -z "$timed_out" ] || echo "the bench passed the time limit of ${LIMIT_S}s and was stopped"
  [ -n "$copied" ] || echo "the output could not be copied out of the VM in full"
} > "$STAGE/host.txt"

# A sleep is checked before the time limit, since a long host sleep also
# passes the limit. A sleep log that cannot be read cannot show there was none.
if [ -n "$slept" ] || ! ((sleeplog_ok)); then
  echo "the host slept during the run, or pmset -g log could not be read; $KEPT" >&2
  exit 3
fi
if [ -n "$gq_reasons" ]; then
  echo "the guest's package state changed during the bench or could not be read; the run's timings are not valid; $KEPT:" >&2
  printf '%s\n' "$gq_reasons" >&2
  exit 12
fi
if [ -n "$timed_out" ]; then
  echo "the bench did not finish within ${LIMIT_S}s and was stopped; $KEPT" >&2
  exit 4
fi
if [ "$GUEST_AFTER" != "$SRC_HASH" ]; then
  echo "the code in the VM changed during the bench ($GUEST_AFTER against $SRC_HASH); $KEPT" >&2
  exit 5
fi
if [ -z "$copied" ]; then
  echo "the output could not be copied out of the VM in full; $KEPT" >&2
  exit 8
fi
# bench.py writes summary.json last, so a bench that stopped early (a crash,
# exit 7) leaves none; it never replaces earlier results.
if { [ "$status" != 0 ] && [ "$status" != 1 ]; } || [ ! -f "$STAGE/summary.json" ]; then
  echo "the bench did not finish (exit ${status:-missing}, summary.json $([ -f "$STAGE/summary.json" ] && echo present || echo missing)); $KEPT" >&2
  exit 7
fi
# The output is committed, so it must not name the local user (Lima names the
# VM's user after the host's). The bench writes no archives, so a search of
# every file is the whole check. The grep runs in the C locale: in a UTF-8
# locale the host's grep (BSD) finds no match on a line after a byte that is
# not valid UTF-8. The name is ASCII, and under C, -i ignores ASCII case.
user=$(id -un)
named=$(cd "$STAGE" && LC_ALL=C grep -rliF -- "$user" . || true)
if [ -n "$named" ]; then
  echo "the output names the local user; $KEPT:" $named >&2
  exit 6
fi
# The census, last: what ran beside the bench. A quick run only records it.
if [ -z "$QUICK" ]; then
  census_reasons=$("$CENSUS" reasons "$VM" "$CENSUS_SAMPLES" || echo census-failed)
  if [ -n "$census_reasons" ]; then
    echo "the census of the host's virtual machines rejects the run ($census_reasons; limit for the others together $("$CENSUS" limit) core); $KEPT" >&2
    exit 9
  fi
fi
rm -rf "$DEST" && mv "$STAGE" "$DEST"
echo "results in ${DEST##*/}/ (bench exit $status)"
exit "$status"
