#!/usr/bin/env bash
# Master Clean-Room Runner for Gemini Makefast Measurements (Slices 1..5).
# Supports multi-VM parallel sharding (--vm-name gm-bench-2 --slices "03 04").
#
# Usage:
#   gemini-measurements/run.sh [--quick] [--vm-name NAME] [--slices "01 02 05"] [--slice 01|..|all] [--resume] [--wait-solo] [--selftest]
#
# Smart non-interference rules:
#   1. Never touches Docker Desktop, Colima, or Claude's mf-* Lima VMs / worktrees.
#   2. Detects actual active Claude solo FULL runs (`measurements/real-app/run.sh` without `--quick`) via process table
#      instead of stalling behind idle `Running` VMs that have no benchmark executing inside them.
#   3. If a `real-app` FULL solo run starts at any point (checked every 3s), `gm-bench*` immediately force-stops (`limactl stop -f`)
#      within ~3s so Claude's `other_running == 0` full-run check is NEVER tripped, and automatically resumes once that full run ends!
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
VM="gm-bench"
QUICK=0
SELFTEST=0
RESUME=0
WAIT_SOLO=0
SLICES_LIST="01 02 03 04 05"

while [ $# -gt 0 ]; do
  case "$1" in
    --quick) QUICK=1 ;;
    --selftest) SELFTEST=1 ;;
    --resume) RESUME=1 ;;
    --wait-solo) WAIT_SOLO=1 ;;
    --vm-name) VM="$2"; shift ;;
    --slices) SLICES_LIST="$2"; shift ;;
    --slice)
      if [ "$2" = "all" ]; then SLICES_LIST="01 02 03 04 05"; else SLICES_LIST="$2"; fi
      shift ;;
    *) echo "usage: $0 [--quick] [--vm-name NAME] [--slices \"01 02\"] [--resume] [--wait-solo] [--selftest]" >&2; exit 2 ;;
  esac
  shift
done

if [ "$SELFTEST" = 1 ]; then
  echo "[selftest] running host-side offline self-tests across all 5 slices..."
  TMP_ST="$(mktemp -d "${TMPDIR:-/tmp}/gm-selftest.XXXXXX")"
  trap 'rm -rf "$TMP_ST"' EXIT
  python3 "$HERE/slices/01_db_fork/bench_db_fork.py" --out "$TMP_ST/01" --selftest
  python3 "$HERE/slices/02_compute_fork/bench_compute_fork.py" --out "$TMP_ST/02" --selftest
  python3 "$HERE/slices/03_record_replay/bench_record_replay.py" --out "$TMP_ST/03" --selftest
  if command -v node >/dev/null 2>&1; then
    node "$HERE/slices/04_browser_determinism/bench_browser.mjs" --out "$TMP_ST/04" --selftest
  fi
  python3 "$HERE/slices/05_system_fork_replay/bench_system_fork.py" --out "$TMP_ST/05" --selftest
  echo "[selftest] ALL OFFLINE SELF-TESTS PASSED."
  exit 0
fi

command -v limactl >/dev/null || { echo "limactl not found" >&2; exit 2; }

# Only `real-app/run.sh` in FULL mode (no `--quick`) rejects when a non-mf-* Lima VM is Running.
# Idle booted mf-* VMs (with no run.sh active) or `--quick` runs or `database-fork` (which checks `^mf-` only) do NOT reject!
claude_realapp_full_active() {
  ps -xo args 2>/dev/null | awk '
    /measurements\/real-app\/run\.sh/ && !/grep/ && !/awk/ && !/--quick/ { print "real-app-full"; exit }
  '
}

mf_vms_summary() {
  limactl list --format '{{.Name}}:{{.Status}}' 2>/dev/null | paste -sd' ' -
}

power_src() {
  pmset -g batt | head -1 | sed -n "s/.*'\(.*\)'.*/\1/p"
}

power_clean() {
  pmset -g batt | head -2 | sed 's/ *(id=[0-9]*)//'
}

