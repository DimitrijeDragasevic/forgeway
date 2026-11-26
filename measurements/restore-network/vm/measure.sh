#!/usr/bin/env bash
# Runs the three parts of the restore-network measurement inside the VM and
# writes raw records to $OUT/samples.jsonl (one JSON object per line). Runs
# as root after setup.sh.
#
#   measure.sh --out DIR [--quick]
#
# 1. network: Firecracker snapshot restores timed with their network setup
#    inside the window. cold: mftool restore runs the setup steps (namespace,
#    tap, the guest's pinned neighbour entry, veth, addresses, forwarding, NAT
#    rule) and then loads the snapshot.
#    pool: the namespace was made earlier by pool_add, and mftool restore only
#    claims it. Single restores (one copy alive) and series (COPIES copies
#    kept alive), the two modes alternating which goes first.
# 2. tcp: a guest that holds a TCP connection to a database, restored.
#    dbext: the database is outside the microVM; each restored copy gets a
#    forked database (a new mfdb process at the snapshot's value) on the same
#    address, and makes one call without retry (stale) or with retry.
#    dbin: the database runs inside the microVM, so the snapshot takes it and
#    both ends of the connection (cosnap); plus one check that two copies
#    alive at once each have their own database.
# 3. mptcp: the service run natively in the VM, with Go's default (MPTCP on
#    listeners since Go 1.24) and with GODEBUG=multipathtcp=0, checkpointed
#    with criu dump and, when the dump works, restored with criu restore.
#
# Every restore is timed by mftool probe: its clock starts just before the
# restore command is executed and stops when GET /state first answers 200;
# its first request waits until the copy's network is set up or claimed, in
# both modes. A copy that does not answer is asked once more before its
# series is removed (ask_again). Every timed restore follows SETTLE_S of
# waiting (settle), after its pool entry was made, in both modes, so the
# kernel's destruction of earlier namespaces finishes outside the window.
# mftool restore writes its own monotonic readings (setup steps or claim,
# Firecracker start, API socket, snapshot loaded), so checks.py can show that
# the window holds the network setup it claims to. This script only records;
# checks.py (through summarize.py) judges the records.
set -euo pipefail
SRC=$(cd "$(dirname "$0")/.." && pwd)
source "$SRC/vm/config.sh"
source "$SRC/vm/lib.sh"

QUICK=0 OUT=''
while (($#)); do
  case $1 in
    --quick) QUICK=1 ;;
    --out) OUT=$2; shift ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
  shift
done
[[ -n $OUT ]] || { echo "--out is required" >&2; exit 2; }
# RUNS: single restores per network mode, and calls per TCP variant.
# SERIES: copy series per network mode, of COPIES copies each.
# REPS: checkpoints per MPTCP variant.
if ((QUICK)); then
  RUNS=1 SERIES=1 COPIES=3 REPS=1
else
  RUNS=5 SERIES=5 COPIES=10 REPS=5
fi
RUN=/run/mf-restore-network
MFT=$STATE/bin/mftool
SAMPLES=$OUT/samples.jsonl
HTTP_TIMEOUT=10
# A POST /db with retry makes up to 3 attempts of at most 2 s (dial) + 5 s (answer).
CALL_TIMEOUT=30

say() { printf '[measure] %s\n' "$*" >&2; }
emit() { jq -cn "$@" >>"$SAMPLES"; }
hcurl() { curl -fsS --max-time "$HTTP_TIMEOUT" "$@"; }
mono_ns() { local m; read -r m _ < <("$MFT" now); echo "$m"; }
ms_since() { echo $((($(mono_ns) - $1) / 1000)) | awk '{printf "%.3f", $1 / 1000}'; }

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
mkdir -p "$OUT/criu-logs" "$RUN/pool"
: >"$SAMPLES"

