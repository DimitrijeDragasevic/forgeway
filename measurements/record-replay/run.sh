#!/usr/bin/env bash
# Record-replay measurement. Runs everything inside the Lima VM
# mf-record-replay (created on first use, reused after) and brings the raw
# output back. Nothing is installed on the host and no host directory is
# mounted in the VM: sources go in and results come out through limactl shell.
#
#   run.sh           full run (about 20 minutes)  -> results/
#   run.sh --quick   every method once, 3 replays per cell (a few minutes) -> results-quick/
#
# Either form works from any directory. The VM is stopped when the script
# ends, whether it succeeds or not. Either run is accepted only when Ubuntu's
# automatic package units were masked before provisioning and the guest's
# package state was the same after the bench as before it (../lib/guest-quiet.sh).
# A full run needs this directory and the guest-quiet helper committed (exit 2).
set -euo pipefail
SELF="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"
cd "$(dirname "$SELF")"

# For test/exits.sh only, which runs the host side without a VM: RR_TEST_VM is
# a directory that stands in for the VM's home (and holds the results),
# RR_TEST_BENCH replaces the bench command (no single quotes), RR_TEST_PMSET_LOG
# replaces the output of pmset -g log, RR_TEST_LIMIT_S the time limit. A real
# run must not have its sleep check or time limit changed by a stray variable,
# so any of them without RR_TEST_VM is refused.
stray=$(compgen -e | grep '^RR_TEST_' || true)
if [ -z "${RR_TEST_VM:-}" ] && [ -n "$stray" ]; then
  echo "refusing to run: $(echo $stray) set without RR_TEST_VM; these variables are for test/exits.sh only" >&2
  exit 2
fi

# Keep the host awake: while the host sleeps the VM is paused, and a run that
# straddles a sleep mixes a pause into its timings.
if [ -z "${RR_AWAKE:-}" ] && command -v caffeinate >/dev/null; then
  RR_AWAKE=1 exec caffeinate -i "$SELF" "$@"
fi

# shellcheck source=../lib/guest-quiet.sh
. ../lib/guest-quiet.sh # Ubuntu's automatic package jobs kept out of the bench (../lib/README.md)

VM=mf-record-replay
QUICK=
DEST=results
LIMIT_S=5400 # the bench is abandoned after this long (a full run takes about 20 minutes)
if [ "${1:-}" = "--quick" ]; then QUICK=--quick; DEST=results-quick; LIMIT_S=1200; fi
DEST="$PWD/$DEST"

# Which code makes the run: the commit, the number of uncommitted changes in this directory and in the guest-quiet
# helper (../lib/guest-quiet.sh and .py, which run in every run; a full run needs 0, so its results name a commit and
# are refused otherwise, before any VM is touched), one SHA-256 over every tracked file of this directory outside
# results/ and README.md, and the helper's own SHA-256s. The README describes the method and is not run.
tracked() { git ls-files -z -- . ':!results' ':!README.md'; }
src_commit=$(git rev-parse HEAD)
src_dirty=$(git status --porcelain -- . ../lib/guest-quiet.sh ../lib/guest-quiet.py | wc -l | tr -d ' ')
src_hash=$(tracked | xargs -0 shasum -a 256 | shasum -a 256 | cut -d' ' -f1)
if [ -z "$QUICK" ] && [ "$src_dirty" != 0 ]; then
  echo "refusing to run: a full run needs a clean tree; uncommitted changes under record-replay/ or in ../lib/guest-quiet.sh or ../lib/guest-quiet.py:" >&2
  git status --short -- . ../lib/guest-quiet.sh ../lib/guest-quiet.py >&2
  exit 2
fi

FAKE=${RR_TEST_VM:-}
LIMIT_S=${RR_TEST_LIMIT_S:-$LIMIT_S}
BENCH=${RR_TEST_BENCH:-"python3 ~/rr/vm/bench.py --out ~/rr/out $QUICK"}