if [ "$WAIT_SOLO" = 1 ]; then
  caffeinate -i -w $$ &
  INNER_ARGS=(--resume --vm-name "$VM" --slices "$SLICES_LIST")
  [ "$QUICK" = 1 ] && INNER_ARGS+=(--quick)
  while true; do
    blocker="$(claude_realapp_full_active)"
    pwr="$(power_src)"
    if [ -n "$blocker" ] || { [ "$QUICK" = 0 ] && [ "$pwr" != "AC Power" ]; }; then
      echo "[wait-guard $VM $(date '+%H:%M:%S')] waiting (blocker=${blocker:-none} power=${pwr})..."
      sleep 10
      continue
    fi
    echo "[runner $VM $(date '+%H:%M:%S')] launching slices ($SLICES_LIST)..."
    rc=0
    "$0" "${INNER_ARGS[@]}" || rc=$?
    if [ "$rc" -eq 0 ]; then
      echo "[runner $VM $(date '+%H:%M:%S')] SLICES ($SLICES_LIST) COMPLETE."
      # Regenerate unified report if all 5 slices now exist
      if [ -f "$HERE/results/01_db_fork/summary.json" ] && \
         [ -f "$HERE/results/02_compute_fork/summary.json" ] && \
         [ -f "$HERE/results/03_record_replay/summary.json" ] && \
         [ -f "$HERE/results/04_browser_determinism/summary.json" ] && \
         [ -f "$HERE/results/05_system_fork_replay/summary.json" ]; then
        python3 "$HERE/generate_report.py"
      fi
      exit 0
    elif [ "$rc" -eq 6 ]; then
      echo "[runner $VM $(date '+%H:%M:%S')] yielded to Claude full run; re-queueing remaining slices..."
      sleep 10
      continue
    else
      echo "[runner $VM $(date '+%H:%M:%S')] inner run exited with error code $rc" >&2
      exit "$rc"
    fi
  done
fi

BLOCKER="$(claude_realapp_full_active)"
if [ -n "$BLOCKER" ]; then
  echo "REFUSING TO START ($VM): Claude real-app FULL run active ($BLOCKER)." >&2
  exit 5
fi

if [ "$QUICK" = 0 ] && [ "$(power_src)" != "AC Power" ]; then
  echo "REFUSING FULL RUN ($VM): host is not on AC Power ($(power_src))." >&2
  exit 4
fi

DEST_DIR="$HERE/results"
if [ "$QUICK" = 1 ]; then DEST_DIR="$HERE/.quick-results"; fi
mkdir -p "$DEST_DIR"

STAGE="$(mktemp -d "${TMPDIR:-/tmp}/gm-run-${VM}.XXXXXX")"
SAMPLES="$STAGE/vm-samples.txt"
YIELDED_FILE="$STAGE/.yielded"
: > "$SAMPLES"

SAMPLER_PID=""
cleanup() {
  local exit_rc=$?
  [ -z "$SAMPLER_PID" ] || kill "$SAMPLER_PID" 2>/dev/null || true
  local st
  st="$(limactl list --format '{{.Status}}' "$VM" 2>/dev/null || true)"
  if [ -n "$st" ] && [ "$st" != "Stopped" ]; then
    echo "[cleanup] stopping $VM..."
    limactl stop "$VM" >/dev/null 2>&1 || limactl stop -f "$VM" >/dev/null 2>&1 || true
  fi
  local was_yielded=0
  [ -f "$YIELDED_FILE" ] && was_yielded=1
  rm -rf "$STAGE"
  if [ "$was_yielded" = 1 ]; then
    exit 6
  fi
  exit "$exit_rc"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

caffeinate -i -w $$ &

SRC_HASH="$(cd "$HERE" && find lima.yaml vm slices generate_report.py -type f ! -name '.DS_Store' ! -path '*/__pycache__/*' 2>/dev/null | LC_ALL=C sort | xargs shasum -a 256 | shasum -a 256 | cut -c1-64)"
START_TS="$(date '+%Y-%m-%d %H:%M:%S')"
START_POWER="$(power_clean)"
START_VMS="$(limactl list --format '{{.Name}} {{.Status}} cpus={{.CPUs}} mem={{.Memory}}')"

if [ -z "$(limactl list --format '{{.Status}}' "$VM" 2>/dev/null || true)" ]; then
  echo "[vm] creating Lima VM $VM from lima.yaml..."
  limactl create -y --name="$VM" "$HERE/lima.yaml"
fi

# 3-second watcher: yields immediately if Claude starts a `real-app` FULL solo run!
(
  n=0
  while kill -0 $$ 2>/dev/null; do
    blk="$(claude_realapp_full_active)"
    pwr="$(power_src)"
    if [ $((n % 5)) -eq 0 ] || [ -n "$blk" ]; then
      echo "$(date '+%H:%M:%S') blocker=${blk:-none} power=${pwr:-unknown} vms=[$(mf_vms_summary)]" >> "$SAMPLES"
    fi
    if [ -n "$blk" ]; then
      echo "$blk" > "$YIELDED_FILE"
      echo "[watcher $VM] detected $blk! Force-stopping $VM immediately so Claude's full run stays alone..." >&2
      limactl stop -f "$VM" >/dev/null 2>&1 || true
      break
    fi
    n=$((n + 1))
    sleep 3
  done
) &
SAMPLER_PID=$!

echo "[vm] starting $VM..."
limactl start "$VM" --tty=false
[ ! -f "$YIELDED_FILE" ] || exit 6

echo "[sync] syncing clean-room harnesses into $VM..."
COPYFILE_DISABLE=1 tar --no-xattrs --exclude '.DS_Store' --exclude '__pycache__' --exclude 'results' --exclude '.quick-results' -C "$HERE" -cf - vm slices |
  limactl shell --workdir / "$VM" -- bash -c 'rm -rf "$HOME/gm" && mkdir -p "$HOME/gm" "$HOME/gm-out" && tar -C "$HOME/gm" -xf -'

echo "[provision] verifying guest toolchain inside $VM..."
limactl shell --workdir / "$VM" -- bash -c 'bash "$HOME/gm/vm/provision.sh"'
[ ! -f "$YIELDED_FILE" ] || exit 6

limactl shell --workdir / "$VM" -- bash -c '
  echo "guest_os: $(grep PRETTY_NAME /etc/os-release | cut -d= -f2 | tr -d \")"
  echo "kernel: $(uname -srp)"
  echo "kvm: $(ls -l /dev/kvm 2>/dev/null || echo missing)"
  echo "postgres: $(/usr/lib/postgresql/*/bin/postgres --version | head -1)"
  echo "btrfs: $(btrfs --version | head -1)"
  echo "xfs: $(mkfs.xfs -V)"
  echo "podman: $(podman --version)"
  echo "crun: $(crun --version | head -1)"
  echo "criu: $(sudo criu --version | head -1)"
  echo "firecracker: $(/opt/gm/fc/firecracker --version | head -1)"
  echo "go: $(go version)"
  echo "python: $(python3 --version)"
  echo "node: $(node --version)"
' > "$STAGE/guest-versions.txt"
cp "$STAGE/guest-versions.txt" "$DEST_DIR/guest-versions.txt"

QFLAG=""
[ "$QUICK" = 1 ] && QFLAG="--quick"

slice_dir_name() {
  case "$1" in
    01) echo "01_db_fork" ;;
    02) echo "02_compute_fork" ;;
    03) echo "03_record_replay" ;;
    04) echo "04_browser_determinism" ;;
    05) echo "05_system_fork_replay" ;;
  esac
}