emit --argjson q "$QUICK" --argjson runs "$RUNS" --argjson series "$SERIES" --argjson copies "$COPIES" \
  --argjson reps "$REPS" --argjson ct "$COUNTER_TARGET" --argjson mem "$FC_MEM_MIB" --arg started "$(date -u +%FT%TZ)" \
  --argjson settle "$SETTLE_S" \
  '{kind: "config", started: $started, quick: ($q == 1), runs: $runs, series: $series, copies: $copies, reps: $reps,
    counter_target: $ct, guest_mem_mib: $mem, settle_s: $settle}'

# wait_for CMD...: runs CMD every 50 ms until it succeeds, for up to 10 s.
wait_for() {
  local i
  for ((i = 0; i < 200; i++)); do "$@" >/dev/null 2>&1 && return 0; sleep 0.05; done
  return 1
}

# --- databases (stand-in mfdb, outside the microVM) --------------------------
# db_start K INSTANCE VALUE: an mfdb in namespace mfK on the tap address the
# guest dials, starting at VALUE, with its state in $RUN/dbK.json.
db_start() {
  rm -f "$RUN/db$1.json"
  ip netns exec "mf$1" setsid "$STATE/bin/mfdb" -listen "172.16.0.1:$DB_PORT" -instance "$2" -value "$3" \
    -stats "$RUN/db$1.json" </dev/null >"$RUN/db$1.log" 2>&1 &
  wait_for test -s "$RUN/db$1.json" || { say "mfdb $2 did not start: $(cat "$RUN/db$1.log")"; return 1; }
}
db_stats() { cat "$RUN/db$1.json" 2>/dev/null || echo null; }
db_stop() {
  local pid
  pid=$(jq -r .pid "$RUN/db$1.json" 2>/dev/null) || return 0
  pid_gone "$pid"
  rm -f "$RUN/db$1.json"
}

db_connected() { hcurl "$1/state" | jq -e .db.connected; }

# --- snapshots --------------------------------------------------------------
# snapshot MODE: boots the source in mf0, advances it COUNTER_TARGET times and
# snapshots it to $STATE/snap-MODE.{vmstate,mem}. plain advances the counter
# (POST /inc); dbext and dbin call the database (POST /db), so the source
# holds a connection that has carried traffic. Sets SNAP_STATE (the source's
# /state at the snapshot) and, for dbext and dbin, SNAP_VALUE (the database's
# value at the snapshot) and SNAP_DB (the instance that answered).
snapshot() {
  local m=$1 url cfg t0 i call=null
  url=$(fc_url 0)
  cfg=$(fc_config "$m")
  fc_kill 0
  "$MFT" probe -url "$url/state" -- \
    "$MFT" fc-boot -ns mf0 -sock "$RUN/fc0.sock" -config "$cfg" -log "$RUN/fc0-$m.log" -pidfile "$RUN/fc0.pid" >/dev/null
  if [[ $m == plain ]]; then
    for ((i = 0; i < COUNTER_TARGET; i++)); do hcurl -X POST "$url/inc" >/dev/null; done
  else
    wait_for db_connected "$url" ||
      { say "the $m source did not connect to its database"; return 1; }
    for ((i = 0; i < COUNTER_TARGET; i++)); do
      call=$(curl -fsS --max-time "$CALL_TIMEOUT" -X POST "$url/db?retry=0")
      jq -e .ok <<<"$call" >/dev/null || { say "the $m source's database call failed: $call"; return 1; }
    done
    SNAP_VALUE=$(jq -r .reply.value <<<"$call") SNAP_DB=$(jq -r .reply.instance <<<"$call")
  fi
  SNAP_STATE=$(hcurl "$url/state")
  rm -f "$STATE/snap-$m.vmstate" "$STATE/snap-$m.mem"
  t0=$(mono_ns)
  fc_api 0 PATCH /vm '{"state":"Paused"}'
  fc_api 0 PUT /snapshot/create \
    "{\"snapshot_type\":\"Full\",\"snapshot_path\":\"$STATE/snap-$m.vmstate\",\"mem_file_path\":\"$STATE/snap-$m.mem\"}"
  emit --arg m "$m" --arg ms "$(ms_since "$t0")" --argjson st "$SNAP_STATE" --argjson last "$call" \
    --argjson mem "$(stat -c %s "$STATE/snap-$m.mem")" \
    '{kind: "snapshot", mode: $m, create_ms: ($ms | tonumber), source_state: $st, last_db_call: $last,
      memory_file_bytes: $mem}'
  say "snapshot $m: $(jq -c . <<<"$SNAP_STATE")"
  fc_kill 0
}

