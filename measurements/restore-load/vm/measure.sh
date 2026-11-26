#!/usr/bin/env bash
# The restore VM's part of the restore-load measurement. run.sh calls it once
# per part, as root after setup.sh; every call appends raw records to
# OUT/samples.jsonl (one JSON object per line). The load is not started here:
# run.sh starts, reads and stops it around each series (see run.sh).
#
#   measure.sh prepare --out DIR --copies K [--quick]
#       empties OUT, writes the config record, boots the source microVM,
#       advances its counter COUNTER_TARGET times and snapshots it, checks
#       that the page-cache residency of the files every restore reads can be
#       read (load.py residency-check, a residency_check record; exits 1 when
#       it cannot), then makes one warm-up restore (arm "warmup", left out of
#       every table).
#   measure.sh series --out DIR --arm ARM --step STEP --rep R --copies K
#       one series: K copies restored one after the other and kept alive,
#       each from a pool network made before its window (compute-fork's
#       Slice 2 series, with restore-network's pool and pinned neighbour
#       entry); then every copy that did not answer is asked once more, and
#       the copies are removed. Before the first copy, the snapshot files and
#       the rootfs are read through once and their page-cache residency is
#       recorded (a cache record); a series record holds the VM's /proc/stat
#       and pressure readings before the first and after the last copy.
#   measure.sh finish --out DIR
#       writes the end record and removes what the copies left.
#
# Every restore is timed by mftool probe: its clock starts just before the
# restore command is executed and stops when GET /state first answers 200;
# its first request waits until the copy's pool network is claimed. As soon
# as the first answer arrives, mftool probe -pidfile reads the schedstat of
# the copy's Firecracker threads (threads_at_first_answer in the probe's
# result): the vCPU thread's run-queue wait is the time it was runnable and
# waiting for one of this VM's CPUs. Firecracker starts inside the window, so
# its counters are 0 at the window's start. This script only records;
# checks.py (through summarize.py) judges the records.
set -euo pipefail
SRC=$(cd "$(dirname "$0")/.." && pwd)
source "$SRC/vm/config.sh"
source "$SRC/vm/lib.sh"

CMD=${1:-}
shift || true
QUICK=0 OUT='' ARM='' STEP='' REP='' COPIES=''
while (($#)); do
  case $1 in
    --quick) QUICK=1 ;;
    --out) OUT=$2; shift ;;
    --arm) ARM=$2; shift ;;
    --step) STEP=$2; shift ;;
    --rep) REP=$2; shift ;;
    --copies) COPIES=$2; shift ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
  shift
done
[[ -n $OUT ]] || { echo "--out is required" >&2; exit 2; }
RUN=/run/mf-restore-load
MFT=$STATE/bin/mftool
SAMPLES=$OUT/samples.jsonl
HTTP_TIMEOUT=10

say() { printf '[measure] %s\n' "$*" >&2; }
emit() { jq -cn "$@" >>"$SAMPLES"; }
hcurl() { curl -fsS --max-time "$HTTP_TIMEOUT" "$@"; }
mono_ns() { local m; read -r m _ < <("$MFT" now); echo "$m"; }
ms_since() { echo $((($(mono_ns) - $1) / 1000)) | awk '{printf "%.3f", $1 / 1000}'; }
# The VM's /proc/stat, meminfo and pressure, without any load's processes.
vm_read() { python3 -I "$SRC/vm/load.py" read; }

cleanup() {
  pkill -9 -x firecracker 2>/dev/null || true
  pkill -9 -f "^$STATE/bin/" 2>/dev/null || true
  local ns
  for ns in $(ip netns list 2>/dev/null | awk '$1 ~ /^mf[0-9]+$/ {print $1}'); do
    fc_net_down "${ns#mf}"
  done
  rm -rf "$RUN"
}
trap cleanup EXIT
# A dropped SSH session (the host side killed or the host asleep) sends HUP;
# turning it into an exit runs the cleanup above.
trap 'exit 129' HUP INT TERM
cleanup
mkdir -p "$RUN/pool"

