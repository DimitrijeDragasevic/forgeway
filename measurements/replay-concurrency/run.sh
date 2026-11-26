#!/usr/bin/env bash
# Replay-concurrency measurement. Runs everything inside the Lima VM
# mf-replay-concurrency (created on first use, reused after) and brings the
# raw output back. Nothing is installed on the host and no host directory is
# mounted in the VM: the tracked files go in and the results come out through
# limactl shell.
#
#   run.sh           full run (time limit 2 hours)                    -> results/
#   run.sh --quick   every arm of both jobs, a few runs each (limit 25 min) -> results-quick/
#
# Either form works from any directory. The VM is stopped when the script ends,
# whether it succeeds or not.
#
# Exit status: the bench's (0, or 1 when a check of vm/analysis.py failed);
# 2 refused before the VM is touched (a stray test variable, a full run off
# mains power or with uncommitted changes); 3 the host slept during the run;
# 4 the bench passed the time limit; 5 the code in the VM is not the code
# hashed on the host, before or after the bench; 6 the output names the local
# user. With 3 to 6 the output is kept in results*.incoming/, not results*/.
set -euo pipefail
SELF="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"
HERE=$(dirname "$SELF")
cd "$HERE"

# For test/exits.sh only, which runs the host side without a VM: RC_TEST_VM is
# a directory that stands in for the VM's home (and holds the results),
# RC_TEST_BENCH replaces the bench command (no single quotes),
# RC_TEST_PMSET_LOG and RC_TEST_PMSET_BATT files replace the output of
# pmset -g log and pmset -g batt, RC_TEST_LIMIT_S the time limit and
# RC_TEST_POLL_S the polling interval. A real run must not have its checks
# changed by a stray variable, so any of them without RC_TEST_VM is refused.
stray=$(compgen -e | grep '^RC_TEST_' || true)
if [ -z "${RC_TEST_VM:-}" ] && [ -n "$stray" ]; then
  echo "refusing to run: $(echo "$stray" | tr '\n' ' ')set without RC_TEST_VM; these variables are for test/exits.sh only" >&2
  exit 2
fi

# Keep the host awake: while the host sleeps the VM is paused.
if [ -z "${RC_AWAKE:-}" ] && command -v caffeinate >/dev/null; then
  RC_AWAKE=1 exec caffeinate -i "$SELF" "$@"
fi

VM=mf-replay-concurrency
QUICK=
DEST=results
LIMIT_S=7200 # the bench is abandoned after this long
case "${1:-}" in
  "") ;;
  --quick) QUICK=--quick DEST=results-quick LIMIT_S=1500 ;;
  *) echo "usage: $0 [--quick]" >&2; exit 2 ;;
esac
DEST="$HERE/$DEST"

FAKE=${RC_TEST_VM:-}
LIMIT_S=${RC_TEST_LIMIT_S:-$LIMIT_S}
POLL_S=${RC_TEST_POLL_S:-15}
BENCH=${RC_TEST_BENCH:-"python3 ~/rc/code/vm/bench.py --out ~/rc/out $QUICK"}

# The battery's id is a hardware serial: it is dropped before anything is written.
batt() {
  { if [ -n "${RC_TEST_PMSET_BATT:-}" ]; then cat "$RC_TEST_PMSET_BATT"; else pmset -g batt; fi; } 2>/dev/null |
    sed -E 's/\(id=[0-9]+\)/(id removed)/'
}
pmlog() { if [ -n "${RC_TEST_PMSET_LOG:-}" ]; then cat "$RC_TEST_PMSET_LOG"; else pmset -g log; fi; }

# A Mac on battery that has idle-slept keeps returning to sleep, so a full run
# starts only on mains power.
POWER_START=$(batt || true)
if [ -z "$QUICK" ] && [[ $(head -1 <<<"$POWER_START") != *"'AC Power'"* ]]; then
  echo "refusing to run: a full run needs mains power; pmset says: $(head -1 <<<"$POWER_START")" >&2
  exit 2
fi

# Which code makes the run: the commit, the number of uncommitted changes under
# this directory (a full run needs 0, so its results name a commit), and one
# SHA-256 over every tracked file of this directory outside results/ and
# README.md. Only those files are copied in: the README describes the method
# and is not run.
tracked() { git -C "$HERE" ls-files -z -- . ':!results' ':!README.md'; }
SRC_COMMIT=$(git -C "$HERE" rev-parse HEAD)
SRC_DIRTY=$(git -C "$HERE" status --porcelain -- . | wc -l | tr -d ' ')
SRC_HASH=$(tracked | (cd "$HERE" && xargs -0 shasum -a 256) | shasum -a 256 | cut -d' ' -f1)
if [ -z "$QUICK" ] && [ "$SRC_DIRTY" != 0 ]; then
  echo "refusing to run: a full run needs a clean tree; uncommitted changes under ${HERE##*/}/:" >&2
  git -C "$HERE" status --short -- . >&2
  exit 2
fi

if [ -n "$FAKE" ]; then
  in_vm() { HOME="$FAKE" bash -c "$1"; }
  DEST="$FAKE/$(basename "$DEST")"
else
  if ! limactl list -q 2>/dev/null | grep -qx "$VM"; then
    limactl create --name="$VM" --vm-type=vz --cpus=4 --memory=4 --disk=20 \
      --mount-none --plain --tty=false template://ubuntu-26.04
  fi
  if [ "$(limactl list --format '{{.Status}}' "$VM")" != Running ]; then
    limactl start --tty=false "$VM"
  fi
  trap 'limactl stop "$VM" >/dev/null 2>&1 || true' EXIT
  in_vm() { limactl shell --workdir=/ "$VM" bash -c "$1"; }