# --- restores -----------------------------------------------------------------
# settle: waits SETTLE_S and prints its start and end readings. restore_copy
# runs it just before every timed window, after any pool entry was made, so
# both modes get the same slack for the kernel's asynchronous destruction of
# earlier namespaces (fc_net_down), which takes the same lock as a setup.
settle() {
  local s
  s=$(mono_ns)
  sleep "$SETTLE_S"
  jq -cn --argjson s "$s" --argjson e "$(mono_ns)" '{start_ns: $s, end_ns: $e}'
}

# restore_copy KIND GROUP MODE RUN SERIES K SNAPSHOT: settles, then restores
# copy K from snap-SNAPSHOT in namespace mfK under mftool probe, and sets REC
# to the record (not yet written): a sequence number, the settle's readings,
# the probe's result, mftool restore's readings, for a pool restore the
# readings of the entry's earlier setup, whether the guest's pinned neighbour
# entry held at the first answer, and the state the copy must answer with (the
# source's at the snapshot). checks.py checks that the settle came after the
# pool entry and before the window.
# The probe's clock starts with mftool restore, but its first request waits
# for the ready file mftool restore creates once the network is set up or
# claimed (see runProbe in mftool), the same in both modes. A copy that did
# not answer is queued for ask_again.
SEQ=0 PENDING=()
restore_copy() {
  local kind=$1 group=$2 mode=$3 run=$4 series=$5 k=$6 snap=$7 res times entry=null net pin settled
  SEQ=$((SEQ + 1))
  fc_kill "$k"
  rm -f "$RUN/fc$k.times" "$RUN/fc$k.ready"
  if [[ $mode == cold ]]; then
    net_steps "$k" >"$RUN/steps$k"
    net=(-steps "$RUN/steps$k")
  else
    entry=$(cat "$RUN/pool/entry-$k.json" 2>/dev/null) || entry=null
    net=(-claim "$(pool_claim "$k")")
  fi
  settled=$(settle)
  res=$("$MFT" probe -url "$(fc_url "$k")/state" -start-file "$RUN/fc$k.ready" -- \
    "$MFT" restore -ns "mf$k" -sock "$RUN/fc$k.sock" -snap "$STATE/snap-$snap.vmstate" -mem "$STATE/snap-$snap.mem" \
    -log "$RUN/fc$k.log" -pidfile "$RUN/fc$k.pid" -times "$RUN/fc$k.times" -ready "$RUN/fc$k.ready" "${net[@]}") ||
    true
  [[ -n $res ]] || res='{"ok":false,"error":"probe printed nothing"}'
  pin=$(pin_held "$k")
  times=$(cat "$RUN/fc$k.times" 2>/dev/null) || times=null
  [[ -n $times ]] || times=null
  REC=$(jq -cn --argjson seq "$SEQ" --arg kind "$kind" --arg group "$group" --arg mode "$mode" --argjson run "$run" \
    --argjson series "$series" --argjson k "$k" --arg snap "$snap" --argjson p "$res" --argjson t "$times" \
    --argjson e "$entry" --argjson pin "$pin" --argjson st "$SNAP_STATE" --argjson settle "$settled" \
    '{seq: $seq, kind: $kind, group: $group, mode: $mode, run: $run, series: $series, copy: $k, snapshot: $snap,
      settle: $settle, probe: $p, times: $t, pool_entry: $e, pin_held: $pin,
      want: {counter: $st.counter, instance: $st.instance}}')
  jq -e .ok <<<"$res" >/dev/null || PENDING+=("$SEQ $k")
  say "$kind $group $mode run=$run series=$series copy=$k ok=$(jq -r .ok <<<"$res") pin_held=$pin" \
    "first_response_ms=$(jq -r '.first_response_from_cmd_start_ms // "-"' <<<"$res")"
}

