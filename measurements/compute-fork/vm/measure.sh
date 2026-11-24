#!/usr/bin/env bash
# Runs every method for both builds inside the VM and writes raw samples to
# $OUT/samples.jsonl (one JSON object per line). Runs as root after setup.sh.
#
#   measure.sh --out DIR [--quick]
#
# Methods:
#   container  cold `podman run` of the image (method 1, the baseline)
#   criu       `podman container checkpoint --export` once, then
#              `podman container restore --import` (CRIU underneath) (method 2)
#   microvm    Firecracker: cold boot, and snapshot load (method 3)
#
# Every timing is taken by `mftool probe`: the clock starts just before the
# start or restore command is executed and stops when GET /state first
# answers 200.
set -euo pipefail
SRC=$(cd "$(dirname "$0")/.." && pwd)
source "$SRC/vm/config.sh"
source "$SRC/vm/lib.sh"

QUICK=0 OUT=
while (($#)); do
  case $1 in
    --quick) QUICK=1 ;;
    --out) OUT=$2; shift ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
  shift
done
[[ -n $OUT ]] || { echo "--out is required" >&2; exit 2; }
if ((QUICK)); then RUNS=1 SERIES=1 COPIES=10 TRIALS=3; else RUNS=5 SERIES=5 COPIES=50 TRIALS=20; fi
BUILDS=(go python)
RUN=/run/mf-compute-fork
MFT=$STATE/bin/mftool
EXPECTED=$(<"$STATE/dataset.sha256")
# Stop adding copies when MemAvailable would fall below this after one more.
RESERVE_KB=$((400 * 1024))
SAMPLES=$OUT/samples.jsonl
FAILS=0
# A copy that answered its first request with the right state but then does not
# answer /verify within VERIFY_TIMEOUT is counted as wedged, not failed: the
# single-threaded Python server has no read timeout, so a half-open connection
# blocks it for good. Normal /verify takes at most ~2 s (restored microVM).
WEDGED=0 LAST_WEDGED=0
declare -A CRIU_INSTANCE=()
VERIFY_TIMEOUT=30
# Every other harness request is bounded too, so a wedged copy cannot stall the run.
HTTP_TIMEOUT=10
hcurl() { curl -fsS --max-time "$HTTP_TIMEOUT" "$@"; }

mkdir -p "$OUT" "$RUN"
: >"$SAMPLES"

say() { printf '[measure] %s\n' "$*" >&2; }
now_ns() { date +%s%N; }
drop_caches() { sync; echo 3 >/proc/sys/vm/drop_caches; }
emit() { jq -cn "$@" >>"$SAMPLES"; }

cleanup() {
  local ids
  ids=$(podman ps -aq --filter name=mf- 2>/dev/null || true)
  [[ -z $ids ]] || podman rm -f -t 0 $ids >/dev/null 2>&1 || true
  pkill -9 -x mftool 2>/dev/null || true
  pkill -9 -x firecracker 2>/dev/null || true
  pkill -x conntrack 2>/dev/null || true
  for ns in $(ip netns list 2>/dev/null | awk '$1 ~ /^mf[0-9]+$/ {print $1}'); do
    fc_net_down "${ns#mf}"
  done
  rm -f "$RUN"/fc*.sock "$RUN"/fc*.pid
}
trap cleanup EXIT
# A dropped SSH session (the host side killed or the host asleep) sends HUP;
# turning it into an exit runs the cleanup above.
trap 'exit 129' HUP INT TERM

