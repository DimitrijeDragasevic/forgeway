#!/usr/bin/env bash
# Browser determinism measurement. Usage: [RESULTS_DIR=results|results-repeat] run.sh [--quick]
#   --quick  5 runs per page per mode, output in .quick-results/ (git-ignored)
#   (none)   100 runs per page per mode, output in results/ (committed), or in results-repeat/ for a repeat run
# A run is accepted only when every step and every check passed and the host did not sleep during it. Only an
# accepted run replaces the destination; any other run is kept in .rejected/<time>-<reason>/ (git-ignored) and
# run.sh exits non-zero. Refuses to start on battery power at or below 50%, and keeps the host from idle sleep
# while it runs (caffeinate). Creates the Lima VM mf-browser-determinism if missing, reuses it otherwise, and
# stops again a VM it had to start. Nothing is installed on the host.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
VM=mf-browser-determinism
RESULTS_DIR=${RESULTS_DIR:-results}
case "$RESULTS_DIR" in results|results-repeat) ;; *) echo "RESULTS_DIR must be results or results-repeat" >&2; exit 2 ;; esac
case "${1:-}" in
  --quick) MODE=quick; DEST="$HERE/.quick-results" ;;
  "") MODE=full; DEST="$HERE/$RESULTS_DIR" ;;
  *) echo "usage: run.sh [--quick]" >&2; exit 2 ;;
esac

batt=$(pmset -g batt)
if grep -q "'Battery Power'" <<<"$batt"; then
  pct=$(grep -Eo '[0-9]+%' <<<"$batt" | head -1 | tr -d %)
  if [ "${pct:-0}" -le 50 ]; then echo "on battery power at ${pct:-?}%: not starting" >&2; exit 4; fi
fi
# A full run starts only on mains power: a Mac on battery that has idle-slept keeps returning to sleep.
if [ "$MODE" = full ] && ! grep -q "'AC Power'" <<<"$batt"; then echo "full run needs mains power: not starting" >&2; exit 4; fi
caffeinate -i -w $$ &

command -v limactl >/dev/null || { echo "limactl not found" >&2; exit 1; }
# A full run is made alone: another measurement machine running would share the host's CPU and disk.
others=$(limactl list --format '{{.Name}} {{.Status}}' | awk -v me="$VM" '$1 ~ /^mf-/ && $1 != me && $2 == "Running" {print $1}')
if [ "$MODE" = full ] && [ -n "$others" ]; then echo "other measurement machines running: $others: not starting" >&2; exit 5; fi
state=$(limactl list --format '{{.Status}}' "$VM" 2>/dev/null || true)
if [ -z "$state" ]; then
  echo "creating VM $VM"
  limactl create --name="$VM" --vm-type=vz --arch=aarch64 --cpus=4 --memory=4 --disk=30 \
    --mount-none --containerd=none --tty=false template:ubuntu-24.04
  state=Stopped
fi
if [ "$state" != Running ]; then
  echo "starting VM $VM"
  limactl start "$VM" --tty=false
  trap 'echo "stopping VM $VM"; limactl stop "$VM"' EXIT
fi

START_TS=$(date '+%Y-%m-%d %H:%M:%S'); START_BATT=$(pmset -g batt | head -2); START_VMS=$(limactl list)
STAGE="$HERE/.staging"; rm -rf "$STAGE"; mkdir -p "$STAGE"
"$HERE/vm/sync.sh"
limactl shell "$VM" -- bash -c 'bash "$HOME/bd/vm/provision.sh"'
set +e
limactl shell "$VM" -- bash -c "bash \"\$HOME/bd/vm/exec.sh\" bash vm/measure.sh $MODE" 2>&1 | tee "$STAGE/measure.log"
status=${PIPESTATUS[0]}
# Everything the VM produced is copied out whatever the outcome, so a rejected run can be examined.
limactl shell "$VM" -- bash -c "tar -C \"\$HOME/bd/res/$MODE\" -cf - ." | tar -C "$STAGE" -xf -
copied=$?
set -e

# Host power record: the VM is paused while the host sleeps, which changes timing-dependent results.
END_TS=$(date '+%Y-%m-%d %H:%M:%S')
{
  echo "run window: $START_TS .. $END_TS"
  echo "power at start:"; echo "$START_BATT"; echo "power at end:"; pmset -g batt | head -2
  echo "machines at start (limactl list):"; echo "$START_VMS"; echo "machines at end (limactl list):"; limactl list
  echo "host Sleep entries in the window (pmset -g log):"
  pmset -g log | awk -v s="$START_TS" -v e="$END_TS" '$3 ~ /^[+-][0-9]+$/ && $4 == "Sleep" && ($1 " " $2) >= s && ($1 " " $2) <= e' | cut -c1-200
  echo "(end of list)"
} > "$STAGE/host-power.txt"
{
  echo "host model: $(sysctl -n hw.model), $(sysctl -n machdep.cpu.brand_string), $(( $(sysctl -n hw.memsize) / 1073741824 )) GB memory"
  echo "host macOS: $(sw_vers -productVersion) (build $(sw_vers -buildVersion))"
  echo "lima: $(limactl --version)"
  echo "vm: $VM, vz, $(limactl list --format '{{.CPUs}} CPUs, {{.Memory}} bytes memory' "$VM")"
} > "$STAGE/host-info.txt"

reasons=()
if [ "$status" -ne 0 ]; then
  if grep -q '^CHECK FAILED' "$STAGE/checks.txt" 2>/dev/null; then reasons+=(checks-failed); else reasons+=(step-failed); fi
fi
[ "$copied" -eq 0 ] || reasons+=(copy-failed)
awk '/Sleep entries/{f=1;next} /end of list/{f=0} f' "$STAGE/host-power.txt" | grep -q . && reasons+=(host-slept)
if [ ${#reasons[@]} -gt 0 ]; then
  reason=$(IFS=+; echo "${reasons[*]}")
  mkdir -p "$HERE/.rejected"; KEPT="$HERE/.rejected/$(date '+%Y%m%d-%H%M%S')-$reason"
  mv "$STAGE" "$KEPT"
  echo "RUN REJECTED ($reason): output kept in $KEPT; $DEST is unchanged" >&2
  exit 3
fi
# Accepted: the previous results are moved aside, the new ones moved in, and only then the previous ones deleted.
OLD="$HERE/.replaced"
if [ -e "$OLD" ]; then echo "$OLD exists (an earlier replacement did not finish): restore it, then run again" >&2; exit 3; fi
[ ! -e "$DEST" ] || mv "$DEST" "$OLD"
mv "$STAGE" "$DEST"
rm -rf "$OLD"
echo "results in $DEST"
cat "$DEST/table.md" "$DEST/checks.txt"