# ask_again: every copy that did not answer since the last call is asked
# once more (GET /state, HTTP_TIMEOUT), just before its series' copies (or the
# single copy) are removed, to tell a copy that hung for good from a slow one,
# as compute-fork does. checks.py matches the answer to the copy by seq.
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

# teardown K...: stops copies K... and removes their networks, each timed
# outside any window. The kernel finishes destroying the namespaces later
# (fc_net_down); the next restore_copy settles before its window.
teardown() {
  local t0 k
  for k in "$@"; do
    fc_kill "$k"
    t0=$(mono_ns)
    fc_net_down "$k"
    emit --arg ms "$(ms_since "$t0")" '{kind: "teardown", ms: ($ms | tonumber)}'
  done
}

# order RUN: the two network modes, the first one alternating by RUN.
order() { if (($1 % 2)); then echo cold pool; else echo pool cold; fi; }

net_single() { # run (0: warm-up)
  local r=$1 m group=single
  ((r)) || group=warmup
  for m in $(order "$r"); do
    [[ $m == cold ]] || pool_add 1
    restore_copy restore "$group" "$m" "$r" 0 1 plain
    echo "$REC" >>"$SAMPLES"
    ask_again
    teardown 1
  done
}

net_series() { # series
  local s=$1 m k ks
  for m in $(order "$s"); do
    if [[ $m == pool ]]; then
      for ((k = 1; k <= COPIES; k++)); do pool_add "$k"; done
    fi
    for ((k = 1; k <= COPIES; k++)); do
      restore_copy restore series "$m" 0 "$s" "$k" plain
      echo "$REC" >>"$SAMPLES"
    done
    ask_again
    mapfile -t ks < <(seq 1 "$COPIES")
    teardown "${ks[@]}"
  done
}

# db_call K RETRY: POST /db to copy K; prints the service's answer, or null.
db_call() {
  curl -fsS --max-time "$CALL_TIMEOUT" -X POST "$(fc_url "$1")/db?retry=$2" 2>/dev/null || echo null
}

# tcp_source CASE: the source's side of the snapshot, for checks.py.
tcp_source() {
  emit --arg c "$1" --argjson v "$SNAP_VALUE" --arg db "$SNAP_DB" --argjson st "$SNAP_STATE" --argjson s "${2:-null}" \
    '{kind: "tcp_source", case: $c, snapshot_value: $v, source_db_instance: $db, conn: $st.db.conn,
      source_db_stats: $s}'
}

tcp_dbext_run() { # run variant
  local r=$1 v=$2 retry=0 inst before after call
  [[ $v == retry ]] && retry=1
  inst=fork-$r-$v
  pool_add 1
  db_start 1 "$inst" "$SNAP_VALUE"
  before=$(db_stats 1)
  restore_copy tcp single pool "$r" 0 1 dbext
  call=$(db_call 1 "$retry")
  after=$(db_stats 1)
  jq -c --arg c dbext --arg v "$v" --arg i "$inst" --argjson b "$before" --argjson a "$after" --argjson call "$call" \
    '. + {case: $c, variant: $v, fork_instance: $i, fork_before: $b, fork_after: $a, call: $call}' <<<"$REC" >>"$SAMPLES"
  say "tcp dbext $v run=$r: $(jq -c '{ok, reconnects, kinds: [.attempts[]?.kind]}' <<<"$call")"
  ask_again
  fc_kill 1
  db_stop 1
  teardown 1
}