# record KIND METHOD BUILD VARIANT RUN COPY PROBE_JSON WANT_COUNTER WANT_INSTANCE URL [EXTRA_JSON]
# Checks the first response against the expected state, asks the service to
# re-hash the data it holds (/verify), and appends one sample.
record() {
  local kind=$1 method=$2 build=$3 variant=$4 run=$5 copy=$6 res=$7 wc=$8 wi=$9 url=${10} extra=${11:-'{}'}
  [[ -n $res ]] || res='{"ok":false,"error":"probe printed nothing"}'
  local t0 vsum vms line vrc=0
  t0=$(now_ns)
  vsum=$(curl -fsS --max-time "$VERIFY_TIMEOUT" "$url/verify") || vrc=$?
  if ((vrc == 28)); then vsum=timeout
  elif ((vrc)); then vsum=error
  else vsum=$(jq -r .checksum <<<"$vsum" 2>/dev/null) || vsum=error
  fi
  vms=$((($(now_ns) - t0) / 1000000))
  line=$(jq -cn --argjson r "$res" --argjson x "$extra" \
    --arg kind "$kind" --arg method "$method" --arg build "$build" --arg variant "$variant" \
    --argjson run "$run" --argjson copy "$copy" --argjson wc "$wc" --arg wi "$wi" \
    --arg exp "$EXPECTED" --arg vsum "$vsum" --argjson vms "$vms" '
    ($r.body // {}) as $s
    | {kind: $kind, method: $method, build: $build, variant: $variant, run: $run, copy: $copy,
       ok: ($r.ok == true), error: $r.error,
       first_response_ms: $r.first_response_ms, cmd_exit_ms: $r.cmd_exit_ms, cmd_rc: $r.cmd_rc,
       counter: $s.counter, instance: $s.instance,
       counter_ok: ($s.counter == $wc),
       checksum_ok: ($s.checksum == $exp),
       instance_ok: (if $wi == "" then ($s.instance != null) else ($s.instance == $wi) end),
       verify_ok: ($vsum == $exp), verify_ms: $vms, verify_timeout_s: '"$VERIFY_TIMEOUT"'}
    | .wedged = (.ok and $vsum == "timeout")
    | .state_ok = (.ok and .cmd_rc == 0 and .counter_ok and .checksum_ok and .instance_ok and (.verify_ok or .wedged))
    | . + $x')
  echo "$line" >>"$SAMPLES"
  local fr sok
  fr=$(jq -r '.first_response_ms // "-"' <<<"$line")
  sok=$(jq -r .state_ok <<<"$line")
  say "$method $build $kind $variant run=$run copy=$copy first_response_ms=$fr state_ok=$sok"
  LAST_WEDGED=0
  if [[ $(jq -r .wedged <<<"$line") == true ]]; then
    LAST_WEDGED=1 WEDGED=$((WEDGED + 1))
    say "WEDGED (answered with its state, then no answer to /verify within ${VERIFY_TIMEOUT} s): $line"
  fi
  if [[ $sok != true ]]; then
    FAILS=$((FAILS + 1))
    say "FAILED: $line"
  fi
}

# mem_sample METHOD BUILD VARIANT SERIES COPIES BASE_AVAIL_KB "MAIN_PIDS" ["OVERHEAD_PIDS"]
# Proportional set size of the processes that hold each copy (MAIN), plus
# per-copy helper processes (OVERHEAD, e.g. conmon) kept separate.
mem_sample() {
  local method=$1 build=$2 variant=$3 series=$4 n=$5 base=$6 main=$7 over=${8:-}
  local pm po='{}' avail
  pm=$($MFT pss $main)
  [[ -z $over ]] || po=$($MFT pss $over)
  avail=$(meminfo_kb MemAvailable)
  emit --argjson pm "$pm" --argjson po "$po" --arg method "$method" --arg build "$build" \
    --arg variant "$variant" --argjson series "$series" --argjson n "$n" \
    --argjson base "$base" --argjson avail "$avail" '
    def sum(f): [.[] | f] | add // 0;
    {kind: "memory", method: $method, build: $build, variant: $variant, series: $series, copies: $n,
     processes: ($pm | length),
     pss_kb: ($pm | sum(.Pss)), pss_anon_kb: ($pm | sum(.Pss_Anon)), pss_file_kb: ($pm | sum(.Pss_File)),
     rss_kb: ($pm | sum(.Rss)), private_kb: ($pm | sum(.Private_Clean + .Private_Dirty)),
     overhead_pss_kb: ($po | sum(.Pss)),
     memavailable_kb: $avail, memavailable_drop_kb: ($base - $avail)}'
  say "$method $build memory copies=$n pss_mb=$(( $(jq -r '[.[].Pss]|add' <<<"$pm") / 1024 ))"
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

# independence METHOD BUILD SERIES N URL_FN: advance copy 1, read copies 2 and N.
independence() {
  local method=$1 build=$2 series=$3 n=$4 urlfn=$5
  shift 5
  local u=("$@") # copies that are not wedged, in restore order
  ((${#u[@]} >= 2)) || return 0
  local a=${u[0]} p=${u[1]} z=${u[${#u[@]} - 1]} ca cp cz
  ca=$(hcurl -X POST "$($urlfn "$a")/inc" | jq .counter) || ca=
  cp=$(hcurl "$($urlfn "$p")/state" | jq .counter) || cp=
  cz=$(hcurl "$($urlfn "$z")/state" | jq .counter) || cz=
  ca=${ca:-null} cp=${cp:-null} cz=${cz:-null}
  local ok=false
  [[ $ca == $((COUNTER_TARGET + 1)) && $cp == "$COUNTER_TARGET" && $cz == "$COUNTER_TARGET" ]] && ok=true
  emit --arg method "$method" --arg build "$build" --argjson series "$series" --argjson n "$n" \
    --argjson a "$a" --argjson p "$p" --argjson z "$z" \
    --argjson ca "$ca" --argjson cp "$cp" --argjson cz "$cz" --argjson ok "$ok" \
    '{kind: "independence", method: $method, build: $build, series: $series, copies: $n,
      advanced_copy: $a, advanced_counter: $ca, read_copies: [$p, $z], read_counters: [$cp, $cz], ok: $ok}'
  say "$method $build independence: copy$a=$ca after inc, copy$p=$cp copy$z=$cz ok=$ok"
  [[ $ok == true ]] || FAILS=$((FAILS + 1))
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
    mem_sample container "$b" cold 0 1 "$(meminfo_kb MemAvailable)" "${pids% *}" "${pids#* }"
  fi
  podman rm -f -t 0 "$name" >/dev/null
}

# ---------------------------------------------------------------- method 2 --
criu_snapshot() { # build -> sets SRC_INSTANCE
  local b=$1 url=http://127.0.0.1:18080 st t0 ms stats
  podman rm -f -t 0 mf-src >/dev/null 2>&1 || true
  $MFT probe -url "$url/state" -- podman run -d --name mf-src -p 127.0.0.1:18080:8080 "localhost/mf-svc-$b" >/dev/null
  st=$(advance_counter "$url")
  SRC_INSTANCE=$(jq -r .instance <<<"$st")
  rm -f "$STATE/ckpt-$b.tar"
  # The source's TCP sockets just before the checkpoint. It is taken without
  # --tcp-established, so CRIU would refuse to dump an established connection;
  # the list shows what the image can hold (expected: the listening socket only).
  local socks
  socks=$(nsenter -t "$(podman inspect -f '{{.State.Pid}}' mf-src)" -n ss -tanH | jq -Rsc 'split("\n") | map(select(length > 0))')
  t0=$(now_ns)
  stats=$(podman container checkpoint --export "$STATE/ckpt-$b.tar" --compress none --print-stats mf-src)
  ms=$((($(now_ns) - t0) / 1000000))
  emit --arg build "$b" --argjson ms "$ms" --argjson st "$st" --argjson sz "$(file_sizes "$STATE/ckpt-$b.tar")" \
    --argjson stats "$stats" --argjson socks "$socks" \
    '{kind: "snapshot", method: "criu", build: $build, create_ms: $ms, source_state: $st,
      files: ["checkpoint tar (podman --export, --compress none)"], podman_stats: $stats,
      checkpoint_tcp_established_option: false, source_tcp_sockets_at_checkpoint: $socks} + $sz'
  say "criu $b checkpoint: ${ms} ms, $(stat -c %s "$STATE/ckpt-$b.tar") bytes"
  # TIME-WAIT entries (from the /inc calls) belong to the kernel, not to the
  # process, so there is nothing of them in the image; any other state than
  # those and the listener would be a connection the image could carry.
  if jq -e '(map(select(startswith("LISTEN"))) | length) != 1
            or any(.[]; (startswith("LISTEN") or startswith("TIME-WAIT")) | not)' <<<"$socks" >/dev/null; then
    say "FAILED: at checkpoint the source held a TCP socket other than its listener (and kernel TIME-WAIT entries): $socks"
    FAILS=$((FAILS + 1))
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
    "$(jq -cn --argjson a "$stats" --argjson b "$extra" '$a + $b')"
}

criu_url() { echo "http://127.0.0.1:$((19000 + $1))"; }

criu_series() { # build series
  local b=$1 s=$2 base n=0 k pids main over usable=()
  base=$(meminfo_kb MemAvailable)
  for ((k = 1; k <= COPIES; k++)); do
    if ! room_for_one_more "$base" "$n"; then
      emit --arg build "$b" --argjson s "$s" --argjson n "$n" --argjson avail "$(meminfo_kb MemAvailable)" \
        '{kind: "limit", method: "criu", build: $build, series: $s, copies_reached: $n, memavailable_kb: $avail,
          reason: "MemAvailable would fall below the 400 MiB reserve with one more copy"}'
      say "criu $b series $s: memory full after $n copies"
      break
    fi
    criu_restore copy "$b" warm "$s" "$k" "mf-cp$k" $((19000 + k)) "{\"series\":$s}"
    ((LAST_WEDGED)) || usable+=("$k")
    n=$k
    if ((k == 1 || k == 10 || k == 50 || k == COPIES)); then
      main= over=
      for ((i = 1; i <= k; i++)); do
        pids=$(podman inspect -f '{{.State.Pid}} {{.State.ConmonPid}}' "mf-cp$i")
        main+="${pids% *} " over+="${pids#* } "
      done
      mem_sample criu "$b" copies "$s" "$k" "$base" "$main" "$over"
    fi
  done
  if ((n != 1 && n != 10 && n != 50 && n != COPIES && n > 0)); then
    main= over=
    for ((i = 1; i <= n; i++)); do
      pids=$(podman inspect -f '{{.State.Pid}} {{.State.ConmonPid}}' "mf-cp$i")
      main+="${pids% *} " over+="${pids#* } "
    done
    mem_sample criu "$b" copies "$s" "$n" "$base" "$main" "$over"
  fi
  independence criu "$b" "$s" "$n" criu_url "${usable[@]}"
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
    mem_sample microvm "$b" cold 0 1 "$(meminfo_kb MemAvailable)" "$(<"$RUN/fc0.pid")"
  fi
  fc_kill 0
}

microvm_snapshot() { # build -> sets SRC_INSTANCE
  local b=$1 url st t0 ms cfg
  url=$(fc_url 0)
  cfg=$(fc_config "$b")
  fc_kill 0
  $MFT probe -url "$url/state" -- \
    "$MFT" fc-boot -ns mf0 -sock "$RUN/fc0.sock" -config "$cfg" -log "$RUN/fc0.log" -pidfile "$RUN/fc0.pid" >/dev/null
  st=$(advance_counter "$url")
  SRC_INSTANCE=$(jq -r .instance <<<"$st")
  rm -f "$STATE/$b.vmstate" "$STATE/$b.mem"
  t0=$(now_ns)
  fc_api 0 PATCH /vm '{"state":"Paused"}'
  fc_api 0 PUT /snapshot/create \
    "{\"snapshot_type\":\"Full\",\"snapshot_path\":\"$STATE/$b.vmstate\",\"mem_file_path\":\"$STATE/$b.mem\"}"
  ms=$((($(now_ns) - t0) / 1000000))
  emit --arg build "$b" --argjson ms "$ms" --argjson st "$st" \
    --argjson sz "$(file_sizes "$STATE/$b.vmstate" "$STATE/$b.mem")" \
    --argjson mem "$(file_sizes "$STATE/$b.mem")" --argjson mib "$FC_MEM_MIB" \
    '{kind: "snapshot", method: "microvm", build: $build, create_ms: $ms, source_state: $st,
      files: ["vm state", "guest memory (\($mib) MiB guest)"], memory_file: $mem} + $sz'
  say "microvm $b snapshot: ${ms} ms"
  fc_kill 0
}

microvm_restore() { # kind build variant run copy [extra-json]
  local kind=$1 b=$2 v=$3 r=$4 k=$5 extra=${6:-'{}'} url res load_us
  url=$(fc_url "$k")
  fc_kill "$k"
  [[ $v != dropcache ]] || drop_caches
  res=$($MFT probe -url "$url/state" -- \
    "$MFT" fc-restore -ns "mf$k" -sock "$RUN/fc$k.sock" -snap "$STATE/$b.vmstate" -mem "$STATE/$b.mem" \
    -log "$RUN/fc$k.log" -pidfile "$RUN/fc$k.pid") || true
  load_us=$(sed -n "s/.*'load snapshot' API request took \([0-9]*\) us.*/\1/p" "$RUN/fc$k.log" | tail -1)
  record "$kind" microvm "$b" "$v" "$r" "$k" "$res" "$COUNTER_TARGET" "$SRC_INSTANCE" "$url" \
    "$(jq -cn --argjson x "$extra" --argjson l "${load_us:-null}" '{snapshot_load_api_ms: (if $l then $l / 1000 else null end)} + $x')"
}

microvm_series() { # build series
  local b=$1 s=$2 base n=0 k main usable=()
  base=$(meminfo_kb MemAvailable)
  for ((k = 1; k <= COPIES; k++)); do
    if ! room_for_one_more "$base" "$n"; then
      emit --arg build "$b" --argjson s "$s" --argjson n "$n" --argjson avail "$(meminfo_kb MemAvailable)" \
        '{kind: "limit", method: "microvm", build: $build, series: $s, copies_reached: $n, memavailable_kb: $avail,
          reason: "MemAvailable would fall below the 400 MiB reserve with one more copy"}'
      say "microvm $b series $s: memory full after $n copies"
      break
    fi
    microvm_restore copy "$b" warm "$s" "$k" "{\"series\":$s}"
    ((LAST_WEDGED)) || usable+=("$k")
    n=$k
    if ((k == 1 || k == 10 || k == 50 || k == COPIES)); then
      main=
      for ((i = 1; i <= k; i++)); do main+="$(<"$RUN/fc$i.pid") "; done
      mem_sample microvm "$b" copies "$s" "$k" "$base" "$main"
    fi
  done
  if ((n != 1 && n != 10 && n != 50 && n != COPIES && n > 0)); then
    main=
    for ((i = 1; i <= n; i++)); do main+="$(<"$RUN/fc$i.pid") "; done
    mem_sample microvm "$b" copies "$s" "$n" "$base" "$main"
  fi
  independence microvm "$b" "$s" "$n" fc_url "${usable[@]}"
  for ((k = 1; k <= n; k++)); do fc_kill "$k"; done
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
    say "FAILED: guest diagnostic printed nothing"
    FAILS=$((FAILS + 1))
  fi
  say "diagnostics run $r done"
}

# --------------------------------------------------------- wedge comparison --
# Does probing a CRIU copy while `podman container restore` is still running
# leave it wedged? Each trial restores one copy, checks it as everywhere else,
# and removes it. Mode "during": the usual probe, which starts with the restore
# command. Mode "after": the restore command runs to completion first, then the
# probe starts (its first_response_ms counts from then). conntrack -E runs for
# the whole phase, so connection-tracking entries destroyed during a restore
# can be matched to a trial by time and the copy's address.
wedge_trial() { # build mode trial
  local b=$1 mode=$2 t=$3 port=18090 url=http://127.0.0.1:18090 res t0 restore_ms=null ip
  podman rm -f -t 0 mf-w >/dev/null 2>&1 || true
  t0=$(now_ns)
  if [[ $mode == during ]]; then
    res=$($MFT probe -url "$url/state" -- \
      podman container restore --import "$STATE/ckpt-$b.tar" --name mf-w --publish "127.0.0.1:$port:8080") || true
  else
    if podman container restore --import "$STATE/ckpt-$b.tar" --name mf-w --publish "127.0.0.1:$port:8080" >/dev/null; then
      restore_ms=$((($(now_ns) - t0) / 1000000))
      res=$($MFT probe -url "$url/state" -- true) || true
    else
      res='{"ok":false,"error":"podman container restore failed"}'
    fi
  fi
  ip=$(podman inspect -f '{{.NetworkSettings.IPAddress}}' mf-w 2>/dev/null) || ip=
  record wedge_trial criu "$b" "$mode" "$t" 1 "$res" "$COUNTER_TARGET" "$SRC_INSTANCE" "$url" \
    "$(jq -cn --arg ip "$ip" --argjson t0 "$((t0 / 1000000))" --argjson rm "$restore_ms" \
      '{copy_ip: $ip, trial_start_epoch_ms: $t0, restore_cmd_ms: $rm}')"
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
  --arg expected "$EXPECTED" --argjson target "$COUNTER_TARGET" --argjson bytes "$DATASET_BYTES" \
  --argjson fcmem "$FC_MEM_MIB" --argjson fcvcpu "$FC_VCPUS" --arg started "$(date -u +%FT%TZ)" \
  '{kind: "config", quick: ($quick == 1), runs: $runs, series: $series, copies: $copies,
    dataset_bytes: $bytes, dataset_sha256: $expected, counter_target: $target,
    microvm_mem_mib: $fcmem, microvm_vcpus: $fcvcpu, started: $started}'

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
  podman rm -f -t 0 mf-r >/dev/null
}
microvm_restore_one() { # build variant run
  microvm_restore restore "$1" "$2" "$3" 1
  fc_kill 1
}

for b in "${BUILDS[@]}"; do
  say "== container (cold podman run) and criu (podman checkpoint/restore), $b"
  criu_snapshot "$b"
  CRIU_INSTANCE[$b]=$SRC_INSTANCE
  container_cold "$b" warmup 0
  criu_restore_one "$b" warmup 0
  for v in warm dropcache; do interleave "$v" container_cold criu_restore_one "$b"; done
  for ((s = 1; s <= SERIES; s++)); do criu_series "$b" "$s"; done
done

say "== microvm (Firecracker)"
t0=$(now_ns)
for ((k = 0; k <= COPIES; k++)); do fc_net_up "$k"; done
emit --argjson n "$((COPIES + 1))" --argjson ms "$((($(now_ns) - t0) / 1000000))" \
  '{kind: "network_setup", method: "microvm", namespaces: $n, total_ms: $ms, per_namespace_ms: ($ms / $n)}'
for ((r = 1; r <= RUNS; r++)); do diagnostics "$r"; done
for b in "${BUILDS[@]}"; do
  say "== microvm cold boot and snapshot restore, $b"
  microvm_snapshot "$b"
  microvm_cold "$b" warmup 0
  microvm_restore_one "$b" warmup 0
  for v in warm dropcache; do interleave "$v" microvm_cold microvm_restore_one "$b"; done
  for ((s = 1; s <= SERIES; s++)); do microvm_series "$b" "$s"; done
done

wedge_compare

emit --arg done "$(date -u +%FT%TZ)" --argjson fails "$FAILS" --argjson wedged "$WEDGED" \
  '{kind: "end", finished: $done, failed_checks: $fails, wedged_copies: $wedged}'
say "finished with $FAILS failed checks and $WEDGED wedged copies"
((FAILS == 0))