if [ -n "$FAKE" ]; then
  in_vm() { HOME="$FAKE" bash -c "$1"; }
  as_root_in_vm() { "$@"; } # test/exits.sh points it at the guest stand-ins (MF_GUEST_QUIET_ROOT and PATH)
  DEST="$FAKE/$(basename "$DEST")"
else
  vms=$(limactl list -q 2>/dev/null || true)
  if ! grep -qx "$VM" <<<"$vms"; then
    limactl create --name="$VM" --vm-type=vz --cpus=4 --memory=4 --disk=20 \
      --mount-none --plain --tty=false template://ubuntu-26.04
  fi
  if [ "$(limactl list --format '{{.Status}}' "$VM")" != Running ]; then
    limactl start --tty=false "$VM"
  fi
  trap 'limactl stop "$VM" >/dev/null 2>&1 || true' EXIT
  in_vm() { limactl shell --workdir=/ "$VM" bash -c "$1"; }
  as_root_in_vm() { limactl shell --workdir=/ "$VM" sudo -n "$@"; } # standard input passed through
fi

START=$(date '+%Y-%m-%d %H:%M:%S')
# The battery's id is a hardware serial: it is dropped before anything is written.
batt() { pmset -g batt 2>/dev/null | sed -E 's/\(id=[0-9]+\)/(id removed)/'; }
BATT_START=$(batt || true)
# Which machines run beside this one: the record shows whether the run was alone.
VMS_START=$(limactl list 2>/dev/null || true)

COPYFILE_DISABLE=1 tar --no-xattrs -cf - src vm |
  in_vm 'mkdir -p ~/rr && rm -rf ~/rr/src ~/rr/vm && tar -xf - -C ~/rr'
# Guest-quiet (../lib/guest-quiet.sh): before provisioning, Ubuntu's automatic package units are masked and a running
# package job waited out; just before the bench the guest's package state is taken, and right after it compared. A guest
# that cannot be quieted, or is not quiet at the start, runs no bench (exit 11); a state that changed or could not be
# read keeps the output out of the results directory (exit 12), a quick run's too.
GQ_ID=record-replay-$$
not_quiet() { echo "the guest is not quiet, so the bench is not run:" >&2; printf '%s\n' "$1" >&2; exit 11; }
gq_out=$(gq_run quiet -- as_root_in_vm) || not_quiet "$gq_out"
[ -n "$FAKE" ] || in_vm 'bash ~/rr/vm/provision.sh'
gq_out=$(gq_run start "$GQ_ID" -- as_root_in_vm) || not_quiet "$gq_out"

# The bench runs detached inside the VM and the host only polls for its exit
# status, so a dropped SSH session (the host sleeping, for one) does not end
# the run. The VM's clock stops while the host sleeps, so timings taken inside
# it do not include the pause.
# Only the setsid command goes in the background (the braces): backgrounding
# the whole && list would leave a shell holding the session open until the
# bench ends. setsid makes the bench's shell lead its own process group, whose
# number it writes to ~/rr/bench.pid (outside the output, which is copied back);
# a bench past its limit is stopped by that group alone, so nothing else is hit.
in_vm "rm -rf ~/rr/out ~/rr/bench.pid && mkdir -p ~/rr/out && { setsid nohup bash -c 'echo \$\$ > ~/rr/bench.pid; { $BENCH; } > ~/rr/out/console.log 2>&1; echo \$? > ~/rr/out/exit-status' >/dev/null 2>&1 < /dev/null & }"
shown=0
began=$SECONDS
timed_out=
until in_vm 'test -f ~/rr/out/exit-status' 2>/dev/null; do
  if [ $((SECONDS - began)) -gt "$LIMIT_S" ]; then
    timed_out=1
    in_vm 'kill -TERM -- -"$(cat ~/rr/bench.pid)" 2>/dev/null || true' || true
    break
  fi
  sleep 15
  n=$(in_vm "wc -l < ~/rr/out/console.log" 2>/dev/null || echo "$shown")
  if [ "$n" -gt "$shown" ]; then in_vm "sed -n '$((shown + 1)),${n}p' ~/rr/out/console.log" 2>/dev/null && shown=$n; fi