fi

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

# The tracked files go to ~/rc/code with no extended attributes, macOS
# metadata or host owner names; the same hash is then taken over the copies:
# what runs is what was hashed.
in_vm 'rm -rf ~/rc/code && mkdir -p ~/rc/code'
tracked | (cd "$HERE" && COPYFILE_DISABLE=1 tar --null -T - --no-xattrs --no-mac-metadata --no-acls \
  --uid 0 --gid 0 --uname root --gname root -cf -) | in_vm 'tar -xf - -C ~/rc/code'
guest_hash() { tracked | in_vm 'cd ~/rc/code && xargs -0 sha256sum | sha256sum | cut -d" " -f1'; }
GUEST_BEFORE=$(guest_hash)
if [ "$GUEST_BEFORE" != "$SRC_HASH" ]; then
  echo "the files in the VM do not match the source hash ($GUEST_BEFORE against $SRC_HASH); nothing was run" >&2
  exit 5
fi
[ -n "$FAKE" ] || in_vm 'bash ~/rc/code/vm/provision.sh'

# The bench runs detached inside the VM and the host only polls for its exit
# status, so a dropped SSH session (the host sleeping, for one) does not end
# the run. setsid makes the bench's shell lead its own process group, whose
# number it writes to ~/rc/bench.pid (outside the output); a bench past its
# limit is stopped by that group alone. Only the setsid command goes in the
# background (the braces), so no shell holds the session open.
in_vm "rm -rf ~/rc/out ~/rc/bench.pid && mkdir -p ~/rc/out && { setsid nohup bash -c 'echo \$\$ > ~/rc/bench.pid; { $BENCH; } > ~/rc/out/console.log 2>&1; echo \$? > ~/rc/out/exit-status' >/dev/null 2>&1 < /dev/null & }"
shown=0
began=$SECONDS
timed_out=
until in_vm 'test -f ~/rc/out/exit-status' 2>/dev/null; do
  if [ $((SECONDS - began)) -gt "$LIMIT_S" ]; then
    timed_out=1
    in_vm 'kill -TERM -- -"$(cat ~/rc/bench.pid)" 2>/dev/null || true' || true
    break
  fi
  sleep "$POLL_S"
  n=$(in_vm "wc -l < ~/rc/out/console.log" 2>/dev/null || echo "$shown")
  if [ "$n" -gt "$shown" ]; then in_vm "sed -n '$((shown + 1)),${n}p' ~/rc/out/console.log" 2>/dev/null && shown=$n; fi
done
in_vm "sed -n '$((shown + 1)),\$p' ~/rc/out/console.log" || true
status=$(in_vm 'cat ~/rc/out/exit-status 2>/dev/null' || true)
GUEST_AFTER=$(guest_hash || true)
END=$(date '+%Y-%m-%d %H:%M:%S')

# The output lands in a staging directory and replaces $DEST only once every
# check below has accepted it, so a rejected run never sits in results/.
STAGE="$DEST.incoming"
rm -rf "$STAGE" && mkdir -p "$STAGE"
in_vm 'tar -C ~/rc/out -cf - .' | tar -xf - -C "$STAGE"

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
  echo "run start $START"
  echo "run end   $END"
  echo "source commit: $SRC_COMMIT"
  echo "uncommitted changes under ${HERE##*/}/ at start: $SRC_DIRTY"
  echo "source hash (SHA-256 over the sha256sum lines of the tracked files outside results/ and README.md): $SRC_HASH"
  echo "guest hash before the bench: $GUEST_BEFORE"
  echo "guest hash after the bench:  $GUEST_AFTER"
  echo "power at start:"; echo "$POWER_START"
  echo "power at end:"; batt || true
  echo "Lima machines at start:"; echo "$VMS_START"
  echo "Lima machines at end:"; machines || true
  if ((sleeplog_ok)); then
    echo "host sleep entries between start and end (pmset -g log): ${slept:-none}"
  else
    echo "host sleep entries between start and end: unknown (pmset -g log failed)"
  fi
  [ -z "$timed_out" ] || echo "the bench passed the time limit of ${LIMIT_S}s and was stopped"
} > "$STAGE/host.txt"

# A sleep is checked before the time limit, since a long host sleep also
# passes the limit. A sleep log that cannot be read cannot show there was none.
if [ -n "$slept" ] || ! ((sleeplog_ok)); then
  echo "the host slept during the run, or pmset -g log could not be read; output kept in $STAGE, not in $DEST" >&2
  exit 3
fi
if [ -n "$timed_out" ]; then
  echo "the bench did not finish within ${LIMIT_S}s and was stopped; output kept in $STAGE, not in $DEST" >&2
  exit 4
fi
if [ "$GUEST_AFTER" != "$SRC_HASH" ]; then
  echo "the code in the VM changed during the bench ($GUEST_AFTER against $SRC_HASH); output kept in $STAGE, not in $DEST" >&2
  exit 5
fi
# The output is committed, so it must not name the local user (Lima names the
# VM's user after the host's). Archives are searched inside.
named=$(grep -rliF "$(id -un)" "$STAGE" || true)
for t in "$STAGE"/*.tar.gz; do
  [ -e "$t" ] || continue
  if tar -xzOf "$t" | grep -qiF "$(id -un)"; then named="$named $t"; fi
done
if [ -n "$named" ]; then
  echo "the output names the local user; output kept in $STAGE, not in $DEST:" $named >&2
  exit 6
fi
rm -rf "$DEST" && mv "$STAGE" "$DEST"
echo "results in $DEST (bench exit ${status:-missing})"
exit "${status:-1}"