# --- snapshot ------------------------------------------------------------------
# snapshot: boots the source in mf0, advances its counter COUNTER_TARGET times
# and snapshots it to $STATE/snap.{vmstate,mem}; the source's /state at the
# snapshot is kept in $STATE/snap-state.json for every later call.
snapshot() {
  local url cfg t0 i st
  url=$(fc_url 0)
  cfg=$(fc_config)
  net_steps 0 >"$RUN/steps0"
  "$MFT" netup -steps "$RUN/steps0"
  "$MFT" probe -url "$url/state" -- \
    "$MFT" fc-boot -ns mf0 -sock "$RUN/fc0.sock" -config "$cfg" -log "$RUN/fc0.log" -pidfile "$RUN/fc0.pid" >/dev/null
  for ((i = 0; i < COUNTER_TARGET; i++)); do hcurl -X POST "$url/inc" >/dev/null; done
  st=$(hcurl "$url/state")
  rm -f "$STATE/snap.vmstate" "$STATE/snap.mem"
  t0=$(mono_ns)
  fc_api 0 PATCH /vm '{"state":"Paused"}'
  fc_api 0 PUT /snapshot/create \
    "{\"snapshot_type\":\"Full\",\"snapshot_path\":\"$STATE/snap.vmstate\",\"mem_file_path\":\"$STATE/snap.mem\"}"
  echo "$st" >"$STATE/snap-state.json"
  emit --arg ms "$(ms_since "$t0")" --argjson st "$st" --argjson mem "$(stat -c %s "$STATE/snap.mem")" \
    '{kind: "snapshot", create_ms: ($ms | tonumber), source_state: $st, memory_file_bytes: $mem}'
  say "snapshot: $st"
  fc_kill 0
  fc_net_down 0
}

# --- restores --------------------------------------------------------------------
# settle: waits SETTLE_S and prints its start and end readings, just before
# every timed window, after the copy's pool entry was made.
settle() {
  local s
  s=$(mono_ns)
  sleep "$SETTLE_S"
  jq -cn --argjson s "$s" --argjson e "$(mono_ns)" '{start_ns: $s, end_ns: $e}'
}

# restore_copy ARM STEP REP K: settles, restores copy K from the snapshot in
# namespace mfK (claimed from the pool) under mftool probe (which reads its
# Firecracker threads at the first answer), reads whether the pinned
# neighbour entry held, and writes the record: a sequence number, the settle's
# readings, the probe's result, mftool restore's readings, the pool entry's
# readings, and the state the copy must answer with (the source's at the
# snapshot). A copy that did not answer is queued for ask_again.
SEQ=0 PENDING=()
restore_copy() {
  local arm=$1 step=$2 rep=$3 k=$4 res times entry pin settled
  SEQ=$(($(wc -l <"$SAMPLES") + 1))
  fc_kill "$k"
  rm -f "$RUN/fc$k.times" "$RUN/fc$k.ready"
  entry=$(cat "$RUN/pool/entry-$k.json" 2>/dev/null) || entry=null
  settled=$(settle)
  res=$("$MFT" probe -url "$(fc_url "$k")/state" -start-file "$RUN/fc$k.ready" -pidfile "$RUN/fc$k.pid" -- \
    "$MFT" restore -ns "mf$k" -sock "$RUN/fc$k.sock" -snap "$STATE/snap.vmstate" -mem "$STATE/snap.mem" \
    -log "$RUN/fc$k.log" -pidfile "$RUN/fc$k.pid" -times "$RUN/fc$k.times" -ready "$RUN/fc$k.ready" \
    -claim "$(pool_claim "$k")") || true
  [[ -n $res ]] || res='{"ok":false,"error":"probe printed nothing"}'
  pin=$(pin_held "$k")
  times=$(cat "$RUN/fc$k.times" 2>/dev/null) || times=null
  [[ -n $times ]] || times=null
  emit --argjson seq "$SEQ" --arg arm "$arm" --arg step "$step" --argjson rep "$rep" --argjson k "$k" \
    --argjson p "$res" --argjson t "$times" --argjson e "$entry" --argjson pin "$pin" --argjson st "$SNAP_STATE" \
    --argjson settle "$settled" \
    '{seq: $seq, kind: "restore", arm: $arm, step: $step, rep: $rep, copy: $k, settle: $settle, probe: $p,
      times: $t, pool_entry: $e, pin_held: $pin,
      want: {counter: $st.counter, instance: $st.instance}}'
  jq -e .ok <<<"$res" >/dev/null || PENDING+=("$SEQ $k")
  say "$arm $step rep=$rep copy=$k ok=$(jq -r .ok <<<"$res") pin_held=$pin" \
    "first_response_ms=$(jq -r '.first_response_from_cmd_start_ms // "-"' <<<"$res")"
}

