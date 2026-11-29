#!/usr/bin/env bash
# Reproduces the restore-network measurement.
#
#   ./run.sh          full run, raw output to results/ (needs mains power)
#   ./run.sh --quick  every part once, output to quick-results/ (not committed)
#
# Creates the Lima VM mf-restore-network from lima.yaml when it is missing,
# reuses it when it exists, and leaves it in the state it found it (a VM that
# was stopped is stopped again). Nothing is installed on the host: the tracked
# files of this directory (outside results/ and README.md) are copied into the
# VM, and results are copied back out into a temporary staging directory.
#
# A full run is refused before anything starts when Lima's machine list cannot
# be read, when another measurement machine (mf-*) is Running, when the first
# census of the host's virtual machines fails, when the host is not on mains
# power, when this directory, ../lib/vm-census.sh or ../lib/guest-quiet.sh or .py
# has uncommitted changes, or
# when versions.sh fails in the VM, or when the guest's automatic package jobs
# cannot be masked or are not quiet at the measurement's start (a quick run
# too). It is rejected at the end, a quick run too, when the guest's package
# state changed during the measurement or could not be read
# (../lib/guest-quiet.sh). It is rejected at the end when anything made
# its timings untrustworthy: another mf-* machine Running in a sample or at the
# end, a sample whose machine list could not be read, a sampler that died or
# left a gap of more than SAMPLE_GAP_MAX seconds, a failed machine list at the
# end, a virtual machine that the census found new since the start, the other
# virtual machines over the census's CPU limit, a census sample that failed,
# a host sleep (or a sleep log that cannot be read), a failed measure.sh,
# or a failed check in summarize.py (a copy that did not answer, or a missing
# reading, is counted, not a failure). It is also rejected when an output file
# is missing, or when the output names the local user, the host, the host's
# time zone (whole, or its city as a whole word), a path under /Users/ or
# /home/, or the battery. A rejected run leaves the output directory as it
# was, prints where its output stays, and exits 1. A quick run notes the
# machine and census findings instead of rejecting on them.
set -euo pipefail
# A sleeping Mac pauses the VM, and every timing taken across the pause is
# wrong, so the run holds the host awake (caffeinate is part of macOS). The
# same interpreter runs on.
if [[ -z ${MF_AWAKE:-} ]] && command -v caffeinate >/dev/null; then
  MF_AWAKE=1 exec caffeinate -i "$BASH" "$0" "$@"
fi
HERE=$(cd "$(dirname "$0")" && pwd)
VM=mf-restore-network
GUEST_SRC=/tmp/mf-restore-network
GUEST_OUT=/tmp/mf-restore-network-out
# The sampler writes every 30 s. A gap of up to 75 s tolerates one late
# sample; a longer one means two or more were missing in a row.
SAMPLE_EVERY=30 SAMPLE_GAP_MAX=75

QUICK='' MEASURE_ARGS=()
case ${1:-} in
  "") OUTDIR=$HERE/results ;;
  --quick) QUICK=1 OUTDIR=$HERE/quick-results MEASURE_ARGS=(--quick) ;;
  *) echo "usage: $0 [--quick]" >&2; exit 2 ;;