done
in_vm "sed -n '$((shown + 1)),\$p' ~/rr/out/console.log" || true
status=$(in_vm 'cat ~/rr/out/exit-status 2>/dev/null' || true)
gq_reasons=$(gq_run end "$GQ_ID" -- as_root_in_vm) || true

END=$(date '+%Y-%m-%d %H:%M:%S')

# The output lands in a staging directory and replaces $DEST only once the
# sleep check and the time limit have accepted it, so a rejected run never sits
# in results/.
STAGE="$DEST.incoming"
rm -rf "$STAGE" && mkdir -p "$STAGE"
in_vm 'tar -C ~/rr/out -cf - .' | tar -xf - -C "$STAGE"

# The host, its power source, the machines beside it and every host sleep
# during the run. A run that overlaps a sleep is not accepted (exit 3), and
# that is checked before the time limit, since a long host sleep also passes
# the limit.
slept=
{
  echo "host model: $(sysctl -n machdep.cpu.brand_string 2>/dev/null || echo unknown), $(sysctl -n hw.ncpu 2>/dev/null) cores, $(( $(sysctl -n hw.memsize 2>/dev/null || echo 0) / 1073741824 )) GiB"
  echo "host OS: $(sw_vers -productName 2>/dev/null) $(sw_vers -productVersion 2>/dev/null) ($(uname -sr))"
  echo "lima: $(limactl --version 2>/dev/null)"
  echo "source commit: $src_commit"
  echo "uncommitted changes under measurements/record-replay and in measurements/lib/guest-quiet.sh and measurements/lib/guest-quiet.py at start: $src_dirty"
  echo "source hash (SHA-256 over the sha256sum lines of the tracked files outside results/ and README.md): $src_hash"
  echo "guest-quiet helper measurements/lib/guest-quiet.sh and measurements/lib/guest-quiet.py (not in the source hash): $(gq_hashes)"
  echo "run start $START"; echo "run end   $END"
  echo "power at start:"; echo "$BATT_START"
  echo "power at end:"; batt || true
  echo "limactl list at start:"; echo "$VMS_START"
  echo "limactl list at end:"; limactl list 2>/dev/null || true
  echo "host sleep entries between start and end (pmset -g log):"
  if [ -n "${RR_TEST_PMSET_LOG:-}" ] || command -v pmset >/dev/null; then
    slept=$({ if [ -n "${RR_TEST_PMSET_LOG:-}" ]; then cat "$RR_TEST_PMSET_LOG"; else pmset -g log; fi; } |
      awk -v s="$START" -v e="$END" '{t = $1 " " $2} t >= s && t <= e && $4 == "Sleep" {print}')
  fi
  echo "${slept:-none}"
  [ -z "$timed_out" ] || echo "the bench passed the time limit of ${LIMIT_S}s and was stopped"
  gq_record "$gq_reasons"
} > "$STAGE/host.txt"