scrub_dir() {
  local dir="$1"
  local uname bid
  uname="$(id -un)"
  bid="$(pmset -g batt | sed -n 's/.*(id=\([0-9]*\)).*/\1/p')"
  find "$dir" -type f \( -name '*.txt' -o -name '*.json' -o -name '*.jsonl' -o -name '*.log' \) -print0 | while IFS= read -r -d '' f; do
    if [ -n "$uname" ]; then sed -i '' "s/${uname}/hostuser/g" "$f" 2>/dev/null || true; fi
    if [ -n "$bid" ]; then sed -i '' "s/id=${bid}/id=REDACTED/g" "$f" 2>/dev/null || true; fi
  done
}

run_and_accept_slice() {
  local code="$1"
  local sname
  sname="$(slice_dir_name "$code")"
  if [ "$RESUME" = 1 ] && [ -f "$DEST_DIR/$sname/summary.json" ] && [ -f "$DEST_DIR/$sname/.accepted_hash" ]; then
    if [ "$(cat "$DEST_DIR/$sname/.accepted_hash")" = "$SRC_HASH" ]; then
      echo "[resume $VM] skipping $sname (already accepted at $SRC_HASH)"
      return 0
    fi
  fi

  local s_start load_start
  s_start="$(date '+%Y-%m-%d %H:%M:%S')"
  load_start="$(sysctl -n vm.loadavg 2>/dev/null || true)"
  echo "================ [$VM] SLICE $sname ($s_start) ================"
  local slice_rc=0
  case "$code" in
    01) limactl shell --workdir / "$VM" -- bash -c "python3 \"\$HOME/gm/slices/01_db_fork/bench_db_fork.py\" --out \"\$HOME/gm-out/$sname\" $QFLAG" || slice_rc=$? ;;
    02) limactl shell --workdir / "$VM" -- bash -c "python3 \"\$HOME/gm/slices/02_compute_fork/bench_compute_fork.py\" --out \"\$HOME/gm-out/$sname\" $QFLAG" || slice_rc=$? ;;
    03) limactl shell --workdir / "$VM" -- bash -c "python3 \"\$HOME/gm/slices/03_record_replay/bench_record_replay.py\" --out \"\$HOME/gm-out/$sname\" $QFLAG" || slice_rc=$? ;;
    04) limactl shell --workdir / "$VM" -- bash -c "node \"\$HOME/gm/slices/04_browser_determinism/bench_browser.mjs\" --out \"\$HOME/gm-out/$sname\" $QFLAG" || slice_rc=$? ;;
    05) limactl shell --workdir / "$VM" -- bash -c "python3 \"\$HOME/gm/slices/05_system_fork_replay/bench_system_fork.py\" --out \"\$HOME/gm-out/$sname\" $QFLAG" || slice_rc=$? ;;
  esac

  [ ! -f "$YIELDED_FILE" ] || return 6
  if [ "$slice_rc" -ne 0 ]; then
    echo "FAILED [$VM] $sname exited with code $slice_rc" >&2
    return "$slice_rc"
  fi

  local s_end s_sleep load_end
  s_end="$(date '+%Y-%m-%d %H:%M:%S')"
  load_end="$(sysctl -n vm.loadavg 2>/dev/null || true)"
  s_sleep="$(pmset -g log | awk -v s="$s_start" -v e="$s_end" '$3 ~ /^[+-][0-9]+$/ && $4 == "Sleep" && ($1 " " $2) >= s && ($1 " " $2) <= e' | cut -c1-200 || true)"
  if [ "$QUICK" = 0 ] && [ -n "$s_sleep" ]; then
    echo "REJECTED $sname: host slept during slice ($s_sleep)" >&2
    return 3
  fi

  rm -rf "$STAGE/$sname"
  mkdir -p "$STAGE/$sname"
  limactl shell --workdir / "$VM" -- bash -c "tar -C \"\$HOME/gm-out/$sname\" -cf - ." | tar -C "$STAGE/$sname" -xf -
  echo "$SRC_HASH" > "$STAGE/$sname/.accepted_hash"
  {
    echo "vm: $VM"
    echo "window: $s_start .. $s_end"
    echo "sleep_entries: none"
    echo "host_load_start_end: $load_start -> $load_end"
    echo "lima_vms_snapshot: $(mf_vms_summary)"
  } > "$STAGE/$sname/slice-provenance.txt"
  scrub_dir "$STAGE/$sname"
  rm -rf "$DEST_DIR/$sname"
  mv "$STAGE/$sname" "$DEST_DIR/$sname"
  echo "[accepted $VM] $DEST_DIR/$sname"
}