esac
(($# <= 1)) || { echo "usage: $0 [--quick]" >&2; exit 2; }

command -v limactl >/dev/null || { echo "limactl not found: install Lima first" >&2; exit 1; }
# A Mac on battery that has idle-slept keeps returning to sleep even while
# caffeinate is held, so a full run starts only on mains power.
batt_start=$(pmset -g batt)
power_start=${batt_start%%$'\n'*}
if [[ -z $QUICK && $power_start != *"'AC Power'"* ]]; then
  echo "[run] a full run needs mains power; pmset says: $power_start" >&2
  exit 1
fi
# Which code makes the run: the commit, the number of uncommitted changes
# under this directory (a full run needs 0, so its results name a commit), and
# one SHA-256 over every tracked file of this directory outside results/ and
# README.md, as they are copied in. Only those files are copied: the README
# describes the method and is not run. The census helper (below) runs on the
# host and judges the host, not the measurement: it is not in the hash, but a
# full run needs it committed too, and versions.txt records its own hash. So
# does the guest-quiet helper (../lib/guest-quiet.sh and .py), run in the guest.
CENSUS=$HERE/../lib/vm-census.sh
# shellcheck source=../lib/guest-quiet.sh
. "$HERE/../lib/guest-quiet.sh"
tracked() { git -C "$HERE" ls-files -z -- . ':!results' ':!README.md'; }
src_commit=$(git -C "$HERE" rev-parse HEAD)
src_dirty=$(git -C "$HERE" status --porcelain -- . ../lib/vm-census.sh ../lib/guest-quiet.sh ../lib/guest-quiet.py | wc -l | tr -d ' ')
src_hash=$(cd "$HERE" && tracked | xargs -0 shasum -a 256 | shasum -a 256 | cut -d' ' -f1)
if [[ -z $QUICK && $src_dirty != 0 ]]; then
  echo "[run] a full run needs a clean tree; uncommitted changes under ${HERE##*/}/ or in ../lib/vm-census.sh, ../lib/guest-quiet.sh or ../lib/guest-quiet.py:" >&2
  git -C "$HERE" status --short -- . ../lib/vm-census.sh ../lib/guest-quiet.sh ../lib/guest-quiet.py >&2
  exit 1
fi
vm() { limactl shell --workdir / "$VM" -- "$@"; }
# Lima's machines: those named mf-* (the measurement machines) with their
# state, and only a count of the others, so no other machine's name reaches
# the results. The directory column is left out (it holds the home directory,
# and so the user name).
machines() {
  local out
  out=$(limactl list --format '{{.Name}} {{.Status}} {{.VMType}} {{.Arch}} cpus={{.CPUs}} memory={{.Memory}}') || return 1
  awk '$1 ~ /^mf-/ {print; next} {n++; if ($2 == "Running") r++}
       END {printf "other Lima machines (not named mf-*): %d, of which %d Running\n", n, r}' <<<"$out"
}
# The mf-* machines other than this one that are Running, in machine lines.
other_running() { awk -v vm="$VM" '$1 ~ /^mf-/ && $1 != vm && $2 == "Running"' | sort -u; }
# note_or_reject MESSAGE: a full run is rejected; a quick run notes it.
rc=0
note_or_reject() {
  if [[ -z $QUICK ]]; then echo "[run] $1; the run's timings are not valid" >&2; rc=1
  else echo "[run] note: $1" >&2; fi
}

if ! machines_start=$(machines); then
  if [[ -z $QUICK ]]; then
    echo "[run] limactl list failed, so it cannot be shown that no other measurement machine is running" >&2
    exit 1
  fi
  echo "[run] note: limactl list failed at the start" >&2
  machines_start='(limactl list failed)'
fi
others=$(other_running <<<"$machines_start")
if [[ -n $others ]]; then
  if [[ -z $QUICK ]]; then
    echo "[run] a full run needs the Mac to itself; other measurement machines are running:" >&2
    echo "$others" >&2
    exit 1
  fi
  echo "[run] note: other measurement machines are running:" >&2
  echo "$others" >&2
fi
# The census of the Virtualization.framework VMs on the host, Colima's and
# Docker Desktop's included (../lib/README.md): its first sample now, before this run
# starts its machine, then one with each machine sample and one at the end. The
# samples hold process ids, so they stay in a file of their own, outside the
# output, deleted at exit; their anonymous report goes to versions.txt.
census_samples=$(mktemp "${TMPDIR:-/tmp}/mf-restore-network-census.XXXXXX")
trap 'rm -f "$census_samples"' EXIT
if ! "$CENSUS" sample "$VM" >"$census_samples"; then
  if [[ -z $QUICK ]]; then
    echo "[run] the census of the host's virtual machines failed ($(sed 's/^.* failed //' "$census_samples")), so it cannot show what runs beside this run" >&2
    exit 1
  fi
  echo "[run] note: the census of the host's virtual machines failed at the start" >&2
fi

status=$(limactl list --format '{{.Status}}' "$VM" 2>/dev/null || true)
if [[ -z $status ]]; then
  echo "[run] creating VM $VM"
  limactl create --name "$VM" --tty=false "$HERE/lima.yaml"
  status=Stopped
fi
started_here=0
if [[ $status != Running ]]; then
  echo "[run] starting VM $VM"
  limactl start --tty=false "$VM" >/dev/null 2>&1
  started_here=1
fi
stop_vm() { ((started_here)) && { echo "[run] stopping VM $VM"; limactl stop "$VM" >/dev/null 2>&1; }; true; }
# No process run.sh started outlives it. The machine sampler (below) runs as a
# process group of its own, so that one signal ends it with whatever it has
# started (a census sample, a machine listing, its sleep), which would
# otherwise run on and append to its files after the end. Every other process
# below run.sh (a VM command in progress when a signal ends the run) is found
# by its parent. Each gets TERM, and run.sh waits until all have gone (a zombie
# counts as gone), for at most 10 s, then sends KILL to what is left. The
# waits call /bin/sleep: in the simulation (vm/test_run_sim.py) a plain sleep
# is the sampler's stand-in.
sampler=''
gone() { local s; s=$(ps -o stat= -p "$1" 2>/dev/null) || return 0; [[ -z $s || $s == Z* ]]; }
end_processes() { # PID...
  local p i left=()
  (($#)) || return 0
  kill -TERM "$@" 2>/dev/null || true
  for ((i = 0; i < 200; i++)); do
    left=()
    for p in "$@"; do gone "$p" || left+=("$p"); done
    ((${#left[@]})) || return 0
    /bin/sleep 0.05
  done
  kill -KILL "${left[@]}" 2>/dev/null || true
}
# The members of process group $1 (none when empty) and, with "tree", every
# process below run.sh.
run_processes() {
  ps -A -o pid=,ppid=,pgid= | awk -v me=$$ -v g="${1:--}" -v tree="${2:-}" '
    $3 == g {print $1}
    {parent[$1] = $2}
    END {
      if (tree == "") exit
      for (p in parent)
        for (q = parent[p]; q != "" && q > 1; q = parent[q])
          if (q == me) {print p; break}
    }' | sort -u
}
# end_sampler [tree]: ends the sampler's group (and, with "tree", everything
# else below run.sh) and waits for it. Its stderr is discarded as a whole:
# bash reports the sampler's job as "Terminated" when it reaps it, which may
# be before the wait.
end_sampler() {
  local pids
  {
    [[ -z $sampler ]] || kill -TERM -- "-$sampler" || true
    pids=$(run_processes "$sampler" "${1:-}")
    # shellcheck disable=SC2086 # one pid per word
    end_processes $pids
    [[ -z $sampler ]] || wait "$sampler" || true
  } 2>/dev/null
  sampler=''
}
trap 'end_sampler tree; rm -f "$census_samples"; stop_vm' EXIT

vm sudo rm -rf "$GUEST_SRC" "$GUEST_OUT"
vm mkdir -p "$GUEST_SRC" "$GUEST_OUT"
# No extended attributes, macOS metadata or host owner names go in.
(cd "$HERE" && tracked | COPYFILE_DISABLE=1 tar --null -T - --no-xattrs --no-mac-metadata --no-acls \
  --uid 0 --gid 0 --uname root --gname root -cf -) | vm tar -xf - -C "$GUEST_SRC"
# The same hash taken over the copies inside the VM: what runs is what was hashed.
guest_hash=$(tracked | vm bash -c "cd $GUEST_SRC && xargs -0 sha256sum | sha256sum | cut -d' ' -f1")
if [[ $guest_hash != "$src_hash" ]]; then
  echo "[run] the files in the VM do not match the source hash ($guest_hash against $src_hash)" >&2
  exit 1
fi

# Ubuntu's automatic package jobs are masked before setup installs anything,
# and the guest's package state is checked from the measurement's start to its
# end (../lib/README.md, "guest-quiet"). A guest that cannot be quieted is not
# measured.
GQ_ID=restore-network-$$
if ! gq_out=$(gq_run quiet -- vm sudo); then
  echo "[run] the guest's automatic package jobs could not be masked, so nothing was measured:" >&2
  printf '%s\n' "$gq_out" >&2
  exit 1
fi

echo "[run] setup inside the VM"
vm sudo bash "$GUEST_SRC/vm/setup.sh"

STAGE=$(mktemp -d "${TMPDIR:-/tmp}/mf-restore-network.XXXXXX")
# versions.sh checks that KVM runs in the VM and that Go is 1.24 or later; the
# measurement does not start without them.
if ! vm sudo bash "$GUEST_SRC/vm/versions.sh" >"$STAGE/versions-vm.txt"; then
  echo "[run] versions.sh failed, so nothing was measured; its output is in $STAGE/versions-vm.txt" >&2
  exit 1
fi

# Every SAMPLE_EVERY s while the measurement runs: the host's clock and load
# averages, and Lima's machines, so the results show whether another
# measurement machine ran beside it, and when. A machine list that cannot be
# read is written as such; the sampler goes on.
SAMPLES_TXT=$STAGE/lima-machines-during-run.txt
# Appends one census sample to the file $1, whole. A helper that exits non-zero without printing its own "failed" line
# (killed, or aborted before it printed) leaves a blank or partial line that the judge would skip, joining the intervals
# either side of it; a failed line in the helper's format is appended then, so the judge counts a failed sample.
census_sample() {
  local c rc=0
  c=$("$CENSUS" sample "$VM" 2>&1) || rc=$?
  if [ "$rc" -ne 0 ] && ! grep -q '^census [^ ]* [^ ]* [^ ]* failed' <<<"$c"; then
    c+="${c:+$'\n'}census $(date +%s) $(date '+%Y-%m-%d %H:%M:%S') failed sample aborted, exit $rc"
  fi
  printf '%s\n' "$c" >>"$1"
}
sample_machines() {
  while :; do
    {
      echo "sample $(date +%s) $(date '+%Y-%m-%d %H:%M:%S') load averages $(sysctl -n vm.loadavg)"
      machines | sed 's/^/  /' || echo "  listing failed"
    } >>"$SAMPLES_TXT"
    census_sample "$census_samples"
    sleep "$SAMPLE_EVERY"
  done
}
if ! gq_out=$(gq_run start "$GQ_ID" -- vm sudo); then
  echo "[run] the guest is not quiet at the measurement's start, so nothing was measured:" >&2
  printf '%s\n' "$gq_out" >&2
  exit 1
fi
echo "[run] measuring (log: $STAGE/measure.log)"
t_start=$(date '+%Y-%m-%d %H:%M:%S') e_start=$(date +%s)
# set -m starts the sampler as a process group of its own (see end_sampler).
set -m
sample_machines &
sampler=$!
set +m
mrc=0
vm sudo bash "$GUEST_SRC/vm/measure.sh" --out "$GUEST_OUT" ${MEASURE_ARGS[@]+"${MEASURE_ARGS[@]}"} 2>&1 |
  tee "$STAGE/measure.log" || mrc=$?
t_end=$(date '+%Y-%m-%d %H:%M:%S') e_end=$(date +%s)
sampler_alive=1
kill -0 "$sampler" 2>/dev/null || sampler_alive=0
end_sampler
if ((mrc != 0)); then
  echo "[run] measure.sh exited $mrc (an error stopped the measurement)" >&2
  rc=1
fi
# A guest whose package state changed under the measurement, or could not be
# read, rejects the run, a quick run too: its timings were taken on another
# system than the one recorded.
gq_reasons=$(gq_run end "$GQ_ID" -- vm sudo) || {
  echo "[run] the guest's package state changed during the measurement or could not be read; the run's timings are not valid:" >&2
  printf '%s\n' "$gq_reasons" >&2
  rc=1
}
end_listing_ok=1
machines_end=$(machines) || { end_listing_ok=0 machines_end='(limactl list failed)'; }
{ echo "end $e_end $t_end (end of the measurement)"; sed 's/^/  /' <<<"$machines_end"; } >>"$SAMPLES_TXT"
census_sample "$census_samples"

((end_listing_ok)) || note_or_reject "limactl list failed at the end of the measurement"
others=$(sed -n 's/^  //p' "$SAMPLES_TXT" | other_running)
if [[ -n $others ]]; then
  note_or_reject "other measurement machines were running during the measurement"
  echo "$others" >&2
fi
failed_samples=$(grep -c '^  listing failed$' "$SAMPLES_TXT" || true)
((failed_samples == 0)) || note_or_reject "$failed_samples samples could not read Lima's machine list"
((sampler_alive)) || note_or_reject "the machine sampler died during the measurement"
# Gaps from the start to the first sample, between samples, and from the last to the end.
gap=$( { echo "$e_start"; awk '$1 == "sample" {print $2}' "$SAMPLES_TXT"; echo "$e_end"; } |
  awk 'NR > 1 && $1 - p > m {m = $1 - p} {p = $1} END {print m + 0}')
((gap <= SAMPLE_GAP_MAX)) ||
  note_or_reject "the machine samples left a gap of $gap s (more than $SAMPLE_GAP_MAX s), so a machine could have run unseen"
# The census: a virtual machine new since the start, the others over its CPU
# limit, a census sample that failed.
for reason in $("$CENSUS" reasons "$VM" "$census_samples" || echo census-failed); do
  case $reason in
    new-vm) note_or_reject "the census found a virtual machine that was not running at the start" ;;
    other-vm-cpu) note_or_reject "the census found the other virtual machines together over $("$CENSUS" limit) core in a sample interval" ;;
    *) note_or_reject "a census sample of the host's virtual machines failed" ;;
  esac
done

# Any host sleep between start and end paused the VM in the middle of timings.
# A sleep log that cannot be read cannot show there was none.
slept='' sleeplog_ok=1
if pmlog=$(pmset -g log); then
  slept=$(awk -v s="$t_start" -v e="$t_end" \
    'substr($0,1,19) >= s && substr($0,1,19) <= e && $4 == "Sleep"' <<<"$pmlog")
else
  sleeplog_ok=0
  echo "[run] pmset -g log failed, so a host sleep during the run cannot be ruled out" >&2
  rc=1
fi
if [[ -n $slept ]]; then
  echo "[run] the host slept during the measurement; its timings are not valid:" >&2
  echo "$slept" >&2
  rc=1
fi
batt_end=$(pmset -g batt) || batt_end=''
{
  echo "host: $(sysctl -n hw.model), $(sysctl -n machdep.cpu.brand_string), $(sysctl -n hw.ncpu) CPUs, $(($(sysctl -n hw.memsize) / 1073741824)) GiB"
  echo "host OS: macOS $(sw_vers -productVersion) ($(sw_vers -buildVersion))"
  echo "host Lima: $(limactl --version)"
  echo "host power at start: $power_start"
  echo "host power at end: ${batt_end%%$'\n'*} ($(sed -n 2p <<<"$batt_end" | cut -f2))"
  echo "measurement ran: $t_start to $t_end (host local time)"
  echo "source commit: $src_commit"
  echo "uncommitted changes under measurements/restore-network and in measurements/lib/vm-census.sh, measurements/lib/guest-quiet.sh and measurements/lib/guest-quiet.py at start: $src_dirty"
  echo "source hash (SHA-256 over the sha256sum lines of the tracked files outside results/ and README.md): $src_hash"
  echo "census helper measurements/lib/vm-census.sh (not in the source hash): SHA-256 $(shasum -a 256 "$CENSUS" | cut -d' ' -f1)"
  echo "guest-quiet helper measurements/lib/guest-quiet.sh and measurements/lib/guest-quiet.py (not in the source hash): $(gq_hashes)"
  gq_record "$gq_reasons"
  if ((sleeplog_ok)); then
    echo "host Sleep entries in pmset -g log during the measurement: ${slept:-none}"
  else
    echo "host Sleep entries in pmset -g log during the measurement: unknown (pmset -g log failed)"
  fi
  echo "Lima machines at start:"
  sed 's/^/  /' <<<"$machines_start"
  echo "Lima machines at end:"
  sed 's/^/  /' <<<"$machines_end"
  "$CENSUS" report "$VM" "$census_samples" || true
  cat "$STAGE/versions-vm.txt"
} >"$STAGE/versions.txt"
rm "$STAGE/versions-vm.txt"
# The VM's clock services, to show whether and when its wall clock was set
# during the run (durations use the monotonic clock; the wall clock only
# stamps the start and end of the run).
vm sudo journalctl -b --no-pager -o short-iso-precise -u chrony.service -u systemd-timesyncd.service \
  >"$STAGE/timesync-journal.txt" 2>&1 || true
vm sudo journalctl -b --no-pager -o short-iso-precise -u lima-guestagent.service --grep '(?i)time|clock' \
  >>"$STAGE/timesync-journal.txt" 2>&1 || true
# summarize.py runs checks.py over the records and exits 1 on a failed check.
src=0
vm sudo python3 -I "$GUEST_SRC/vm/summarize.py" "$GUEST_OUT" >/dev/null || src=$?
if ((src != 0)); then
  echo "[run] summarize.py exited $src (a failed check, listed in summary.md, or an error)" >&2
  rc=1
fi
# The output was written as root, and some of it only root can read (CRIU
# writes its logs with mode 0600, and measure.sh's copies keep it), while
# limactl copy reads as the VM's user.
vm sudo chmod -R a+rX "$GUEST_OUT" || { echo "[run] the output in the VM could not be made readable" >&2; rc=1; }
for f in samples.jsonl summary.json summary.md; do
  limactl copy "$VM:$GUEST_OUT/$f" "$STAGE/$f" || { echo "[run] $f is missing in the VM" >&2; rc=1; }
done
limactl copy -r "$VM:$GUEST_OUT/criu-logs" "$STAGE/" || { echo "[run] criu-logs/ is missing in the VM" >&2; rc=1; }
# The output is committed, so it must not name the local user (Lima names the
# VM's user after the host's, and that user's home, /home/<user>.guest), the
# host or its time zone, a path on the host or under a home directory, nor
# carry the battery's id. Only the names of the files that match are printed,
# never the match. The greps run under LC_ALL=C: BSD grep in a UTF-8 locale
# finds no match on a line after an invalid UTF-8 byte (a cp1252 "\xe9" in a
# log), and every pattern here is ASCII. Under C, [[:alnum:]] in word() is ASCII
# only, so a city next to a non-ASCII letter counts as a whole word: stricter,
# never weaker.
leak() { # WHAT GREP-ARGS...
  local what=$1 files r=0
  shift
  files=$(LC_ALL=C grep -rl "$@" "$STAGE") || r=$?
  ((r != 1)) || return 0
  if ((r != 0)); then
    echo "[run] the output could not be checked for $what (grep exited $r)" >&2
  else
    echo "[run] the output contains $what, in:" >&2
    printf '%s\n' "${files//"$STAGE"\//}" | sed 's/^/  /' >&2
  fi
  rc=1
}
leak "the local user name" -iF -- "$(id -un)"
if host=$(scutil --get LocalHostName 2>/dev/null) && [[ -n $host ]]; then
  leak "the host name" -iF -- "$host"
else
  echo "[run] the host's LocalHostName could not be read, so the output was not checked for it" >&2
  rc=1
fi
# The host's time zone, whole and as its city part alone, which must stand as a
# whole word (not next to a letter or digit, so "Tokyo" is found in "in
# Tokyo." but not in "Tokyoites"); a city written with "_" is also looked
# for with a space. The output may give a zone only as a UTC offset. A zone
# without a city part (UTC, Etc/...) is checked whole.
word() { # TEXT: an ERE that matches TEXT only between non-alphanumerics or the ends of a line
  local t
  t=$(LC_ALL=C sed 's/[].+*?^$(){}|[\\]/\\&/g' <<<"$1")
  printf '(^|[^[:alnum:]])%s($|[^[:alnum:]])' "$t"
}
tz=$(readlink /etc/localtime 2>/dev/null) || tz=''
tz=${tz##*zoneinfo/}
if [[ -n $tz && $tz != /* ]]; then
  leak "the host's time zone" -iF -- "$tz"
  city=${tz##*/}
  if [[ $city != "$tz" && $tz != Etc/* ]]; then
    leak "the host's time zone city" -iE -e "$(word "$city")" -e "$(word "${city//_/ }")"
  fi
else
  echo "[run] the host's time zone could not be read, so the output was not checked for it" >&2
  rc=1
fi
leak "a path under /Users/" -F -- /Users/
leak "a path under /home/" -F -- /home/
leak "the battery's id" -E -- 'InternalBattery|\(id=[0-9]+\)'
# What summarize.py counted: failed checks, copies that did not answer,
# readings that are missing, and copies whose pinned neighbour entry was gone.
# It is the last line printed, after the VM is stopped.
counts=$(jq -r '.counts | "\(.failed_checks) failed checks, \(.failed_copies) failed copies (no answer), \(.missing_readings) missing readings, \(.lost_pins) lost pins"' \
  "$STAGE/summary.json" 2>/dev/null || true)
counts="[run] summarize.py counted ${counts:-nothing (no summary.json)}"
stop_vm
started_here=0
if ((rc != 0)); then
  echo "[run] the run is not clean, so ${OUTDIR#"$HERE"/}/ is unchanged; output stays in $STAGE" >&2
  echo "$counts" >&2
  exit 1
fi
rm -rf "$OUTDIR"
mv "$STAGE" "$OUTDIR"
echo "[run] results in ${OUTDIR#"$HERE"/}/ (summary.md)"
echo "$counts"