tcp_dbin_run() { # run
  local r=$1 call
  pool_add 1
  restore_copy tcp single pool "$r" 0 1 dbin
  call=$(db_call 1 0)
  jq -c --arg c dbin --arg v cosnap --argjson call "$call" '. + {case: $c, variant: $v, call: $call}' <<<"$REC" \
    >>"$SAMPLES"
  say "tcp dbin cosnap run=$r: $(jq -c '{ok, reconnects, value: .reply.value}' <<<"$call")"
  ask_again
  teardown 1
}

# tcp_independence: two dbin copies alive at once, each called once.
tcp_independence() {
  local k recs=() calls=()
  for k in 1 2; do
    pool_add "$k"
    restore_copy tcp independence pool 1 0 "$k" dbin
    recs+=("$REC")
  done
  for k in 1 2; do calls+=("$(db_call "$k" 0)"); done
  emit --argjson v "$SNAP_VALUE" --argjson r1 "${recs[0]}" --argjson r2 "${recs[1]}" \
    --argjson c1 "${calls[0]}" --argjson c2 "${calls[1]}" \
    '{kind: "tcp_independence", case: "dbin", snapshot_value: $v,
      copies: [($r1 + {call: $c1}), ($r2 + {call: $c2})]}'
  ask_again
  teardown 1 2
}

# --- MPTCP and CRIU -----------------------------------------------------------
# ss_mptcp: the number of MPTCP sockets listening on NATIVE_PORT as the kernel
# lists them (ss -M), or null when ss cannot list MPTCP sockets.
ss_mptcp() {
  local l
  l=$(ss -HMl 2>/dev/null) || { echo null; return; }
  grep -c ":$NATIVE_PORT\b" <<<"$l" || true
}