# The output is committed, so it must not name the host, its user or its place. The search covers every file in
# staging; the names of its files and directories and the targets of its symbolic links, each after a "/" (so a first
# component such as an archive member's home/... counts as a path under /home/; a name may hold a newline); the
# decompressed bytes of each gzip file (named *.gz, or starting with gzip's magic bytes; an empty file holds nothing),
# whose tar headers in the recordings archive carry account names; and the members of each tar archive (ustar magic)
# among those, and of each archive concatenated after it, their names, link targets and gzip files included, up to 8
# archives deep (deeper counts as unread: a gzip file can decompress to itself). A gzip file that does not decompress in full (gzip -t fails: truncated, or bytes after its
# end) or a tar archive that does not unpack counts as a check that did not run, so its unread part cannot pass. Other
# archive formats are not opened (the bench writes none). The patterns are 1 the local user name (Lima names the VM's
# user after the host's), 2 the host's LocalHostName, 3 "/Users/", 4 "/home/", 5 the host's time zone name (readlink
# /etc/localtime, after zoneinfo/), 6 each part of it after the region alone as a whole word (not next to a letter or
# digit, so "Tokyo" is found in "in Tokyo." but not in "Tokyoites"; both "Argentina" and "Buenos_Aires" of
# America/Argentina/Buenos_Aires), also with spaces for underscores, and 7 the battery's id; 1, 2, 5 and 6 ignoring
# case. host.txt keeps the battery's name with its id removed, so the name is not a pattern. A zone that names no place
# (no "/", or under Etc/) gives no 5 or 6; the output may give a zone only as a UTC offset. A match is reported by file
# and pattern number, never by the text it matched; a name that cannot be read, or a search that fails, is reported as
# a check that did not run. Either keeps the output in staging (exit 13, after the checks below, so their reasons are
# printed too). The greps run under LC_ALL=C: in a UTF-8 locale the host's grep finds no match on a line after a byte
# that is not valid UTF-8, and every pattern is ASCII. Under C, [[:alnum:]] is ASCII only, so a city next to a
# non-ASCII letter counts as a whole word: stricter, never weaker. They skip FIFOs and devices (-D skip), which a
# search would block on.
unclean=
V=$(mktemp -d) # what is searched beside the staged files: $V/o/N a file, $V/x/N/ an unpacked archive
mkdir "$V/o" "$V/x"
LABEL=() # LABEL[N]: how $V/o/N, or the members under $V/x/N/ (after it), are named in a report
nv=0 depth=0
unopened() { echo "the output could not be checked: $1 could not be read in full" >&2; unclean=1; }
# view DIR LABEL PREFIX: lists DIR's paths and link targets for the search, and opens each regular file under it,
# named PREFIX and its path
view() {
  local dir=$1 label=$2 n=$nv p
  nv=$((nv + 1)); LABEL[n]="the file names and link targets in $label"
  # NUL-separated, so a name with a newline in it is one path; each name and link target is listed after a "/", so a
  # first component such as an archive member's home/... is found as a path under /home/
  if ! (cd "$dir" && find . -mindepth 1 -print0) > "$V/l.$n"; then rm -f "$V/l.$n"; unopened "the file list of $label"; return 0; fi
  while IFS= read -r -d '' p; do
    p=${p#./}
    if [ -L "$dir/$p" ]; then printf '/%s -> /%s\n' "$p" "$(readlink "$dir/$p")"; else printf '/%s\n' "$p"; fi
    [ -L "$dir/$p" ] || [ ! -f "$dir/$p" ] || open_file "$dir/$p" "$3$p"
  done < "$V/l.$n" > "$V/o/$n"
  rm -f "$V/l.$n"
}
# open_file FILE LABEL: a gzip file's decompressed bytes are searched and opened in turn; a tar archive, and each one
# concatenated after it, is unpacked and viewed. An empty file holds nothing to open. More than 8 archives deep counts
# as unread (a gzip file can decompress to itself).
open_file() {
  local f=$1 label=$2 n=$nv m
  [ -s "$f" ] || return 0
  if [ "$depth" -ge 8 ]; then unopened "$label (more than 8 archives deep)"; return 0; fi
  depth=$((depth + 1))
  m=$(LC_ALL=C od -An -tx1 -N2 "$f" 2>/dev/null) || m=
  m=${m//[[:space:]]/}
  if [ "$m" = 1f8b ] || [[ $label == *.gz ]]; then
    nv=$((nv + 1)); LABEL[n]="$label (decompressed)"
    if gzip -t "$f" 2>/dev/null && gzip -dc "$f" > "$V/o/$n" 2>/dev/null; then open_file "$V/o/$n" "${LABEL[n]}"
    else rm -f "$V/o/$n"; unopened "$label"; fi
  elif [ "$(LC_ALL=C dd if="$f" bs=1 skip=257 count=5 2>/dev/null)" = ustar ]; then
    nv=$((nv + 1)); LABEL[n]="$label: "
    mkdir "$V/x/$n"
    if tar --ignore-zeros -xf "$f" -C "$V/x/$n" 2>/dev/null && chmod -R u+rwX "$V/x/$n"; then view "$V/x/$n" "$label" "${LABEL[n]}"
    else unopened "$label"; fi
  fi
  depth=$((depth - 1))
}
view "$STAGE" "the output" ""
leak() { # N WHAT GREP-ARGS...
  local n=$1 what=$2 files p k r=0
  shift 2
  files=$(LC_ALL=C grep -rl -D skip "$@" "$STAGE" "$V") || r=$?
  [ "$r" != 1 ] || return 0
  unclean=1
  if [ "$r" != 0 ]; then echo "the output could not be checked for pattern $n ($what): grep exited $r" >&2; return 0; fi
  echo "the output contains pattern $n ($what), in:" >&2
  while IFS= read -r p; do
    case $p in
      "$V"/o/*) k=${p#"$V"/o/}; echo "  ${LABEL[k]}" ;;
      "$V"/x/*) k=${p#"$V"/x/}; echo "  ${LABEL[${k%%/*}]}${k#*/}" ;;
      *) echo "  ${p#"$STAGE"/}" ;;
    esac
  done <<<"$files" >&2
}
word() { # TEXT: an ERE that matches TEXT only between non-alphanumerics or the ends of a line
  local t
  t=$(LC_ALL=C sed 's/[].+*?^$(){}|[\\]/\\&/g' <<<"$1")
  printf '(^|[^[:alnum:]])%s($|[^[:alnum:]])' "$t"
}
name=$(id -un 2>/dev/null) || name=''
if [ -n "$name" ]; then leak 1 "the local user name" -iF -- "$name"
else echo "the output could not be checked for pattern 1 (the local user name): it could not be read" >&2; unclean=1; fi
name=$(scutil --get LocalHostName 2>/dev/null) || name=''
if [ -n "$name" ]; then leak 2 "the host name" -iF -- "$name"
else echo "the output could not be checked for pattern 2 (the host name): it could not be read" >&2; unclean=1; fi
leak 3 "a path under /Users/" -F -- /Users/
leak 4 "a path under /home/" -F -- /home/
tz=$(readlink /etc/localtime 2>/dev/null) || tz=''
tz=${tz##*zoneinfo/}
case $tz in
  '' | /*) echo "the output could not be checked for patterns 5 and 6 (the host's time zone): it could not be read" >&2
    unclean=1 ;;
  Etc/*) ;; # no place
  */*) leak 5 "the host's time zone" -iF -- "$tz"
    places=() parts=()
    IFS=/ read -r -a parts <<<"${tz#*/}" || true
    for p in ${parts[@]+"${parts[@]}"}; do [ -z "$p" ] || places+=(-e "$(word "$p")" -e "$(word "${p//_/ }")"); done
    if [ "${#places[@]}" -gt 0 ]; then leak 6 "the host's time zone places" -iE "${places[@]}"
    else echo "the output could not be checked for pattern 6 (the host's time zone places): the zone names none" >&2
      unclean=1; fi ;;
  *) ;; # UTC, GMT: no place
esac
leak 7 "the battery's id" -E -- '\(id=[0-9]+\)'
rm -rf "$V"

if [ -n "$slept" ]; then
  echo "the host slept during the run; output kept in $STAGE, not in $DEST" >&2
  exit 3
fi
if [ -n "$timed_out" ]; then
  echo "the bench did not finish within ${LIMIT_S}s and was stopped; output kept in $STAGE, not in $DEST" >&2
  exit 4
fi
if [ -n "$gq_reasons" ]; then
  echo "the guest's package state changed during the bench or could not be read; output kept in $STAGE, not in $DEST:" >&2
  printf '%s\n' "$gq_reasons" >&2
  exit 12
fi
if [ -n "$unclean" ]; then
  echo "the output names the host, its user or its place, or could not be checked for them; output kept in $STAGE, not in $DEST" >&2
  exit 13
fi
rm -rf "$DEST" && mv "$STAGE" "$DEST"
echo "results in $DEST (bench exit $status)"
exit "$status"
