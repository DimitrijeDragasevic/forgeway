#!/usr/bin/env bash
# Runs every method for both builds inside the VM and writes raw samples to
# $OUT/samples.jsonl (one JSON object per line). Runs as root after setup.sh.
#
#   measure.sh --out DIR [--quick | --hunt N [MS] [--build BUILD]]
#
# --hunt N [MS] is a test of the per-copy diagnostics, not a measurement: it
# runs only Firecracker series probed during the restore, with every copy
# traced, until N copies have taken MS ms or more (default 1,000), or
# HUNT_MAX_SERIES series have run. --build limits a hunt to one build.
#
# Methods:
#   container  cold `podman run` of the image (method 1, the baseline)
#   criu       `podman container checkpoint --export`, then
#              `podman container restore --import` (CRIU underneath) (method 2)
#   microvm    Firecracker: cold boot, and snapshot load (method 3)
#
# Every start and restore is timed by `mftool probe`: the clock starts just
# before the command is executed and stops when GET /state first answers 200.
# The probe sends a new request every 2 ms, with no limit on how many are in
# flight, until one is answered. Every duration in the samples is a difference
# of readings of the monotonic clock; wall-clock readings are kept only to
# place a moment against wall-clock logs (conntrack events, packet captures).
set -euo pipefail
SRC=$(cd "$(dirname "$0")/.." && pwd)
source "$SRC/vm/config.sh"
source "$SRC/vm/lib.sh"

QUICK=0 OUT='' HUNT=0 HUNT_MS=1000 ONLY_BUILD=''
while (($#)); do
  case $1 in
    --quick) QUICK=1 ;;
    --hunt)
      HUNT=$2
      shift
      [[ ${2:-} =~ ^[0-9]+$ ]] && { HUNT_MS=$2; shift; }
      ;;
    --build) ONLY_BUILD=$2; shift ;;
    --out) OUT=$2; shift ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
  shift
done
[[ -n $OUT ]] || { echo "--out is required" >&2; exit 2; }
# RUNS: timed cold starts and restores per build and cache state. SERIES: copy
# series per build and probe mode. SNAPS: snapshot creations per build.
# WRITE_REPS: repetitions of the write-load memory measurement at each count
# in WRITE_COPIES.
if ((QUICK)); then
  RUNS=1 SERIES=1 COPIES=10 TRIALS=3 SNAPS=2 WRITE_REPS=1 WRITE_COPIES=(1 3)
else
  RUNS=5 SERIES=5 COPIES=50 TRIALS=20 SNAPS=5 WRITE_REPS=3 WRITE_COPIES=(1 8)
fi
BUILDS=(go python)
if [[ -n $ONLY_BUILD ]]; then
  ((HUNT)) || { echo "--build applies to a hunt only" >&2; exit 2; }
  [[ " ${BUILDS[*]} " == *" $ONLY_BUILD "* ]] || { echo "unknown build $ONLY_BUILD" >&2; exit 2; }
  BUILDS=("$ONLY_BUILD")
fi
RUN=/run/mf-compute-fork
MFT=$STATE/bin/mftool
EXPECTED=$(<"$STATE/dataset.sha256")
# Stop adding copies when MemAvailable would fall below this after one more.
RESERVE_KB=$((400 * 1024))
# Memory each copy writes in the write-load measurement (POST /dirty).
DIRTY_MIB=64
# Address-resolution tracing and the other per-copy diagnostics on copies 1,
# 1+TRACE_EVERY, ... of every Firecracker copy series in probe mode during,
# pinned or after (see trace_setup), and a packet capture on copies 1, 1+PCAP_EVERY, ...,
# which are all traced copies, so a copy without a trace has no diagnostic of
# any kind. Series in probe mode "plain" have no diagnostics at all.
PCAP_EVERY=10
TRACE_EVERY=2
HUNT_MAX_SERIES=12
((HUNT == 0)) || TRACE_EVERY=1
((PCAP_EVERY % TRACE_EVERY == 0)) || { echo "PCAP_EVERY must be a multiple of TRACE_EVERY" >&2; exit 2; }
SAMPLES=$OUT/samples.jsonl
FAILS=0
# A copy that does not answer is a failed copy (see record.jq), counted and
# kept in the tables, not a failed check: no answer to /state within the
# probe's limit, or (wedged) the right state and then no answer to /verify
# within VERIFY_TIMEOUT (the single-threaded Python server has no read
# timeout, so a half-open connection can block it). Each is asked once more
# when its series ends (ask_again).
declare -A FAILED_COPIES=([no_state_answer]=0 [wedged]=0)
LAST_FAILED_COPY=0 PENDING=()
# Diagnostic readings that are missing, per kind (see missing).
declare -A MISSING=()
# Pinned copies whose entry was no longer permanent at the first answer.
PINS_LOST=0
declare -A CRIU_INSTANCE=()
VERIFY_TIMEOUT=30
# Every other harness request is bounded too, so a wedged copy cannot stall the run.
HTTP_TIMEOUT=10
hcurl() { curl -fsS --max-time "$HTTP_TIMEOUT" "$@"; }

mkdir -p "$OUT" "$OUT/pcap" "$OUT/console" "$RUN"
: >"$SAMPLES"

say() { printf '[measure] %s\n' "$*" >&2; }
drop_caches() { sync; echo 3 >/proc/sys/vm/drop_caches; }
emit() { jq -cn "$@" >>"$SAMPLES"; }
fail_check() { say "FAILED: $*"; FAILS=$((FAILS + 1)); }
# missing KIND MESSAGE: a diagnostic reading of one copy is missing. It is
# counted per kind and added to the caller's local list miss (bash scoping),
# which goes into the copy's sample; the copy is then not classified.
missing() {
  MISSING[$1]=$((${MISSING[$1]:-0} + 1))
  miss+=("$1")
  say "no reading ($1): $2"
}

# Clocks. mono_ns reads CLOCK_MONOTONIC (shared by every process in the VM);
# clocks_json reads it together with the wall clock.
mono_ns() { local m w; read -r m w < <("$MFT" now); echo "$m"; }
clocks_json() { local m w; read -r m w < <("$MFT" now); echo "{\"mono_ns\":$m,\"wall_ns\":$w}"; }
# elapsed START_MONO_NS LABEL: sets ELAPSED_MS and ELAPSED_US since START. A
# negative duration cannot happen on the monotonic clock; if one appears, the
# measurement is broken and the run fails its checks.
elapsed() {
  local d=$(($(mono_ns) - $1))
  ELAPSED_MS=$((d / 1000000)) ELAPSED_US=$((d / 1000))
  ((d >= 0)) || fail_check "negative duration $d ns ($2)"
}

cleanup() {
  local ids
  ids=$(podman ps -aq --filter name=mf- 2>/dev/null || true)
  [[ -z $ids ]] || podman rm -f -t 0 $ids >/dev/null 2>&1 || true
  pkill -9 -x mftool 2>/dev/null || true
  pkill -9 -x firecracker 2>/dev/null || true
  pkill -x conntrack 2>/dev/null || true
  pkill -x tcpdump 2>/dev/null || true
  for ns in $(ip netns list 2>/dev/null | awk '$1 ~ /^mf[0-9]+$/ {print $1}'); do
    fc_net_down "${ns#mf}"
  done
  rm -f "$RUN"/fc*.sock "$RUN"/fc*.pid "$RUN"/cap* "$RUN"/neigh*.trace
  trace_teardown 2>/dev/null || true
}
trap cleanup EXIT
# A dropped SSH session (the host side killed or the host asleep) sends HUP;
# turning it into an exit runs the cleanup above.
trap 'exit 129' HUP INT TERM