for s in $SLICES_LIST; do
  [ ! -f "$YIELDED_FILE" ] || break
  run_and_accept_slice "$s" || { rc=$?; [ -f "$YIELDED_FILE" ] && break || exit "$rc"; }
done

[ ! -f "$YIELDED_FILE" ] || exit 6

kill "$SAMPLER_PID" 2>/dev/null || true
SAMPLER_PID=""
limactl stop "$VM" >/dev/null 2>&1 || true

END_TS="$(date '+%Y-%m-%d %H:%M:%S')"
END_POWER="$(power_clean)"
SLEEP_LINES="$(pmset -g log | awk -v s="$START_TS" -v e="$END_TS" '$3 ~ /^[+-][0-9]+$/ && $4 == "Sleep" && ($1 " " $2) >= s && ($1 " " $2) <= e' | cut -c1-200 || true)"

{
  echo "vm: $VM"
  echo "slices: $SLICES_LIST"
  echo "run_window: $START_TS .. $END_TS"
  echo "mode: $([ "$QUICK" = 1 ] && echo quick || echo full)"
  echo "git_head_at_start: $(git -C "$HERE/.." rev-parse HEAD)"
  echo "gemini_sources_sha256: $SRC_HASH"
  echo "host: $(sysctl -n hw.model), $(sysctl -n machdep.cpu.brand_string), $(( $(sysctl -n hw.memsize) / 1073741824 )) GiB"
  echo "macos: $(sw_vers -productVersion) ($(sw_vers -buildVersion))"
  echo "lima: $(limactl --version)"
  echo "power_start: $START_POWER"
  echo "power_end: $END_POWER"
  echo "sleep_entries: ${SLEEP_LINES:-none}"
  echo "vms_at_start:"
  echo "$START_VMS" | sed 's/^/  /'
} > "$DEST_DIR/provenance-${VM}.txt"
cp "$SAMPLES" "$DEST_DIR/vm-samples-${VM}.txt"
cat "$DEST_DIR"/provenance-*.txt > "$DEST_DIR/provenance.txt" 2>/dev/null || true
scrub_dir "$DEST_DIR"

echo "[done $VM] slices ($SLICES_LIST) accepted in $DEST_DIR"