# ask_again: every copy that did not answer is asked once more (GET /state,
# HTTP_TIMEOUT) before the copies are removed, to tell a copy that hung for
# good from a slow one, as compute-fork does.
ask_again() {
  local e seq k rc st
  for e in ${PENDING[@]+"${PENDING[@]}"}; do
    read -r seq k <<<"$e"
    rc=0
    st=$(hcurl "$(fc_url "$k")/state") || rc=$?
    emit --argjson of "$seq" --argjson rc "$rc" --arg st "$st" --argjson to "$HTTP_TIMEOUT" \
      '{kind: "second_ask", of: $of, timeout_s: $to, answered: ($rc == 0), curl_rc: $rc,
        body: ($st | try fromjson catch null)}'
    say "asked again: seq=$seq copy=$k curl_rc=$rc"
  done
  PENDING=()
}

# teardown K...: stops copies K... and removes their networks, outside any window.
teardown() {
  local k
  for k in "$@"; do
    fc_kill "$k"
    fc_net_down "$k"
  done
}

# The files every restore reads: the snapshot's state and memory, and the rootfs.
CACHE_FILES=("$STATE/snap.vmstate" "$STATE/snap.mem" "$STATE/rootfs.ext4")

# cache_check: reads the files every restore reads once through, then records
# how much of each is in the page cache (load.py resident), so a series never
# starts with a cache the step before left cold; checks.py judges the share.
cache_check() {
  local res
  cat "${CACHE_FILES[@]}" >/dev/null
  res=$(python3 -I "$SRC/vm/load.py" resident "${CACHE_FILES[@]}") || res=null
  emit --arg arm "$ARM" --arg step "$STEP" --argjson rep "$REP" --argjson r "$res" \
    '{kind: "cache", arm: $arm, step: $step, rep: $rep, files: $r}'
}

series() {
  local k before ks
  for ((k = 1; k <= COPIES; k++)); do pool_add "$k"; done
  cache_check
  before=$(vm_read)
  for ((k = 1; k <= COPIES; k++)); do restore_copy "$ARM" "$STEP" "$REP" "$k"; done
  emit --arg arm "$ARM" --arg step "$STEP" --argjson rep "$REP" --argjson k "$COPIES" --argjson b "$before" \
    --argjson a "$(vm_read)" '{kind: "series", arm: $arm, step: $step, rep: $rep, copies: $k, before: $b, after: $a}'
  ask_again
  mapfile -t ks < <(seq 1 "$COPIES")
  teardown "${ks[@]}"
}

case $CMD in
  prepare)
    [[ -n $COPIES ]] || { echo "--copies is required" >&2; exit 2; }
    mkdir -p "$OUT"
    : >"$SAMPLES"
    emit --argjson q "$QUICK" --argjson copies "$COPIES" --argjson ct "$COUNTER_TARGET" --argjson mem "$FC_MEM_MIB" \
      --argjson vcpus "$FC_VCPUS" --arg started "$(date -u +%FT%TZ)" --argjson settle "$SETTLE_S" \
      --argjson ncpu "$(nproc)" \
      '{kind: "config", started: $started, quick: ($q == 1), copies: $copies, counter_target: $ct,
        guest_mem_mib: $mem, guest_vcpus: $vcpus, settle_s: $settle, restore_vm_cpus: $ncpu}'
    snapshot
    SNAP_STATE=$(<"$STATE/snap-state.json")
    # If mincore cannot tell dropped pages from cached ones for the files the
    # cache records read, every cache record would read full, so the run stops
    # before its first series.
    ok=1
    res=$(python3 -I "$SRC/vm/load.py" residency-check --dir "$STATE" "${CACHE_FILES[@]}") || ok=0
    [[ -z $res ]] || emit --argjson r "$res" '{kind: "residency_check"} + $r'
    ((ok)) || { say "residency unreadable: the run stops before its first series"; exit 1; }
    pool_add 1
    restore_copy warmup none 0 1
    ask_again
    teardown 1
    ;;
  series)
    [[ -n $ARM && -n $STEP && -n $REP && -n $COPIES ]] || { echo "series needs --arm --step --rep --copies" >&2; exit 2; }
    SNAP_STATE=$(<"$STATE/snap-state.json")
    say "== series: arm=$ARM step=$STEP rep=$REP copies=$COPIES"
    series
    ;;
  finish)
    emit --arg finished "$(date -u +%FT%TZ)" '{kind: "end", finished: $finished}'
    say "finished; checks.py judges the records (summarize.py)"
    ;;
  *) echo "usage: measure.sh prepare|series|finish --out DIR ..." >&2; exit 2 ;;
esac