# record KIND METHOD BUILD VARIANT RUN COPY PROBE_JSON WANT_COUNTER WANT_INSTANCE URL [EXTRA_JSON]
# Checks the first response against the expected state, asks the service to
# re-hash the data it holds (/verify), and appends one sample (vm/record.jq).
# The probe's own figures (attempts, the answered request's number and send
# time, how the other requests ended, clock readings) are kept under "probe".
record() {
  local kind=$1 method=$2 build=$3 variant=$4 run=$5 copy=$6 res=$7 wc=$8 wi=$9 url=${10} extra=${11:-'{}'}
  [[ -n $res ]] || res='{"ok":false,"error":"probe printed nothing"}'
  local t0 vsum vns line vrc=0 fr sok f
  t0=$(mono_ns)
  vsum=$(curl -fsS --max-time "$VERIFY_TIMEOUT" "$url/verify") || vrc=$?
  if ((vrc == 28)); then vsum=timeout
  elif ((vrc)); then vsum=error
  else vsum=$(jq -r .checksum <<<"$vsum" 2>/dev/null) || vsum=error
  fi
  vns=$(($(mono_ns) - t0))
  line=$(jq -cn --argjson r "$res" --argjson x "$extra" \
    --arg kind "$kind" --arg method "$method" --arg build "$build" --arg variant "$variant" \
    --argjson run "$run" --argjson copy "$copy" --argjson wc "$wc" --arg wi "$wi" \
    --arg exp "$EXPECTED" --arg vsum "$vsum" --argjson vns "$vns" --argjson vt "$VERIFY_TIMEOUT" \
    -f "$SRC/vm/record.jq")
  echo "$line" >>"$SAMPLES"
  fr=$(jq -r '.first_response_ms // "-"' <<<"$line")
  sok=$(jq -r .state_ok <<<"$line")
  say "$method $build $kind $variant run=$run copy=$copy first_response_ms=$fr state_ok=$sok"
  LAST_FAILED_COPY=0 LAST_SAMPLE=$line
  f=$(jq -r 'if .no_state_answer then "no_state_answer" elif .wedged then "wedged" else "" end' <<<"$line")
  if [[ -n $f ]]; then
    LAST_FAILED_COPY=1 FAILED_COPIES[$f]=$((FAILED_COPIES[$f] + 1))
    PENDING+=("$url $wc ${wi:--} $(jq -c '{kind, method, build, variant, run, copy, probe_mode, series}' <<<"$line")")
    say "FAILED COPY ($f; counted, asked again before its series' copies are removed): $line"
  fi
  [[ $(jq -r .durations_ok <<<"$line") == true ]] || say "negative duration in: $line"
  [[ $(jq -r .check_failed <<<"$line") == false ]] || fail_check "$line"
}

