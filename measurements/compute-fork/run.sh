#!/usr/bin/env bash
# Reproduces the compute-fork measurement.
#
#   ./run.sh          full run, raw output to results/ (needs mains power)
#   ./run.sh --quick  every method once, output to quick-results/ (not committed)
#   ./run.sh --hunt N [MS [BUILD]]  test of the per-copy diagnostics:
#                     Firecracker copies probed during the restore, every one
#                     traced, until N have taken MS ms or more (default 1,000),
#                     of both builds or only BUILD (go or python); output to
#                     hunt-results/ (not committed)
#
# Creates the Lima VM mf-compute-fork from lima.yaml when it is missing,
# reuses it when it exists, and leaves it in the state it found it (a VM that
# was stopped is stopped again). Nothing is installed on the host: the tracked
# files of this directory (outside results/ and README.md) are copied into the VM, and
# results are copied back out into a temporary staging directory.
#
# A full run is refused before anything starts when Lima's machine list cannot
# be read, when another measurement machine (mf-*) is Running, when the host
# is not on mains power, when this directory has uncommitted changes, or when
# versions.sh fails in the VM, or when the guest's automatic package jobs
# cannot be masked or are not quiet at the measurement's start (a quick run and
# a hunt too). It is rejected at the end, a quick run and a hunt too, when the
# guest's package state changed during the measurement or could not be read
# (../lib/guest-quiet.sh). It is rejected at the end when anything made its
# timings untrustworthy: another mf-* machine Running in a sample or at the
# end, a sample whose machine list could not be read, a sampler that died or
# left a gap of more than SAMPLE_GAP_MAX seconds, a failed machine list at the
# end, a host sleep (or a sleep log that cannot be read), or a failed
# measure.sh (a failed check: a copy that did not answer, or a missing
# diagnostic reading, is counted, not a failure). It is also rejected when an
# output file is missing or the output names the local user or the battery.
# A rejected run leaves the output directory as it was, prints where its output
# stays, and exits 1. A quick run or a hunt notes the machine findings instead
# of rejecting on them.
set -euo pipefail
# A sleeping Mac pauses the VM, and every timing taken across the pause is
# wrong, so the run holds the host awake (caffeinate is part of macOS). The
# same interpreter runs on.
if [[ -z ${MF_AWAKE:-} ]] && command -v caffeinate >/dev/null; then
  MF_AWAKE=1 exec caffeinate -i "$BASH" "$0" "$@"
fi
HERE=$(cd "$(dirname "$0")" && pwd)
VM=mf-compute-fork
GUEST_SRC=/tmp/mf-compute-fork
GUEST_OUT=/tmp/mf-compute-fork-out
# The sampler writes every 30 s. A gap of up to 75 s tolerates one late
# sample; a longer one means two or more were missing in a row.
SAMPLE_EVERY=30 SAMPLE_GAP_MAX=75