# mptcp_rep VARIANT REP: starts the service natively, in its own session,
# with Go's default (default) or GODEBUG=multipathtcp=0 (off), advances its
# counter, reads which protocol its listener has, checkpoints it with criu
# dump and, when that works, restores it with criu restore under mftool probe.
mptcp_rep() {
  local v=$1 r=$2 dir=$RUN/criu-$1-$2 url=http://127.0.0.1:$NATIVE_PORT pid st gd ssn en t0 drc=0 dms
  local res=null rerr='[]' derr i rpid rss=null
  rm -rf "$dir" && mkdir -p "$dir"
  if [[ $v == off ]]; then
    setsid env GODEBUG=multipathtcp=0 "$STATE/bin/svc" -listen "127.0.0.1:$NATIVE_PORT" </dev/null >/dev/null 2>&1 &
  else
    setsid env -u GODEBUG "$STATE/bin/svc" -listen "127.0.0.1:$NATIVE_PORT" </dev/null >/dev/null 2>&1 &
  fi
  pid=$!
  wait_for hcurl "$url/state" || { say "the native service ($v) did not answer"; return 1; }
  [[ $(readlink "/proc/$pid/exe") == "$STATE/bin/svc" ]] || { say "pid $pid is not the service"; return 1; }
  for ((i = 0; i < COUNTER_TARGET; i++)); do hcurl -X POST "$url/inc" >/dev/null; done
  st=$(hcurl "$url/state")
  gd=$(tr '\0' '\n' <"/proc/$pid/environ" | sed -n 's/^GODEBUG=//p')
  # MPTCP sockets listening on the port, as ss reports them (a second reading
  # beside the service's own SO_PROTOCOL).
  ssn=$(ss_mptcp)
  en=$(sysctl -n net.mptcp.enabled 2>/dev/null) || en=
  t0=$(mono_ns)
  criu dump -t "$pid" -D "$dir" -o dump.log -v4 >/dev/null 2>&1 || drc=$?
  dms=$(ms_since "$t0")
  cp "$dir/dump.log" "$OUT/criu-logs/dump-$v-$r.log" 2>/dev/null || true
  derr=$(grep -E 'Error|error' "$dir/dump.log" 2>/dev/null | jq -Rsc 'split("\n") | map(select(length > 0))') ||
    derr='[]'
  if ((drc == 0)); then
    # criu dump kills the service; it stays this shell's zombie, holding its
    # pid, until reaped, and criu restore needs that pid free.
    pid_gone "$pid"
    res=$("$MFT" probe -timeout 30s -url "$url/state" -- \
      criu restore -D "$dir" -d --pidfile "$dir/restore.pid" -o restore.log -v4) || true
    [[ -n $res ]] || res='{"ok":false,"error":"probe printed nothing"}'
    # The service reports the protocol it read at its start, which the
    # restore brings back from memory as it was; the kernel's listing shows
    # what the restored listener is now.
    rss=$(ss_mptcp)
    cp "$dir/restore.log" "$OUT/criu-logs/restore-$v-$r.log" 2>/dev/null || true
    rerr=$(grep -E 'Error|error' "$dir/restore.log" 2>/dev/null | jq -Rsc 'split("\n") | map(select(length > 0))') ||
      rerr='[]'
    rpid=$(cat "$dir/restore.pid" 2>/dev/null) && pid_gone "$rpid"
  fi
  pid_gone "$pid"
  emit --arg v "$v" --argjson r "$r" --arg gd "$gd" --argjson st "$st" --argjson ss "$ssn" --arg en "$en" \
    --argjson drc "$drc" --arg dms "$dms" --argjson derr "$derr" --argjson res "$res" --argjson rerr "$rerr" \
    --argjson ct "$COUNTER_TARGET" --argjson rss "$rss" \
    '{kind: "mptcp", variant: $v, rep: $r, godebug_env: $gd, listener_protocol: $st.listener_protocol,
      ss_mptcp_listeners: $ss, mptcp_enabled: (if $en == "" then null else $en end), state_before: $st,
      want_counter: $ct, dump: {rc: $drc, ms: ($dms | tonumber), errors: $derr},
      restore: (if $drc == 0 then {probe: $res, errors: $rerr, ss_mptcp_listeners: $rss} else null end)}'
  say "mptcp $v rep=$r: protocol $(jq -r .listener_protocol <<<"$st"), dump rc $drc"
}

# --- the run ------------------------------------------------------------------
say "== network: restores with the network set up inside the window (cold) or taken from a pool"
# The source's namespace, mf0, made once outside any timed window.
net_steps 0 >"$RUN/steps0"
"$MFT" netup -steps "$RUN/steps0"
snapshot plain
net_single 0
for ((r = 1; r <= RUNS; r++)); do net_single "$r"; done
for ((s = 1; s <= SERIES; s++)); do net_series "$s"; done

say "== tcp: a held database connection across snapshot and restore"
db_start 0 src 0
snapshot dbext
tcp_source dbext "$(db_stats 0)"
db_stop 0
for ((r = 1; r <= RUNS; r++)); do
  if ((r % 2)); then vs=(stale retry); else vs=(retry stale); fi
  for v in "${vs[@]}"; do tcp_dbext_run "$r" "$v"; done
done
snapshot dbin
tcp_source dbin
for ((r = 1; r <= RUNS; r++)); do tcp_dbin_run "$r"; done
tcp_independence

say "== mptcp: CRIU checkpoint of a Go 1.24+ listener, with and without GODEBUG=multipathtcp=0"
for ((r = 1; r <= REPS; r++)); do
  if ((r % 2)); then vs=(default off); else vs=(off default); fi
  for v in "${vs[@]}"; do mptcp_rep "$v" "$r"; done
done

emit --arg finished "$(date -u +%FT%TZ)" '{kind: "end", finished: $finished}'
say "finished; checks.py judges the records (summarize.py)"