# ask_again: every failed copy recorded since the last call is asked once
# more, /state and then /verify, each with VERIFY_TIMEOUT, just before its
# series' copies (or the single copy) are removed, to tell a copy that hung
# for good from a slow one. An answer is an HTTP 200 within VERIFY_TIMEOUT.
# No answer is counted (the copy is already a failed copy); an answer with
# the wrong state (counter, checksum or instance) or a /verify answer with the
# wrong checksum is a failed check, as it is at the first answer.
ask_again() {
  local e url wc wi id st src vs vrc line
  for e in ${PENDING[@]+"${PENDING[@]}"}; do
    read -r url wc wi id <<<"$e"
    [[ $wi != - ]] || wi=
    src=0 vrc=0
    st=$(curl -fsS --max-time "$VERIFY_TIMEOUT" "$url/state") || src=$?
    vs=$(curl -fsS --max-time "$VERIFY_TIMEOUT" "$url/verify") || vrc=$?
    line=$(jq -cn --argjson of "$id" --arg st "$st" --argjson src "$src" --arg vs "$vs" --argjson vrc "$vrc" \
      --argjson wc "$wc" --arg wi "$wi" --arg exp "$EXPECTED" --argjson vt "$VERIFY_TIMEOUT" '
      ($st | try fromjson catch null) as $s | ($vs | try fromjson catch null) as $v
      | {kind: "second_ask", of: $of, timeout_s: $vt,
         state_answered: ($src == 0), state_curl_rc: $src,
         state_correct: ($src == 0 and ($s | type) == "object" and $s.counter == $wc and $s.checksum == $exp
                         and (if $wi == "" then $s.instance != null else $s.instance == $wi end)),
         verify_answered: ($vrc == 0), verify_curl_rc: $vrc,
         verify_ok: ($vrc == 0 and ($v | type) == "object" and $v.checksum == $exp)}
      | .check_failed = ((.state_answered and (.state_correct | not)) or (.verify_answered and (.verify_ok | not)))')
    echo "$line" >>"$SAMPLES"
    say "asked again: $id state_curl_rc=$src verify_curl_rc=$vrc"
    [[ $(jq -r .check_failed <<<"$line") == false ]] || fail_check "second ask answered with the wrong state: $line"
  done
  PENDING=()
}

# mem_sample METHOD BUILD VARIANT SERIES COPIES BASE_MEMINFO_JSON "MAIN_PIDS" ["OVERHEAD_PIDS"]
# Proportional set size of the processes that hold each copy (MAIN), plus
# per-copy helper processes (OVERHEAD, e.g. conmon) kept separate, and the
# change of the kept /proc/meminfo fields since BASE.
mem_sample() {
  local method=$1 build=$2 variant=$3 series=$4 n=$5 base=$6 main=$7 over=${8:-}
  local pm po='{}'
  pm=$($MFT pss $main)
  [[ -z $over ]] || po=$($MFT pss $over)
  emit --argjson pm "$pm" --argjson po "$po" --arg method "$method" --arg build "$build" \
    --arg variant "$variant" --argjson series "$series" --argjson n "$n" \
    --argjson base "$base" --argjson now "$(meminfo_json)" '
    def sum(f): [.[] | f] | add // 0;
    {kind: "memory", method: $method, build: $build, variant: $variant, series: $series, copies: $n,
     processes: ($pm | length),
     pss_kb: ($pm | sum(.Pss)), pss_anon_kb: ($pm | sum(.Pss_Anon)), pss_file_kb: ($pm | sum(.Pss_File)),
     rss_kb: ($pm | sum(.Rss)), private_kb: ($pm | sum(.Private_Clean + .Private_Dirty)),
     private_dirty_kb: ($pm | sum(.Private_Dirty)),
     overhead_pss_kb: ($po | sum(.Pss)),
     meminfo_kb: $now, meminfo_change_kb: ($now | with_entries(.value -= $base[.key])),
     memavailable_kb: $now.MemAvailable, memavailable_drop_kb: ($base.MemAvailable - $now.MemAvailable)}'
  say "$method $build memory $variant copies=$n pss_mb=$(( $(jq -r '[.[].Pss]|add' <<<"$pm") / 1024 ))"
}

# room_for_one_more BASE_AVAIL_KB COPIES_SO_FAR: is there memory for another copy?
room_for_one_more() {
  local base=$1 n=$2 avail per
  avail=$(meminfo_kb MemAvailable)
  ((n > 0)) || return 0
  per=$(((base - avail) / n))
  ((per < 1)) && per=1
  ((avail - per > RESERVE_KB))
}

# independence METHOD BUILD SERIES N MODE URL_FN COPIES...: advance the first
# copy, read the next one and the last one.
independence() {
  local method=$1 build=$2 series=$3 n=$4 mode=$5 urlfn=$6
  shift 6
  local u=("$@") # copies that are not wedged, in restore order
  ((${#u[@]} >= 2)) || return 0
  local a=${u[0]} p=${u[1]} z=${u[${#u[@]} - 1]} ca cp cz
  ca=$(hcurl -X POST "$($urlfn "$a")/inc" | jq .counter) || ca=
  cp=$(hcurl "$($urlfn "$p")/state" | jq .counter) || cp=
  cz=$(hcurl "$($urlfn "$z")/state" | jq .counter) || cz=
  ca=${ca:-null} cp=${cp:-null} cz=${cz:-null}
  local ok=false
  [[ $ca == $((COUNTER_TARGET + 1)) && $cp == "$COUNTER_TARGET" && $cz == "$COUNTER_TARGET" ]] && ok=true
  emit --arg method "$method" --arg build "$build" --argjson series "$series" --argjson n "$n" --arg mode "$mode" \
    --argjson a "$a" --argjson p "$p" --argjson z "$z" \
    --argjson ca "$ca" --argjson cp "$cp" --argjson cz "$cz" --argjson ok "$ok" \
    '{kind: "independence", method: $method, build: $build, series: $series, probe_mode: $mode, copies: $n,
      advanced_copy: $a, advanced_counter: $ca, read_copies: [$p, $z], read_counters: [$cp, $cz], ok: $ok}'
  say "$method $build independence: copy$a=$ca after inc, copy$p=$cp copy$z=$cz ok=$ok"
  [[ $ok == true ]] || fail_check "$method $build series $series ($mode): copies not independent"
}

# dirty_all URL...: the write load, POST /dirty?mib=DIRTY_MIB to every copy.
dirty_all() {
  local u d
  for u in "$@"; do
    d=$(hcurl -X POST "$u/dirty?mib=$DIRTY_MIB" | jq .dirty_mib) || d=
    [[ $d == "$DIRTY_MIB" ]] || fail_check "write load: $u answered '$d' to /dirty?mib=$DIRTY_MIB"
  done
}

advance_counter() { # url
  local i
  for ((i = 0; i < COUNTER_TARGET; i++)); do hcurl -X POST "$1/inc" >/dev/null; done
  hcurl "$1/state"
}

file_sizes() { # files... -> {"apparent_bytes":..,"allocated_bytes":..}
  local a=0 b=0 f
  for f in "$@"; do
    a=$((a + $(stat -c %s "$f")))
    b=$((b + $(stat -c '%b * %B' "$f")))
  done
  echo "{\"apparent_bytes\":$a,\"allocated_bytes\":$b}"
}

podman_load_ms() { # container: the service's own load time from its log
  podman logs "$1" 2>&1 | sed -n 's/.*mf: loaded [0-9]* bytes and hashed them in \([0-9]*\) ms.*/\1/p' | tail -1
}

# listen_counters CONTAINER: TCP listen-queue counters of the container's own
# network namespace (connection attempts the listener's queue had no room for).
listen_counters() {
  local pid out
  pid=$(podman inspect -f '{{.State.Pid}}' "$1" 2>/dev/null) || { echo null; return; }
  out=$(nsenter -t "$pid" -n nstat -asz TcpExtListenOverflows TcpExtListenDrops 2>/dev/null |
    awk 'BEGIN { printf "{" } /^TcpExt/ { printf "%s\"%s\":%s", (n++ ? "," : ""), $1, $2 } END { print "}" }')
  echo "${out:-null}"
}

# ---------------------------------------------------------------- method 1 --
container_cold() { # build variant run
  local b=$1 v=$2 r=$3 name=mf-cold url=http://127.0.0.1:18080 res load pids
  podman rm -f -t 0 "$name" >/dev/null 2>&1 || true
  [[ $v != dropcache ]] || drop_caches
  res=$($MFT probe -url "$url/state" -log "$RUN/podman.log" -- \
    podman run -d --name "$name" -p 127.0.0.1:18080:8080 "localhost/mf-svc-$b") || true
  load=$(podman_load_ms "$name")
  record start container "$b" "$v" "$r" 1 "$res" 0 "" "$url" "{\"service_load_ms\":${load:-null}}"
  if [[ $v == warm && $r == 1 ]]; then
    pids=$(podman inspect -f '{{.State.Pid}} {{.State.ConmonPid}}' "$name")
    mem_sample container "$b" cold 0 1 "$(meminfo_json)" "${pids% *}" "${pids#* }"
  fi
  ask_again
  podman rm -f -t 0 "$name" >/dev/null
}

# ---------------------------------------------------------------- method 2 --
criu_snapshot() { # build rep -> sets SRC_INSTANCE; each rep replaces the checkpoint
  local b=$1 rep=$2 url=http://127.0.0.1:18080 st t0 stats socks
  podman rm -f -t 0 mf-src >/dev/null 2>&1 || true
  $MFT probe -url "$url/state" -- podman run -d --name mf-src -p 127.0.0.1:18080:8080 "localhost/mf-svc-$b" >/dev/null
  st=$(advance_counter "$url")
  SRC_INSTANCE=$(jq -r .instance <<<"$st")
  rm -f "$STATE/ckpt-$b.tar"
  # The source's TCP sockets just before the checkpoint. It is taken without
  # --tcp-established, so CRIU would refuse to dump an established connection;
  # the list shows what the image can hold (expected: the listening socket only).
  socks=$(nsenter -t "$(podman inspect -f '{{.State.Pid}}' mf-src)" -n ss -tanH | jq -Rsc 'split("\n") | map(select(length > 0))')
  t0=$(mono_ns)
  stats=$(podman container checkpoint --export "$STATE/ckpt-$b.tar" --compress none --print-stats mf-src)
  elapsed "$t0" "criu checkpoint"
  emit --arg build "$b" --argjson rep "$rep" --argjson ms "$ELAPSED_MS" --argjson st "$st" \
    --argjson sz "$(file_sizes "$STATE/ckpt-$b.tar")" --argjson stats "$stats" --argjson socks "$socks" \
    '{kind: "snapshot", method: "criu", build: $build, rep: $rep, create_ms: $ms, source_state: $st,
      files: ["checkpoint tar (podman --export, --compress none)"], podman_stats: $stats,
      checkpoint_tcp_established_option: false, source_tcp_sockets_at_checkpoint: $socks} + $sz'
  say "criu $b checkpoint $rep: ${ELAPSED_MS} ms, $(stat -c %s "$STATE/ckpt-$b.tar") bytes"
  # TIME-WAIT entries (from the /inc calls) belong to the kernel, not to the
  # process, so there is nothing of them in the image; any other state than
  # those and the listener would be a connection the image could carry.
  if jq -e '(map(select(startswith("LISTEN"))) | length) != 1
            or any(.[]; (startswith("LISTEN") or startswith("TIME-WAIT")) | not)' <<<"$socks" >/dev/null; then
    fail_check "at checkpoint the source held a TCP socket other than its listener (and kernel TIME-WAIT entries): $socks"
  fi
  podman rm -f -t 0 mf-src >/dev/null
}

criu_restore() { # kind build variant run copy name port [extra-json]
  local kind=$1 b=$2 v=$3 r=$4 k=$5 name=$6 port=$7 extra=${8:-'{}'} url res stats
  url=http://127.0.0.1:$port
  rm -f "$RUN/podman.log"
  [[ $v != dropcache ]] || drop_caches
  res=$($MFT probe -url "$url/state" -log "$RUN/podman.log" -- \
    podman container restore --import "$STATE/ckpt-$b.tar" --name "$name" \
    --publish "127.0.0.1:$port:8080" --print-stats) || true
  stats=$(sed -n '/^{/,$p' "$RUN/podman.log" | jq -c '{
      podman_restore_ms: (.podman_restore_duration / 1000),
      runtime_restore_ms: (.container_statistics[0].runtime_restore_duration / 1000),
      criu_restore_ms: (.container_statistics[0].criu_statistics.restore_time / 1000),
      criu_pages_restored: .container_statistics[0].criu_statistics.pages_restored}' 2>/dev/null) || stats='{}'
  [[ -n $stats ]] || stats='{}'
  record "$kind" criu "$b" "$v" "$r" "$k" "$res" "$COUNTER_TARGET" "$SRC_INSTANCE" "$url" \
    "$(jq -cn --argjson a "$stats" --argjson b "$extra" '{probe_mode: "during"} + $a + $b')"
}

criu_url() { echo "http://127.0.0.1:$((19000 + $1))"; }

criu_pids() { # n -> sets MAIN_PIDS and OVER_PIDS of copies 1..n
  local i pids
  MAIN_PIDS='' OVER_PIDS=''
  for ((i = 1; i <= $1; i++)); do
    pids=$(podman inspect -f '{{.State.Pid}} {{.State.ConmonPid}}' "mf-cp$i")
    MAIN_PIDS+="${pids% *} " OVER_PIDS+="${pids#* } "
  done
}

criu_series() { # build series
  local b=$1 s=$2 base base_avail n=0 k usable=()
  base=$(meminfo_json)
  base_avail=$(jq .MemAvailable <<<"$base")
  for ((k = 1; k <= COPIES; k++)); do
    if ! room_for_one_more "$base_avail" "$n"; then
      emit --arg build "$b" --argjson s "$s" --argjson n "$n" --argjson avail "$(meminfo_kb MemAvailable)" \
        '{kind: "limit", method: "criu", build: $build, series: $s, probe_mode: "during", copies_reached: $n,
          memavailable_kb: $avail, reason: "MemAvailable would fall below the 400 MiB reserve with one more copy"}'
      say "criu $b series $s: memory full after $n copies"
      break
    fi
    criu_restore copy "$b" warm "$s" "$k" "mf-cp$k" $((19000 + k)) "{\"series\":$s}"
    ((LAST_FAILED_COPY)) || usable+=("$k")
    n=$k
    if ((k == 1 || k == 10 || k == 50 || k == COPIES)); then
      criu_pids "$k"
      mem_sample criu "$b" copies "$s" "$k" "$base" "$MAIN_PIDS" "$OVER_PIDS"
    fi
  done
  if ((n != 1 && n != 10 && n != 50 && n != COPIES && n > 0)); then
    criu_pids "$n"
    mem_sample criu "$b" copies "$s" "$n" "$base" "$MAIN_PIDS" "$OVER_PIDS"
  fi
  independence criu "$b" "$s" "$n" during criu_url ${usable[@]+"${usable[@]}"}
  ask_again
  for ((k = 1; k <= n; k++)); do podman rm -f -t 0 "mf-cp$k" >/dev/null; done
}

# criu_write REP N: restore N copies, sample memory, make every copy write
# DIRTY_MIB, sample again.
criu_write() { # build rep n
  local b=$1 rep=$2 n=$3 base k urls=()
  base=$(meminfo_json)
  for ((k = 1; k <= n; k++)); do
    criu_restore write_copy "$b" warm "$rep" "$k" "mf-cp$k" $((19000 + k)) "{\"series\":$rep,\"write_copies\":$n}"
    urls+=("$(criu_url "$k")")
  done
  criu_pids "$n"
  mem_sample criu "$b" before_write "$rep" "$n" "$base" "$MAIN_PIDS" "$OVER_PIDS"
  dirty_all "${urls[@]}"
  mem_sample criu "$b" after_write "$rep" "$n" "$base" "$MAIN_PIDS" "$OVER_PIDS"
  ask_again
  for ((k = 1; k <= n; k++)); do podman rm -f -t 0 "mf-cp$k" >/dev/null; done
}

# ---------------------------------------------------------------- method 3 --
fc_guest_load_ms() { # copy
  sed -n 's/.*mf: loaded [0-9]* bytes and hashed them in \([0-9]*\) ms.*/\1/p' "$RUN/fc$1.log" | tail -1
}

microvm_cold() { # build variant run
  local b=$1 v=$2 r=$3 url res load cfg
  url=$(fc_url 0)
  cfg=$(fc_config "$b")
  fc_kill 0
  [[ $v != dropcache ]] || drop_caches
  res=$($MFT probe -url "$url/state" -- \
    "$MFT" fc-boot -ns mf0 -sock "$RUN/fc0.sock" -config "$cfg" -log "$RUN/fc0.log" -pidfile "$RUN/fc0.pid") || true
  load=$(fc_guest_load_ms 0)
  record start microvm "$b" "$v" "$r" 1 "$res" 0 "" "$url" "{\"service_load_ms\":${load:-null}}"
  if [[ $v == warm && $r == 1 ]]; then
    mem_sample microvm "$b" cold 0 1 "$(meminfo_json)" "$(<"$RUN/fc0.pid")"
  fi
  ask_again
  fc_kill 0
}

microvm_snapshot() { # build rep -> sets SRC_INSTANCE; each rep replaces the snapshot
  local b=$1 rep=$2 url st t0 cfg
  url=$(fc_url 0)
  cfg=$(fc_config "$b")
  fc_kill 0
  $MFT probe -url "$url/state" -- \
    "$MFT" fc-boot -ns mf0 -sock "$RUN/fc0.sock" -config "$cfg" -log "$RUN/fc0.log" -pidfile "$RUN/fc0.pid" >/dev/null
  st=$(advance_counter "$url")
  SRC_INSTANCE=$(jq -r .instance <<<"$st")
  rm -f "$STATE/$b.vmstate" "$STATE/$b.mem"
  t0=$(mono_ns)
  fc_api 0 PATCH /vm '{"state":"Paused"}'
  fc_api 0 PUT /snapshot/create \
    "{\"snapshot_type\":\"Full\",\"snapshot_path\":\"$STATE/$b.vmstate\",\"mem_file_path\":\"$STATE/$b.mem\"}"
  elapsed "$t0" "microvm snapshot"
  emit --arg build "$b" --argjson rep "$rep" --argjson ms "$ELAPSED_MS" --argjson st "$st" \
    --argjson sz "$(file_sizes "$STATE/$b.vmstate" "$STATE/$b.mem")" \
    --argjson mem "$(file_sizes "$STATE/$b.mem")" --argjson mib "$FC_MEM_MIB" \
    '{kind: "snapshot", method: "microvm", build: $build, rep: $rep, create_ms: $ms, source_state: $st,
      files: ["vm state", "guest memory (\($mib) MiB guest)"], memory_file: $mem} + $sz'
  say "microvm $b snapshot $rep: ${ELAPSED_MS} ms"
  fc_kill 0
}

# Packet capture in copy k's network namespace, on every interface (tap0 to
# the guest, veth0 from the client), headers only.
pcap_start() { # copy
  local k=$1 i
  rm -f "$RUN/cap$k.pcap" "$RUN/cap$k.err"
  # tcpdump with -i any writes LINUX_SLL2 frames, which pcap_summary.py reads.
  # --immediate-mode: without it libpcap hands packets over a ring block at a
  # time (a block is handed over when full or after 1 s), and a capture
  # stopped sooner loses the block it was filling, which can be all of it.
  ip netns exec "mf$k" tcpdump -i any --immediate-mode -nn -U -s 160 -Z root -w "$RUN/cap$k.pcap" 2>"$RUN/cap$k.err" &
  echo $! >"$RUN/cap$k.pid"
  for ((i = 0; i < 300; i++)); do
    grep -q 'listening on' "$RUN/cap$k.err" 2>/dev/null && return 0
    sleep 0.01
  done
  # The empty capture is counted as a missing reading after the copy.
  say "tcpdump did not start in mf$k: $(cat "$RUN/cap$k.err")"
}

pcap_stop() { # copy
  local pid
  pid=$(<"$RUN/cap$1.pid")
  sleep 0.05 # the packets of the first answer reach the file
  kill -INT "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  rm -f "$RUN/cap$1.pid"
}

# The ARP table's count of packets dropped while waiting for an address to be
# resolved (/proc/net/stat/arp_cache: one hex line per CPU, summed). The
# table's statistics are kept for the whole VM, not per namespace.
arp_unresolved_discards() {
  local -a h f
  local i col=-1 sum=0
  {
    read -ra h
    for i in "${!h[@]}"; do [[ ${h[i]} == unresolved_discards ]] && col=$i; done
    while read -ra f; do ((col < 0)) || sum=$((sum + 16#${f[col]})); done
  } </proc/net/stat/arp_cache
  echo "$sum"
}

# Copy k's drop counters: tap0's TX-dropped (the kernel's count of packets it
# could not hand to the tap), the drops of tap0's queueing discipline, and
# the ARP table's unresolved discards.
net_counters() { # copy
  jq -cn --argjson l "$(ip -n "mf$1" -j -s link show tap0)" \
    --argjson q "$(tc -n "mf$1" -s -j qdisc show dev tap0)" --argjson a "$(arp_unresolved_discards)" \
    '{tap0_tx_dropped: $l[0].stats64.tx.dropped, tap0_qdisc_drops: ([$q[].drops // 0] | add // 0),
      arp_unresolved_discards: $a}'
}

# The state of copy k's neighbour entry for the guest ("" when there is none).
neigh_state() { ip -n "mf$1" -j neigh show to 172.16.0.2 dev tap0 | jq -r '[.[0].state // [] | .[]] | join(",")'; }

# ARP solicitations the namespace sent for copy k's entry for the guest: the
# kernel starts the entry's probe count at ucast_solicit when the entry starts
# resolving and adds one per solicitation, and resolution does not reset it.
# Prints null when there is no entry or no count (a permanent entry).
neigh_solicitations() {
  local u
  u=$(ip netns exec "mf$1" sysctl -n net.ipv4.neigh.tap0.ucast_solicit)
  ip -n "mf$1" -s -j neigh show to 172.16.0.2 dev tap0 |
    jq --argjson u "$u" 'if (.[0].probes // null) == null or (.[0].state // [] | index("PERMANENT"))
                         then null else .[0].probes - $u end'
}

# Kernel tracing of address resolution, in a tracefs instance of its own with
# the monotonic clock: the neighbour table's events for tap0 (entry created,
# retransmission timer, update from one state to another, entry released),
# every ARP frame queued to tap0, every ARP frame the kernel dropped, with
# where and why, and the activation of tap0's queueing discipline (a kprobe on
# dev_activate's entry; until the function swaps the discipline in, a little
# later, the tap drops what is sent to it). The neighbour and drop events carry
# no network namespace, and every copy's namespace has a tap0 and the same
# guest address, so another copy's events (its entry going stale and being
# resolved again) can enter a copy's trace; neigh_trace.py's flag therefore
# needs both a dropped solicitation and the entry becoming valid about one
# retransmission interval after it. Tracing is on for copies 1, 1+TRACE_EVERY,
# ... of every Firecracker series probed during the restore or pinned, from
# before the restore command (outside the timed interval) until the first
# answer; the events the ring buffer lost meanwhile are counted per copy. A
# traced copy also carries the other per-copy diagnostics (Firecracker's
# metrics, whose configuration is an API call inside the timed interval; its
# threads' CPU time and its page faults at the first answer; the VM's pressure
# figures before the restore and at the first answer; what had the VM's CPUs
# from just before the restore command to just after the first answer, by
# vm/cpu_use.py; and on copies 1, 1+PCAP_EVERY, ... a packet capture). The
# other copies, the timed restores, the write-load copies and every copy of a
# "plain" series have none of them, and show whether they move the times.
TRACE=/sys/kernel/tracing/instances/mf-compute-fork
KPROBE=mfcompute/dev_activate
trace_setup() {
  local e
  [[ -e /sys/kernel/tracing/events/$KPROBE ]] ||
    echo "p:$KPROBE dev_activate dev=dev->name:string" >>/sys/kernel/tracing/kprobe_events
  [[ -d $TRACE ]] || mkdir "$TRACE"
  echo 0 >"$TRACE/tracing_on"
  echo mono >"$TRACE/trace_clock"
  echo 4096 >"$TRACE/buffer_size_kb"
  for e in neigh_create neigh_update neigh_update_done neigh_timer_handler neigh_event_send_done \
    neigh_event_send_dead neigh_cleanup_and_release; do
    echo 'dev == "tap0"' >"$TRACE/events/neigh/$e/filter"
  done
  echo 'name == "tap0" && len == 42' >"$TRACE/events/net/net_dev_queue/filter"
  echo 'protocol == 2054' >"$TRACE/events/skb/kfree_skb/filter"
  echo 'dev == "tap0"' >"$TRACE/events/$KPROBE/filter"
}
# The events are enabled only while a copy is traced, so on an untraced copy
# no tracepoint or kprobe is armed at all (not merely kept out of the buffer).
trace_events() { # 1 or 0
  local e
  for e in neigh/neigh_create neigh/neigh_update neigh/neigh_update_done neigh/neigh_timer_handler \
    neigh/neigh_event_send_done neigh/neigh_event_send_dead neigh/neigh_cleanup_and_release \
    net/net_dev_queue skb/kfree_skb "$KPROBE"; do
    echo "$1" >"$TRACE/events/$e/enable"
  done
}
# Events the instance's ring buffer lost, summed over its CPUs: those
# overwritten before they were read (overrun) and those it could not take.
trace_lost() {
  awk -F: '$1 == "overrun" || $1 == "dropped events" {n += $2} END {print n + 0}' "$TRACE"/per_cpu/cpu*/stats
}
trace_start() { # sets TRACE_LOST0
  echo >"$TRACE/trace"
  TRACE_LOST0=$(trace_lost)
  trace_events 1
  echo 1 >"$TRACE/tracing_on"
}
trace_stop() { # copy: stops tracing, keeps the events in $RUN/neigh$k.trace, sets TRACE_LOST
  echo 0 >"$TRACE/tracing_on"
  trace_events 0
  cp "$TRACE/trace" "$RUN/neigh$1.trace"
  TRACE_LOST=$(($(trace_lost) - TRACE_LOST0))
}
trace_teardown() {
  [[ ! -d $TRACE ]] || { echo 0 >"$TRACE/tracing_on"; rmdir "$TRACE"; }
  [[ ! -e /sys/kernel/tracing/events/$KPROBE ]] || echo "-:$KPROBE" >>/sys/kernel/tracing/kprobe_events
}

# microvm_restore KIND BUILD VARIANT RUN COPY MODE [EXTRA_JSON]
# MODE during: the probe starts with the restore command. MODE after: the
# probe starts once the restore command has returned. MODE pinned: as during,
# with a permanent neighbour entry for the guest set in the copy's namespace
# before the restore (outside the timed interval, like the rest of the
# network setup), so the namespace never has to resolve the guest's address.
# MODE plain: as during, with no diagnostic on any copy.
microvm_restore() {
  local kind=$1 b=$2 v=$3 r=$4 k=$5 mode=$6 extra=${7:-'{}'} url res load_us times neigh cap=0 after=
  local c0 c1 nafter nsol traced=0 nt=null t0 fcm=null thr=null flt=null psi0=null psi1=null cpu=null metrics=()
  local rt=null lost=null pin_held=null miss=()
  url=$(fc_url "$k")
  fc_kill "$k"
  [[ $v != dropcache ]] || drop_caches
  [[ $mode == after ]] && after=-after
  if [[ $kind == copy && $mode != plain ]]; then
    (((k - 1) % PCAP_EVERY == 0)) && cap=1
    (((k - 1) % TRACE_EVERY == 0)) && traced=1
  fi
  if [[ $mode == pinned ]]; then
    # A pin that does not hold is counted in the pinned table (pin_held), not a
    # failed check: fc_net_all tested once that pinning works.
    ip -n "mf$k" neigh replace 172.16.0.2 lladdr 06:00:ac:10:00:02 dev tap0 nud permanent ||
      say "microvm $b $kind $k (pinned): ip neigh replace failed"
  else
    # Only a permanent entry left by a pinned copy is removed; any other
    # entry is left as the kernel keeps it.
    # (The check on neigh_before below catches a flush that did not work.)
    ip -n "mf$k" neigh flush to 172.16.0.2 dev tap0 nud permanent >/dev/null 2>&1 || true
  fi
  # The namespace's neighbour entry for the guest address before this restore.
  neigh=$(ip -n "mf$k" neigh show to 172.16.0.2 dev tap0 2>/dev/null | head -1) || neigh=  # pipe-ok: ip lists at most one neighbour for one address, so it writes once and head reads it all
  if [[ $mode != pinned && $neigh == *PERMANENT* ]]; then
    fail_check "microvm $b $kind $k ($mode): a permanent neighbour entry is left: $neigh"
  fi
  rm -f "$RUN/fc$k.times"
  ((cap)) && pcap_start "$k"
  c0=$(net_counters "$k")
  # A traced copy also has Firecracker write its metrics. Configuring them is
  # one more API call before the load, inside the timed interval, so the
  # untraced copies are the ones without either.
  if ((traced)); then
    metrics=(-metrics "$RUN/fc$k.metrics")
    # The namespace's retransmission interval for unresolved entries, which
    # neigh_trace.py expects between a dropped solicitation and the entry
    # becoming valid.
    rt=$(ip netns exec "mf$k" sysctl -n net.ipv4.neigh.tap0.retrans_time_ms 2>/dev/null) && [[ $rt =~ ^[0-9]+$ ]] ||
      { rt=null; missing retrans_interval "microvm $b $kind $k ($mode)"; }
    psi0=$(pressure_json) || psi0=null
    python3 "$SRC/vm/cpu_use.py" snap "$RUN" >"$RUN/cpu$k.0" || rm -f "$RUN/cpu$k.0"
    trace_start
  fi
  res=$($MFT probe $after -url "$url/state" -- \
    "$MFT" fc-restore -ns "mf$k" -sock "$RUN/fc$k.sock" -snap "$STATE/$b.vmstate" -mem "$STATE/$b.mem" \
    -log "$RUN/fc$k.log" -pidfile "$RUN/fc$k.pid" -times "$RUN/fc$k.times" ${metrics[@]+"${metrics[@]}"}) || true
  # Read right after the first answer, before anything else reaches the copy.
  if ((traced)); then
    trace_stop "$k"
    lost=$TRACE_LOST
    ((lost == 0)) || missing trace_events_lost "microvm $b $kind $k ($mode): the trace lost $lost events"
    thr=$(fc_threads "$k") || thr=null
    flt=$(fc_faults "$k") || flt=null
    psi1=$(pressure_json) || psi1=null
    # What had the VM's CPUs from just before the restore command to now.
    cpu=$(python3 "$SRC/vm/cpu_use.py" snap "$RUN" >"$RUN/cpu$k.1" &&
      python3 "$SRC/vm/cpu_use.py" diff "$RUN/cpu$k.0" "$RUN/cpu$k.1" "$k") || cpu=null
    rm -f "$RUN/cpu$k.0" "$RUN/cpu$k.1"
    [[ $cpu != null ]] || missing cpu_use "microvm $b $kind $k ($mode): what had the CPUs"
  fi
  c1=$(net_counters "$k")
  nafter=$(neigh_state "$k")
  nsol=$(neigh_solicitations "$k")
  if ((traced)) && ! jq -e 'length > 0' <<<"$thr" >/dev/null 2>&1; then
    missing thread_times "microvm $b $kind $k ($mode): per-thread CPU times for Firecracker"
    thr=null
  fi
  if ((traced)) && ! jq -ne --argjson f "$flt" --argjson a "$psi0" --argjson z "$psi1" \
    '$f.major != null and $a.cpu.some.total_us != null and $z.memory.some.total_us != null' >/dev/null 2>&1; then
    missing faults_pressure "microvm $b $kind $k ($mode): fault counts or pressure figures: $flt"
    flt=null psi0=null psi1=null
  fi
  # Firecracker's network-device counters from its start to now (its first
  # flush covers everything since it started).
  if ((traced)); then
    fcm=$(fc_api "$k" PUT /actions '{"action_type":"FlushMetrics"}' >/dev/null &&
      tail -n 1 "$RUN/fc$k.metrics" | jq -ce '.net') || fcm=null
    rm -f "$RUN/fc$k.metrics"
    [[ $fcm != null ]] || missing fc_metrics "microvm $b $kind $k ($mode): Firecracker metrics after the first answer"
  fi
  ((cap)) && pcap_stop "$k"
  if [[ $mode == pinned ]]; then
    pin_held=true
    if [[ $nafter != PERMANENT ]]; then
      pin_held=false PINS_LOST=$((PINS_LOST + 1))
      say "microvm $b $kind $k (pinned): the neighbour entry is '$nafter' after the first answer (counted)"
    fi
  fi
  load_us=$(sed -n "s/.*'load snapshot' API request took \([0-9]*\) us.*/\1/p" "$RUN/fc$k.log" | tail -1)
  times=$(cat "$RUN/fc$k.times" 2>/dev/null) || times=
  if ((traced)); then
    t0=$(jq -r '.t0_mono_ns // empty' <<<"$res" 2>/dev/null) || t0=
    nt=$(python3 "$SRC/vm/neigh_trace.py" "$RUN/neigh$k.trace" "${t0:-0}" \
      "$(jq -r '.loaded.mono_ns // empty' <<<"${times:-null}")") || nt='{"error":"neigh_trace.py failed"}'
    rm -f "$RUN/neigh$k.trace"
    # Every restore attaches Firecracker to the tap inside the traced interval,
    # so every trace, in every mode, holds the queue's activation.
    if [[ -z $t0 ]] || ! jq -e '.error == null and (.qdisc_activated_ms | length) > 0' <<<"$nt" >/dev/null; then
      missing trace "microvm $b $kind $k ($mode): the address-resolution trace is empty or unreadable: $nt"
    fi
  fi
  record "$kind" microvm "$b" "$v" "$r" "$k" "$res" "$COUNTER_TARGET" "$SRC_INSTANCE" "$url" \
    "$(jq -cn --argjson x "$extra" --argjson l "${load_us:-null}" --argjson t "${times:-null}" \
      --arg mode "$mode" --arg neigh "$neigh" --argjson cap "$cap" \
      --argjson c0 "$c0" --argjson c1 "$c1" --arg nafter "$nafter" --argjson nsol "${nsol:-null}" \
      --argjson traced "$traced" --argjson nt "$nt" --argjson fcm "$fcm" --argjson thr "$thr" \
      --argjson flt "$flt" --argjson psi0 "$psi0" --argjson psi1 "$psi1" --argjson cpu "$cpu" \
      --argjson rt "$rt" --argjson lost "$lost" --argjson pin "$pin_held" \
      --argjson miss "$(printf '%s\n' ${miss[@]+"${miss[@]}"} | jq -Rsc 'split("\n") | map(select(length > 0))')" '
      {probe_mode: $mode, snapshot_load_api_ms: (if $l then $l / 1000 else null end),
       fc_restore_clocks: $t, neigh_before: $neigh, neigh_after_first_answer: $nafter,
       arp_solicitations_after_first_answer: $nsol, pin_held: $pin, traced: ($traced == 1), neigh_trace: $nt,
       arp_retrans_ms: $rt, trace_lost_events: $lost,
       firecracker_net_metrics: $fcm, firecracker_threads_at_first_answer: $thr,
       firecracker_faults_at_first_answer: $flt, pressure_before: $psi0, pressure_at_first_answer: $psi1,
       pressure_stall_ms: (if $psi0 and $psi1 then
         [("cpu", "io", "memory") as $r | ("some", "full") as $k
          | {key: "\($r)_\($k)", value: (($psi1[$r][$k].total_us - $psi0[$r][$k].total_us) / 1000)}]
         | from_entries else null end),
       cpu_use: $cpu,
       net_counters_before: $c0, net_counters_after_first_answer: $c1,
       net_drops: {tap0_tx_dropped: ($c1.tap0_tx_dropped - $c0.tap0_tx_dropped),
                   tap0_qdisc_drops: ($c1.tap0_qdisc_drops - $c0.tap0_qdisc_drops),
                   arp_unresolved_discards: ($c1.arp_unresolved_discards - $c0.arp_unresolved_discards)},
       pcap: ($cap == 1), missing_readings: $miss} + $x')"
  # A slow copy (1,000 ms or more) and a failed copy keep Firecracker's
  # output, which holds the guest's console (fc_kill copies it out when the
  # copy is stopped; console_records then records its stall lines).
  local keep=0
  jq -e '(.probe.first_response_from_cmd_start_ms // 0) >= 1000 or .failed_copy' <<<"$LAST_SAMPLE" >/dev/null &&
    keep=1
  if ((keep)); then
    echo "$OUT/console/$b-$kind-$v-series$r-copy$k-$mode.log" >"$RUN/fc$k.keeplog"
    KEPT+=("$b $kind $v $r $k $mode")
  fi
  if ((cap)); then
    # Summarised after the sample is written (it reads the sample), so a
    # missing capture is counted but not listed in the sample's
    # missing_readings; the copy is marked pcap either way.
    local ps
    ps=$(python3 "$SRC/vm/pcap_summary.py" "$RUN/cap$k.pcap" <(ip -n "mf$k" -j link) <<<"$LAST_SAMPLE") ||
      ps='{"error":"pcap_summary.py failed"}'
    if ! jq -e '.error == null and (.packets // 0) > 0' <<<"$ps" >/dev/null; then
      missing pcap "microvm $b copy $k ($mode): the packet capture is empty or unreadable: $(jq -c '{packets, error}' <<<"$ps")"
    fi
    emit --argjson p "$ps" --arg build "$b" --argjson s "$r" --argjson k "$k" --arg mode "$mode" \
      '{kind: "pcap", method: "microvm", build: $build, series: $s, copy: $k, probe_mode: $mode} + $p'
    # Keep the raw capture of a slow or failed copy.
    ((keep == 0)) || cp "$RUN/cap$k.pcap" "$OUT/pcap/$b-series$r-copy$k-$mode.pcap"
    rm -f "$RUN/cap$k.pcap" "$RUN/cap$k.err"
  fi
}

# One record per kept console (see microvm_restore) once its copy has been
# stopped: the file's name and the guest kernel's lines that report a stalled
# CPU or task (soft lockup, RCU stall, hung task), which show from inside the
# guest that its vCPU did not run.
KEPT=()
console_records() {
  local e b kind v r k mode f lines miss=()
  for e in ${KEPT[@]+"${KEPT[@]}"}; do
    read -r b kind v r k mode <<<"$e"
    f=$OUT/console/$b-$kind-$v-series$r-copy$k-$mode.log
    if [[ -f $f ]]; then
      lines=$({ grep -aiE 'soft lockup|rcu.*stall|hung task|blocked for more than' "$f" || true; } |
        tr -d '\r' | jq -Rsc 'split("\n") | map(select(length > 0))')
    else
      lines=null
      missing console "microvm $b $kind $k ($mode): its console was to be kept but is missing"
    fi
    emit --arg build "$b" --arg ck "$kind" --arg v "$v" --argjson s "$r" --argjson k "$k" --arg mode "$mode" \
      --arg file "${f##*/}" --argjson lines "$lines" \
      '{kind: "console", method: "microvm", build: $build, copy_kind: $ck, variant: $v, run: $s, copy: $k,
        probe_mode: $mode, file: $file, stall_lines: $lines}'
  done
  KEPT=()
}

fc_pids() { # n -> MAIN_PIDS of copies 1..n
  local i
  MAIN_PIDS=
  for ((i = 1; i <= $1; i++)); do MAIN_PIDS+="$(<"$RUN/fc$i.pid") "; done
}

microvm_series() { # build series mode
  local b=$1 s=$2 mode=$3 base base_avail n=0 k usable=()
  base=$(meminfo_json)
  base_avail=$(jq .MemAvailable <<<"$base")
  for ((k = 1; k <= COPIES; k++)); do
    if ! room_for_one_more "$base_avail" "$n"; then
      emit --arg build "$b" --argjson s "$s" --argjson n "$n" --arg mode "$mode" \
        --argjson avail "$(meminfo_kb MemAvailable)" \
        '{kind: "limit", method: "microvm", build: $build, series: $s, probe_mode: $mode, copies_reached: $n,
          memavailable_kb: $avail, reason: "MemAvailable would fall below the 400 MiB reserve with one more copy"}'
      say "microvm $b series $s ($mode): memory full after $n copies"
      break
    fi
    microvm_restore copy "$b" warm "$s" "$k" "$mode" "{\"series\":$s}"
    ((LAST_FAILED_COPY)) || usable+=("$k")
    n=$k
    if [[ $mode == during ]] && ((k == 1 || k == 10 || k == 50 || k == COPIES)); then
      fc_pids "$k"
      mem_sample microvm "$b" copies "$s" "$k" "$base" "$MAIN_PIDS"
    fi
  done
  if [[ $mode == during ]] && ((n != 1 && n != 10 && n != 50 && n != COPIES && n > 0)); then
    fc_pids "$n"
    mem_sample microvm "$b" copies "$s" "$n" "$base" "$MAIN_PIDS"
  fi
  independence microvm "$b" "$s" "$n" "$mode" fc_url ${usable[@]+"${usable[@]}"}
  ask_again
  for ((k = 1; k <= n; k++)); do fc_kill "$k"; done
  console_records
}

microvm_write() { # build rep n
  local b=$1 rep=$2 n=$3 base k urls=()
  base=$(meminfo_json)
  for ((k = 1; k <= n; k++)); do
    microvm_restore write_copy "$b" warm "$rep" "$k" during "{\"series\":$rep,\"write_copies\":$n}"
    urls+=("$(fc_url "$k")")
  done
  fc_pids "$n"
  mem_sample microvm "$b" before_write "$rep" "$n" "$base" "$MAIN_PIDS"
  dirty_all "${urls[@]}"
  mem_sample microvm "$b" after_write "$rep" "$n" "$base" "$MAIN_PIDS"
  ask_again
  for ((k = 1; k <= n; k++)); do fc_kill "$k"; done
  console_records
}

# ------------------------------------------------------------ diagnostics --
# What a cold start is made of, in the Lima VM and in the nested microVM guest:
# read the data set from disk and from the page cache, hash it, allocate a
# zeroed buffer of its size, and a CPU-only loop (vm/diag.py).
diagnostics() { # run
  local r=$1 line cfg
  drop_caches
  line=$(python3 "$SRC/vm/diag.py" "$STATE/dataset.bin" "Lima VM (caches dropped first)" | sed -n 's/^mf-diag://p')
  emit --argjson d "$line" --argjson r "$r" '{kind: "diag", run: $r} + $d'
  fc_kill 0
  cfg=$(fc_config go /opt/mf/diag)
  timeout 300 nsenter --net=/run/netns/mf0 firecracker --api-sock "$RUN/fc0.sock" --config-file "$cfg" \
    >"$RUN/diag.log" 2>&1 || true
  rm -f "$RUN/fc0.sock"
  line=$(sed -n 's/.*mf-diag://p' "$RUN/diag.log" | tr -d '\r')
  if [[ -n $line ]]; then
    emit --argjson d "$line" --argjson r "$r" '{kind: "diag", run: $r} + $d'
  else
    fail_check "guest diagnostic printed nothing"
  fi
  say "diagnostics run $r done"
}

# --------------------------------------------------------- wedge comparison --
# Does probing a CRIU copy while `podman container restore` is still running
# leave it wedged? Each trial restores one copy, checks it as everywhere else,
# and removes it. Mode "during": the usual probe, which starts with the restore
# command. Mode "after": the restore command runs to completion first, then the
# probe starts (its first_response_ms counts from then). conntrack -E runs for
# the whole phase (its timestamps are wall clock), so connection-tracking
# entries destroyed during a restore can be matched to a trial by time and the
# copy's address; both clocks are read at the start and end of each trial, and
# a trial in which the wall clock moved against the monotonic one is marked
# clock_ok=false and left out of that matching.
wedge_trial() { # build mode trial
  local b=$1 mode=$2 t=$3 port=18090 url=http://127.0.0.1:18090 res c0 c1 ip after='' lc
  podman rm -f -t 0 mf-w >/dev/null 2>&1 || true
  [[ $mode == after ]] && after=-after
  c0=$(clocks_json)
  res=$($MFT probe $after -url "$url/state" -- \
    podman container restore --import "$STATE/ckpt-$b.tar" --name mf-w --publish "127.0.0.1:$port:8080") || true
  c1=$(clocks_json)
  ip=$(podman inspect -f '{{.NetworkSettings.IPAddress}}' mf-w 2>/dev/null) || ip=
  lc=$(listen_counters mf-w)
  record wedge_trial criu "$b" "$mode" "$t" 1 "$res" "$COUNTER_TARGET" "$SRC_INSTANCE" "$url" \
    "$(jq -cn --arg ip "$ip" --argjson c0 "$c0" --argjson c1 "$c1" --argjson lc "$lc" --arg mode "$mode" '
      {probe_mode: $mode, copy_ip: $ip, trial_clocks: {start: $c0, end: $c1},
       clock_offset_change_ms: ((($c1.wall_ns - $c1.mono_ns) - ($c0.wall_ns - $c0.mono_ns)) / 1e6),
       listen_counters_after_first_response: $lc}
      | .clock_ok = ((.clock_offset_change_ms | if . < 0 then -. else . end) < 1)')"
  ask_again
  podman rm -f -t 0 mf-w >/dev/null 2>&1 || true
}

wedge_compare() {
  local b t mode ct
  conntrack -E -p tcp -o timestamp >"$OUT/conntrack-events.txt" 2>&1 &
  ct=$!
  for b in "${BUILDS[@]}"; do
    say "== wedge comparison, criu $b: $TRIALS trials per mode"
    SRC_INSTANCE=${CRIU_INSTANCE[$b]} # the checkpoint taken in the main phase
    for ((t = 1; t <= TRIALS; t++)); do
      for mode in during after; do wedge_trial "$b" "$mode" "$t"; done
    done
  done
  kill "$ct" 2>/dev/null || true
  wait "$ct" 2>/dev/null || true
}

# ------------------------------------------------------------------- main --
cleanup
emit --argjson quick "$QUICK" --argjson runs "$RUNS" --argjson series "$SERIES" --argjson copies "$COPIES" \
  --argjson trials "$TRIALS" --argjson snaps "$SNAPS" --argjson wreps "$WRITE_REPS" \
  --argjson wcopies "$(printf '%s\n' "${WRITE_COPIES[@]}" | jq -sc .)" --argjson dirty "$DIRTY_MIB" \
  --argjson pcap_every "$PCAP_EVERY" --argjson trace_every "$TRACE_EVERY" --argjson hunt "$HUNT" --argjson hunt_ms "$HUNT_MS" \
  --arg expected "$EXPECTED" --argjson target "$COUNTER_TARGET" --argjson bytes "$DATASET_BYTES" \
  --argjson fcmem "$FC_MEM_MIB" --argjson fcvcpu "$FC_VCPUS" --arg started "$(date -u +%FT%TZ)" \
  --argjson clocks "$(clocks_json)" --argjson cpus "$(nproc)" --arg builds "${BUILDS[*]}" \
  --arg hpn "$(cat /sys/module/kvm/parameters/halt_poll_ns 2>/dev/null || echo unknown)" \
  '{kind: "config", quick: ($quick == 1), runs: $runs, series: $series, copies: $copies, trials: $trials,
    vm_cpus: $cpus, builds: ($builds | split(" ")), kvm_halt_poll_ns: $hpn,
    snapshot_reps: $snaps, write_reps: $wreps, write_copies: $wcopies, dirty_mib: $dirty, pcap_every: $pcap_every,
    trace_every: $trace_every, hunt_slow_copies: $hunt, hunt_slow_ms: $hunt_ms,
    probe_modes: (if $hunt > 0 then ["during"] else ["during", "pinned", "plain", "after"] end),
    verify_timeout_s: '"$VERIFY_TIMEOUT"',
    dataset_bytes: $bytes, dataset_sha256: $expected, counter_target: $target,
    microvm_mem_mib: $fcmem, microvm_vcpus: $fcvcpu, started: $started, clocks: $clocks}'

# Timed cold starts and restores of a build are interleaved, and the order
# alternates from run to run (odd runs: cold start first; even runs: restore
# first), after an untimed warm-up of each, so neither method always runs
# first or always follows the other.
# interleave VARIANT COLD_FN RESTORE_FN BUILD
interleave() {
  local v=$1 cold=$2 rest=$3 b=$4 r
  for ((r = 1; r <= RUNS; r++)); do
    if ((r % 2)); then "$cold" "$b" "$v" "$r"; "$rest" "$b" "$v" "$r"
    else "$rest" "$b" "$v" "$r"; "$cold" "$b" "$v" "$r"; fi
  done
}
criu_restore_one() { # build variant run
  criu_restore restore "$1" "$2" "$3" 1 mf-r 18081
  ask_again
  podman rm -f -t 0 mf-r >/dev/null
}
microvm_restore_one() { # build variant run
  microvm_restore restore "$1" "$2" "$3" 1 during
  ask_again
  fc_kill 1
  console_records
}

slow_copies() { # copies of the microVM method that took MS ms or more, or gave no answer to /state
  jq -s --argjson ms "$1" '[.[] | select(.kind == "copy" and .method == "microvm"
                       and (.no_state_answer or (.probe.first_response_from_cmd_start_ms // 0) >= $ms))]
                       | length' "$SAMPLES"
}

# assoc_json NAME: an associative array of counts as a JSON object.
assoc_json() {
  local -n a=$1
  local key
  for key in "${!a[@]}"; do printf '%s %s\n' "$key" "${a[$key]}"; done |
    jq -Rsc 'split("\n") | map(select(length > 0) | split(" ") | {key: .[0], value: (.[1] | tonumber)}) | from_entries'
}

finish() {
  local fc=$((FAILED_COPIES[no_state_answer] + FAILED_COPIES[wedged])) mt=0 key
  for key in "${!MISSING[@]}"; do mt=$((mt + MISSING[$key])); done
  emit --arg "done" "$(date -u +%FT%TZ)" --argjson fails "$FAILS" --argjson fc "$fc" \
    --argjson fck "$(assoc_json FAILED_COPIES)" --argjson miss "$(assoc_json MISSING)" --argjson mt "$mt" \
    --argjson pins "$PINS_LOST" --argjson clocks "$(clocks_json)" \
    '{kind: "end", finished: $done, failed_checks: $fails, failed_copies: $fc, failed_copies_by_kind: $fck,
      missing_readings: $miss, missing_readings_total: $mt, pins_lost: $pins, clocks: $clocks}'
  say "finished with $FAILS failed checks, $fc failed copies (no answer), $mt missing diagnostic readings"
  ((FAILS == 0))
}

fc_net_all() {
  # Each copy's namespace, tap and DNAT rule is set up before its clock starts;
  # the time this takes is recorded per namespace so it can be set beside the
  # Podman figures, which include their network setup.
  local k t0 net_us=()
  for ((k = 0; k <= COPIES; k++)); do
    t0=$(mono_ns)
    fc_net_up "$k"
    elapsed "$t0" "network setup mf$k"
    net_us+=("$ELAPSED_US")
  done
  emit --argjson n "$((COPIES + 1))" --argjson us "$(printf '%s\n' "${net_us[@]}" | jq -sc .)" \
    '{kind: "network_setup", method: "microvm", namespaces: $n, per_namespace_ms: ($us | map(. / 1000))}'
  # Pinning is tested once here, in mf0: a permanent entry for the guest must
  # be set and read back. Later, a pin that does not hold in a pinned copy is
  # counted in the pinned table, not a failed check.
  local pinned
  ip -n mf0 neigh replace 172.16.0.2 lladdr 06:00:ac:10:00:02 dev tap0 nud permanent 2>/dev/null || true
  pinned=$(ip -n mf0 neigh show to 172.16.0.2 dev tap0 2>/dev/null | head -1) || pinned=  # pipe-ok: ip lists at most one neighbour for one address, so it writes once and head reads it all
  ip -n mf0 neigh flush to 172.16.0.2 dev tap0 nud permanent >/dev/null 2>&1 || true
  emit --arg e "$pinned" '{kind: "pin_test", entry: $e, ok: ($e | test("PERMANENT"))}'
  [[ $pinned == *PERMANENT* ]] || fail_check "a permanent neighbour entry cannot be set in mf0: '$pinned'"
  trace_setup
}

if ((HUNT)); then
  say "== hunt: Firecracker series probed during the restore, every copy traced, until $HUNT copies of $HUNT_MS ms or more"
  fc_net_all
  # Both snapshots are taken first and the series alternate between them, so the
  # instance id each copy must report is kept per build.
  declare -A FC_INSTANCE=()
  for b in "${BUILDS[@]}"; do
    microvm_snapshot "$b" 1
    FC_INSTANCE[$b]=$SRC_INSTANCE
    microvm_restore_one "$b" warmup 0
  done
  for ((s = 1; s <= HUNT_MAX_SERIES; s++)); do
    b=${BUILDS[$(((s - 1) % ${#BUILDS[@]}))]}
    SRC_INSTANCE=${FC_INSTANCE[$b]}
    microvm_series "$b" "$s" during
    n=$(slow_copies "$HUNT_MS")
    say "hunt: $n copies of $HUNT_MS ms or more after series $s"
    ((n < HUNT)) || break
  done
  finish
  exit
fi

for b in "${BUILDS[@]}"; do
  say "== container (cold podman run) and criu (podman checkpoint/restore), $b"
  for ((i = 1; i <= SNAPS; i++)); do criu_snapshot "$b" "$i"; done
  CRIU_INSTANCE[$b]=$SRC_INSTANCE
  container_cold "$b" warmup 0
  criu_restore_one "$b" warmup 0
  for v in warm dropcache; do interleave "$v" container_cold criu_restore_one "$b"; done
  for ((s = 1; s <= SERIES; s++)); do criu_series "$b" "$s"; done
  for ((i = 1; i <= WRITE_REPS; i++)); do
    for n in "${WRITE_COPIES[@]}"; do criu_write "$b" "$i" "$n"; done
  done
done

say "== microvm (Firecracker)"
fc_net_all
for ((r = 1; r <= RUNS; r++)); do diagnostics "$r"; done
for b in "${BUILDS[@]}"; do
  say "== microvm cold boot and snapshot restore, $b"
  for ((i = 1; i <= SNAPS; i++)); do microvm_snapshot "$b" "$i"; done
  microvm_cold "$b" warmup 0
  microvm_restore_one "$b" warmup 0
  for v in warm dropcache; do interleave "$v" microvm_cold microvm_restore_one "$b"; done
  # Per series number: a series probed during the restore, one probed the
  # same way with the guest's neighbour entry pinned, and one probed the same
  # way with no diagnostic on any copy (plain); these three rotate which goes
  # first. Then one probed only after the restore command returned.
  for ((s = 1; s <= SERIES; s++)); do
    modes=(during pinned plain)
    for ((i = 0; i < 3; i++)); do
      microvm_series "$b" "$s" "${modes[$(((s - 1 + i) % 3))]}"
    done
    microvm_series "$b" "$s" after
  done
  for ((i = 1; i <= WRITE_REPS; i++)); do
    for n in "${WRITE_COPIES[@]}"; do microvm_write "$b" "$i" "$n"; done
  done
done

wedge_compare
finish