# QUICK is set for every run that is not the full one (--quick and --hunt).
QUICK='' HUNT='' MEASURE_ARGS=()
case ${1:-} in
  "") OUTDIR=$HERE/results ;;
  --quick) QUICK=1 OUTDIR=$HERE/quick-results MEASURE_ARGS=(--quick) ;;
  --hunt)
    [[ ${2:-} =~ ^[1-9][0-9]*$ && ${3:-1} =~ ^[1-9][0-9]*$ && ${4:-go} =~ ^(go|python)$ && $# -le 4 ]] \
      || { echo "usage: $0 [--quick | --hunt N [MS [BUILD]]]" >&2; exit 2; }
    QUICK=1 HUNT=$2 OUTDIR=$HERE/hunt-results
    MEASURE_ARGS=(--hunt "$2" ${3:+"$3"} ${4:+--build "$4"}) ;;
  *) echo "usage: $0 [--quick | --hunt N [MS [BUILD]]]" >&2; exit 2 ;;
esac

command -v limactl >/dev/null || { echo "limactl not found: install Lima first" >&2; exit 1; }
# A Mac on battery that has idle-slept keeps returning to sleep even while
# caffeinate is held, so a full run starts only on mains power.
power_start=$(pmset -g batt | head -1)  # pipe-ok: pmset writes its two lines (106 bytes) in one write, before head reads
if [[ -z $QUICK && $power_start != *"'AC Power'"* ]]; then
  echo "[run] a full run needs mains power; pmset says: $power_start" >&2
  exit 1
fi
# Which code makes the run: the commit, the number of uncommitted changes
# under this directory and in the guest-quiet helper (../lib/guest-quiet.sh and
# .py, which run in every run; a full run needs 0, so its results name a
# commit), one SHA-256 over every tracked file of this directory outside
# results/ and README.md, as they are copied in, and the helper's own SHA-256s.
# Only those files are copied: the README describes the method and is not run.
tracked() { git -C "$HERE" ls-files -z -- . ':!results' ':!README.md'; }
src_commit=$(git -C "$HERE" rev-parse HEAD)
src_dirty=$(git -C "$HERE" status --porcelain -- . ../lib/guest-quiet.sh ../lib/guest-quiet.py | wc -l | tr -d ' ')
src_hash=$(cd "$HERE" && tracked | xargs -0 shasum -a 256 | shasum -a 256 | cut -d' ' -f1)
if [[ -z $QUICK && $src_dirty != 0 ]]; then
  echo "[run] a full run needs a clean tree; uncommitted changes under ${HERE##*/}/ or in ../lib/guest-quiet.sh or ../lib/guest-quiet.py:" >&2
  git -C "$HERE" status --short -- . ../lib/guest-quiet.sh ../lib/guest-quiet.py >&2
  exit 1
fi
vm() { limactl shell --workdir / "$VM" -- "$@"; }
# shellcheck source=../lib/guest-quiet.sh
. "$HERE/../lib/guest-quiet.sh"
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
# note_or_reject MESSAGE: a full run is rejected; a quick run or a hunt notes it.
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
trap stop_vm EXIT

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
GQ_ID=compute-fork-$$
if ! gq_out=$(gq_run quiet -- vm sudo); then
  echo "[run] the guest's automatic package jobs could not be masked, so nothing was measured:" >&2
  printf '%s\n' "$gq_out" >&2
  exit 1
fi

echo "[run] setup inside the VM"
vm sudo bash "$GUEST_SRC/vm/setup.sh"

STAGE=$(mktemp -d "${TMPDIR:-/tmp}/mf-compute-fork.XXXXXX")
# versions.sh checks that KVM runs in the VM; the measurement does not start without it.
if ! vm sudo bash "$GUEST_SRC/vm/versions.sh" >"$STAGE/versions-vm.txt"; then
  echo "[run] versions.sh failed, so nothing was measured; its output is in $STAGE/versions-vm.txt" >&2
  exit 1
fi

# Every SAMPLE_EVERY s while the measurement runs: the host's clock and load
# averages, and Lima's machines, so the results show whether another
# measurement machine ran beside it, and when. A machine list that cannot be
# read is written as such; the sampler goes on.
SAMPLES_TXT=$STAGE/lima-machines-during-run.txt
sample_machines() {
  while :; do
    {
      echo "sample $(date +%s) $(date '+%Y-%m-%d %H:%M:%S') load averages $(sysctl -n vm.loadavg)"
      machines | sed 's/^/  /' || echo "  listing failed"
    } >>"$SAMPLES_TXT"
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
sample_machines &
sampler=$!
trap 'kill $sampler 2>/dev/null || true; stop_vm' EXIT
mrc=0
vm sudo bash "$GUEST_SRC/vm/measure.sh" --out "$GUEST_OUT" ${MEASURE_ARGS[@]+"${MEASURE_ARGS[@]}"} 2>&1 |
  tee "$STAGE/measure.log" || mrc=$?
t_end=$(date '+%Y-%m-%d %H:%M:%S') e_end=$(date +%s)
sampler_alive=1
kill -0 "$sampler" 2>/dev/null || sampler_alive=0
kill "$sampler" 2>/dev/null || true
wait "$sampler" 2>/dev/null || true
if ((mrc != 0)); then
  echo "[run] measure.sh exited $mrc (a failed check or an error)" >&2
  rc=1
fi
# A guest whose package state changed under the measurement, or could not be
# read, rejects the run, a quick run and a hunt too: its timings were taken on
# another system than the one recorded.
gq_reasons=$(gq_run end "$GQ_ID" -- vm sudo) || {
  echo "[run] the guest's package state changed during the measurement or could not be read; the run's timings are not valid:" >&2
  printf '%s\n' "$gq_reasons" >&2
  rc=1
}
end_listing_ok=1
machines_end=$(machines) || { end_listing_ok=0 machines_end='(limactl list failed)'; }
{ echo "end $e_end $t_end (end of the measurement)"; sed 's/^/  /' <<<"$machines_end"; } >>"$SAMPLES_TXT"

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
{
  echo "host: $(sysctl -n hw.model), $(sysctl -n machdep.cpu.brand_string), $(sysctl -n hw.ncpu) CPUs, $(($(sysctl -n hw.memsize) / 1073741824)) GiB"
  echo "host OS: macOS $(sw_vers -productVersion) ($(sw_vers -buildVersion))"
  echo "host Lima: $(limactl --version)"
  echo "host power at start: $power_start"
  echo "host power at end: $(pmset -g batt | head -1) ($(pmset -g batt | sed -n 2p | cut -f2))"  # pipe-ok: pmset writes its two lines (106 bytes) in one write, before head reads
  echo "measurement ran: $t_start to $t_end (host local time)"
  echo "source commit: $src_commit"
  echo "uncommitted changes under measurements/compute-fork and in measurements/lib/guest-quiet.sh and measurements/lib/guest-quiet.py at start: $src_dirty"
  echo "source hash (SHA-256 over the sha256sum lines of the tracked files outside results/ and README.md): $src_hash"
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
  cat "$STAGE/versions-vm.txt"
} >"$STAGE/versions.txt"
rm "$STAGE/versions-vm.txt"
# The VM's clock services, to show whether and when its wall clock was set
# during the run (durations use the monotonic clock; the wall clock places
# conntrack events and packet captures).
vm sudo journalctl -b --no-pager -o short-iso-precise -u chrony.service -u systemd-timesyncd.service \
  >"$STAGE/timesync-journal.txt" 2>&1 || true
vm sudo journalctl -b --no-pager -o short-iso-precise -u lima-guestagent.service --grep '(?i)time|clock' \
  >>"$STAGE/timesync-journal.txt" 2>&1 || true
if [[ -n $HUNT ]]; then
  # A hunt has only Firecracker copies: the trace report stands in for the summary.
  vm sudo python3 "$GUEST_SRC/vm/neigh_trace.py" report "$GUEST_OUT/samples.jsonl" >"$STAGE/trace-report.md" ||
    { echo "[run] neigh_trace.py report failed" >&2; rc=1; }
  outputs=(samples.jsonl)
else
  vm sudo python3 "$GUEST_SRC/vm/summarize.py" "$GUEST_OUT" >/dev/null || { echo "[run] summarize.py failed" >&2; rc=1; }
  outputs=(samples.jsonl summary.json summary.md conntrack-events.txt)
fi
for f in "${outputs[@]}"; do
  limactl copy "$VM:$GUEST_OUT/$f" "$STAGE/$f" || { echo "[run] $f is missing in the VM" >&2; rc=1; }
done
for d in pcap console; do
  limactl copy -r "$VM:$GUEST_OUT/$d" "$STAGE/" || { echo "[run] $d/ is missing in the VM" >&2; rc=1; }
done
# The output is committed, so it must not name the host, its user or its place.
# Every output file is searched for 1 the local user name (Lima names the VM's
# user after the host's), 2 the host's LocalHostName, 3 "/Users/", 4 "/home/",
# 5 the host's time zone name (readlink /etc/localtime, after zoneinfo/), 6 each
# part of it after the region alone as a whole word (not next to a letter or
# digit, so "Tokyo" is found in "in Tokyo." but not in "Tokyoites"; both
# "Argentina" and "Buenos_Aires" of America/Argentina/Buenos_Aires), also with
# spaces for underscores, and 7 the battery's name or id; 1, 2, 5 and 6 ignoring case. A
# zone that names no place (no "/", or under Etc/) gives no 5 or 6; the output
# may give a zone only as a UTC offset. A match is reported by file and pattern
# number, never by the text it matched; a name that cannot be read, or a search
# that fails, is reported as a check that did not run. Either rejects the run.
# The greps run in the C locale: the host's grep finds no match after a byte
# that is not UTF-8 in a UTF-8 locale, and every pattern is ASCII. Under C,
# [[:alnum:]] is ASCII only, so a city next to a non-ASCII letter counts as a
# whole word: stricter, never weaker.
leak() { # N WHAT GREP-ARGS...
  local n=$1 what=$2 files r=0
  shift 2
  files=$(LC_ALL=C grep -rl "$@" "$STAGE") || r=$?
  ((r != 1)) || return 0
  rc=1
  if ((r != 0)); then
    echo "[run] the output could not be checked for pattern $n ($what): grep exited $r" >&2
  else
    echo "[run] the output contains pattern $n ($what), in:" >&2
    printf '%s\n' "${files//"$STAGE"\//}" | sed 's/^/  /' >&2
  fi
}
unread() { # PATTERNS WHAT
  echo "[run] the output could not be checked for $1 ($2): it could not be read" >&2
  rc=1
}
word() { # TEXT: an ERE that matches TEXT only between non-alphanumerics or the ends of a line
  local t
  t=$(LC_ALL=C sed 's/[].+*?^$(){}|[\\]/\\&/g' <<<"$1")
  printf '(^|[^[:alnum:]])%s($|[^[:alnum:]])' "$t"
}
if name=$(id -un 2>/dev/null) && [[ -n $name ]]; then leak 1 "the local user name" -iF -- "$name"
else unread "pattern 1" "the local user name"; fi
if name=$(scutil --get LocalHostName 2>/dev/null) && [[ -n $name ]]; then leak 2 "the host name" -iF -- "$name"
else unread "pattern 2" "the host name"; fi
leak 3 "a path under /Users/" -F -- /Users/
leak 4 "a path under /home/" -F -- /home/
tz=$(readlink /etc/localtime 2>/dev/null) || tz=''
tz=${tz##*zoneinfo/}
case $tz in
  '' | /*) unread "patterns 5 and 6" "the host's time zone" ;;
  Etc/*) ;; # no place
  */*)
    leak 5 "the host's time zone" -iF -- "$tz"
    places=() parts=()
    IFS=/ read -r -a parts <<<"${tz#*/}" || true
    for p in ${parts[@]+"${parts[@]}"}; do
      [[ -z $p ]] || places+=(-e "$(word "$p")" -e "$(word "${p//_/ }")")
    done
    if ((${#places[@]})); then leak 6 "the host's time zone places" -iE "${places[@]}"
    else unread "pattern 6" "the host's time zone places"; fi
    ;;
  *) ;; # UTC, GMT: no place
esac
leak 7 "the battery's name or id" -E -- 'InternalBattery|\(id=[0-9]+\)'
# What measure.sh counted: failed checks, copies that did not answer, and
# diagnostic readings that are missing. It is the last line printed, after the
# VM is stopped.
counts=$(jq -r 'select(.kind == "end")
  | "\(.failed_checks) failed checks, \(.failed_copies) failed copies (no answer), \(.missing_readings_total) missing diagnostic readings"' \
  "$STAGE/samples.jsonl" 2>/dev/null | tail -1 || true)
counts="[run] measure.sh counted ${counts:-nothing (no end record in samples.jsonl)}"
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
