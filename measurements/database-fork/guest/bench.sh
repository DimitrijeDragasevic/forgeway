#!/usr/bin/env bash
# Guest-side benchmark. Runs inside the VM (started by ../run.sh).
# usage: bench.sh OUTDIR [--quick] [--sizes "1gb 10gb"] [--long] [--reps N]
set -u -o pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
. "$HERE/lib.sh"

OUTDIR=$1; shift
QUICK=0; SIZES="1gb"; LONG=0; R=5; W=60
while [ $# -gt 0 ]; do
  case $1 in
    --quick) QUICK=1 ;;
    --sizes) SIZES=$2; shift ;;
    --long) LONG=1 ;;
    --reps) R=$2; shift ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
  shift
done
if [ $QUICK = 1 ]; then SIZES=quick; R=${R_QUICK:-1}; W=10; fi
mkdir -p "$OUTDIR"

# ---------- per-size parameters ----------
size_params() {
  case $1 in
    quick) SCALE=20;  CHEAP_N=3;   COPY_N=2;  COPY_CAP=120; LOAD_RAMP=4 ;;
    1gb)   SCALE=68;  CHEAP_N=100; COPY_N=100; COPY_CAP=300; LOAD_RAMP=10 ;;
    10gb)  SCALE=680; CHEAP_N=100; COPY_N=100; COPY_CAP=1800; LOAD_RAMP=10 ;;
    *) echo "unknown size $1" >&2; exit 2 ;;
  esac
  if [ $LONG = 1 ] && [ $QUICK = 0 ]; then COPY_N=100; COPY_CAP=86400; fi
  EXPECT_ROWS=$(( SCALE * 100000 ))
}

# ---------- storage ----------
setup_fs() {
  if ! mountpoint -q "$MNT"; then
    local dev
    dev=/dev/$(lsblk -b -dn -o NAME,SIZE | awk '$2 > 50e9 {print $1; exit}')
    [ -b "$dev" ] || { echo "no data disk found" >&2; exit 1; }
    sudo blkid "$dev" | grep -q btrfs || sudo mkfs.btrfs -q -f -L mfdata -m single -d single "$dev"
    sudo mkdir -p "$MNT"; sudo mount -o noatime "$dev" "$MNT"; sudo chown "$USER" "$MNT"
  fi
  mkdir -p "$SOCK"
}

# stop every postgres of ours and remove all but the golden subvolume of this size
reset_base() {
  pkill -u "$USER" -x postgres 2>/dev/null; sleep 1
  local s
  for s in "$BASE"/*/; do
    [ -d "$s" ] || continue
    case $s in "$BASE/golden/"|"$BASE/logs/") continue ;; esac
    sudo btrfs subvolume delete "${s%/}" >/dev/null 2>&1
  done
  mkdir -p "$BASE/logs"; rm -f "$BASE"/logs/*
  sudo btrfs subvolume sync "$MNT" >/dev/null 2>&1
}

make_golden() {
  if [ -f "$BASE/golden.scale" ] && [ "$(cat "$BASE/golden.scale")" = "$SCALE" ]; then return; fi
  log "building golden cluster for $SIZE (pgbench scale $SCALE)"
  sudo btrfs subvolume delete "$BASE/golden" >/dev/null 2>&1
  sudo btrfs subvolume create "$BASE/golden" >/dev/null && sudo chown "$USER" "$BASE/golden" && chmod 700 "$BASE/golden"
  initdb -D "$BASE/golden" -U postgres --auth=trust >/dev/null || exit 1
  cat >> "$BASE/golden/postgresql.conf" <<CONF
port = $SRC_PORT
listen_addresses = ''
unix_socket_directories = '$SOCK'
shared_buffers = 512MB
max_wal_size = 2GB
max_connections = 50
CONF
  pg_ctl -D "$BASE/golden" -l "$BASE/logs/golden.log" -w -s start || exit 1
  createdb -p $SRC_PORT bench
  pgbench -p $SRC_PORT -i -s "$SCALE" -q bench >/dev/null 2>&1 || exit 1
  q $SRC_PORT bench "CREATE TABLE fork_marker(tag text)" >/dev/null
  q $SRC_PORT bench "CHECKPOINT" >/dev/null
  pg_ctl -D "$BASE/golden" -m fast -w -s stop
  echo "$SCALE" > "$BASE/golden.scale"
}

# Replace the source with a fresh snapshot of the golden cluster and start it.
fresh_source() {
  pg_ctl -D "$BASE/src" -m fast -w -s stop >/dev/null 2>&1
  sudo btrfs subvolume delete "$BASE/src" >/dev/null 2>&1
  sudo btrfs subvolume sync "$MNT" >/dev/null 2>&1
  # A real copy, not a snapshot, so the source shares no blocks with golden (shared blocks would make
  # every rewrite of the source, including its recycled WAL, cost extra disk and skew the accounting).
  sudo btrfs subvolume create "$BASE/src" >/dev/null && sudo chown "$USER" "$BASE/src" && chmod 700 "$BASE/src" || exit 1
  cp -a --reflink=never "$BASE/golden/." "$BASE/src/" || exit 1
  rm -f "$BASE/src/postmaster.pid"
  pg_ctl -D "$BASE/src" -l "$BASE/logs/src.log" -w -s start || exit 1
  SRC_DB_BYTES=$(q $SRC_PORT bench "SELECT pg_total_relation_size('pgbench_accounts')")
}

# ---------- helpers for the experiments ----------
set_parent_src() { P_PORT=$SRC_PORT P_DB=bench P_DIR=$BASE/src; }

# cheap sanity that the fork is complete: right highest key, right table size (no full scan, which would set hint bits)
complete_check() {
  local mx sz
  mx=$(q "$F_PORT" "$F_DB" "SELECT max(aid) FROM pgbench_accounts") || return 1
  sz=$(q "$F_PORT" "$F_DB" "SELECT pg_total_relation_size('pgbench_accounts')") || return 1
  [ "$mx" = "$EXPECT_ROWS" ] && [ "$sz" -gt $(( SRC_DB_BYTES * 8 / 10 )) ] && [ "$sz" -lt $(( SRC_DB_BYTES * 15 / 10 )) ]
}

report_du() { # method rep experiment suffix
  local t e s
  read -r t e s < <(du_fields "$(fork_path "$1")")
  rec "$1" "$3" "$2" "fork_files_total_$4" "${t:-}" bytes ""
  rec "$1" "$3" "$2" "fork_files_exclusive_$4" "${e:-}" bytes "blocks used by no other file"
  rec "$1" "$3" "$2" "fork_files_shared_$4" "${s:-}" bytes "blocks also referenced elsewhere"
}

# ---------- experiment 1: one fork at a time, from an idle source ----------
rep_exp() { # method rep
  local m=$1 r=$2 t0 t1 d0 d1 d2 l0 l1 l2 rc err=$BASE/logs/err.txt out
  while :; do
    set_parent_src
    log "idle $m rep $r/$R"
    settle; d0=$(disk_mark); l0=$(lsn $SRC_PORT)
    t0=$(now_us)
    fork_cmd "$m" "${m}_r$r" 2>"$err"; rc=$?
    if [ $rc -eq 0 ] && first_answer 1800; then
      t1=$(now_us)
      rec "$m" idle "$r" time_to_answer_ms "$(ms $((t1 - t0)))" ms ""
    else
      rec "$m" idle "$r" failed 1 flag "$(errmsg "$err")"; fork_drop "$m"; return
    fi
    l1=$(lsn "$F_PORT")
    rec "$m" idle "$r" wal_written_at_fork "$(lsn_diff "$F_PORT" "$l0" "$l1")" bytes "WAL position advance from before the fork command to the first answer"
    settle; d1=$(disk_mark)
    rec "$m" idle "$r" extra_disk_at_fork "$((d1 - d0))" bytes "filesystem used delta excluding the source pg_wal pool"
    report_du "$m" "$r" idle at_fork
    if complete_check; then rec "$m" idle "$r" fork_complete 1 flag ""; else rec "$m" idle "$r" fork_complete 0 flag ""; fi
    out=$(verify_fork "${m}_r$r"); rec "$m" idle "$r" independent "$([ "$out" = ok ] && echo 1 || echo 0)" flag "$out"
    if [ "$m" != file_copy ]; then   # file_copy (plain byte copy) is a control: timing and disk only
      pgbench -p "$F_PORT" -n -c 4 -j 4 -T "$W" "$F_DB" > "$BASE/logs/pgb.txt" 2>&1
      rec_tps "$m" idle "$r" "-c4 -j4 -T$W on the fork" "$BASE/logs/pgb.txt"
      l2=$(lsn "$F_PORT")
      rec "$m" idle "$r" wal_written_during_writes "$(lsn_diff "$F_PORT" "$l1" "$l2")" bytes "WAL written by the ${W}s of pgbench"
      settle; d2=$(disk_mark)
      rec "$m" idle "$r" extra_disk_after_writes "$((d2 - d0))" bytes "filesystem used delta excluding the source pg_wal pool, after ${W}s of pgbench writes"
      report_du "$m" "$r" idle after_writes
    fi
    fork_drop "$m"
    return
  done
}

# ---------- experiment 2: series of forks, as a fan (all from the source) and as a chain ----------
series() { # method mode(fan|chain)
  local m=$1 mode=$2 n max cap k t0 t1 d0 d1 free need stop="" start_s names=() err=$BASE/logs/err.txt rc out
  case $m in dump|wal_log|file_copy) max=$COPY_N cap=$COPY_CAP ;; *) max=$CHEAP_N cap=86400 ;; esac
  set_parent_src
  settle; d0=$(disk_mark)
  start_s=$SECONDS
  need=$(( SRC_DB_BYTES * 2 + 3000000000 ))
  for k in $(seq "$max"); do
    if [ "$m" = dump ] || [ "$m" = wal_log ] || [ "$m" = file_copy ]; then
      free=$(fs_free)
      [ "$free" -lt "$need" ] && { stop="disk: ${free} bytes free, below the ${need} needed for another copy"; break; }
    fi
    [ $((SECONDS - start_s)) -gt "$cap" ] && { stop="time cap of ${cap}s reached"; break; }
    n=s_${m}_${mode}_$k
    t0=$(now_us)
    fork_cmd "$m" "$n" 2>"$err"; rc=$?
    if [ $rc -ne 0 ] || ! first_answer 1800; then stop="fork $k failed: $(errmsg "$err")"; fork_drop "$m"; break; fi
    t1=$(now_us)
    rec "$m" "series_$mode" "$k" time_to_answer_ms "$(ms $((t1 - t0)))" ms ""
    names+=("$F_DB|$F_DIR|$F_PORT")
    if [ "$k" = 1 ]; then out=$(verify_fork "$n"); rec "$m" "series_$mode" "$k" independent "$([ "$out" = ok ] && echo 1 || echo 0)" flag "$out"; fi
    if [ "$k" = 1 ] || [ "$k" = 10 ] || [ "$k" = 100 ]; then
      settle; d1=$(disk_mark); rec "$m" "series_$mode" "$k" extra_disk_total "$((d1 - d0))" bytes "filesystem used delta with $k forks existing"
    fi
    [ "$mode" = chain ] && { P_PORT=$F_PORT P_DB=$F_DB P_DIR=$F_DIR; }
    # keep disk files of snapshot forks, stop their servers (4 GB of RAM cannot hold 100 servers); keep the newest chain link running as parent
    if [ "$m" = snap ] || [ "$m" = cpreflink ]; then
      if [ "$mode" = fan ]; then fork_stop_keep; fi
    fi
    if [ "$m" = snap ] && [ "$mode" = chain ] && [ "$k" -gt 1 ]; then
      # the previous link is no longer needed running
      local prev=${names[$((k - 2))]}; pg_ctl -D "$(echo "$prev" | cut -d'|' -f2)" -m fast -w -s stop >/dev/null 2>&1
    fi
  done
  local done_n=${#names[@]}
  [ -z "$stop" ] && stop="all $max planned forks done"
  settle; d1=$(disk_mark)
  rec "$m" "series_$mode" "$done_n" extra_disk_total "$((d1 - d0))" bytes "filesystem used delta with $done_n forks existing (final)"
  rec "$m" "series_$mode" "$done_n" forks_made "$done_n" forks "stopped: $stop"
  log "series $m $mode: $done_n forks; $stop"
  # cleanup, newest first
  local i e
  for (( i=${#names[@]}-1; i>=0; i-- )); do
    IFS='|' read -r F_DB F_DIR F_PORT <<<"${names[$i]}"
    set_parent_src; fork_drop "$m"
  done
}

# ---------- experiment 3: fork while the source is being written to ----------
loaded_rep() { # method rep
  local m=$1 r=$2 t0 t1 rc err=$BASE/logs/err.txt pb out inv
  set_parent_src; settle
  pgbench -p $SRC_PORT -n -P 2 -c 4 -j 4 -T 1800 bench > "$BASE/logs/pgb_load.txt" 2>&1 & pb=$!
  sleep "$LOAD_RAMP"
  t0=$(now_us)
  fork_cmd "$m" "${m}_L$r" 2>"$err"; rc=$?
  t1=$(now_us)
  if [ $rc -eq 0 ] && first_answer 1800; then
    t1=$(now_us)
    rec "$m" loaded "$r" time_to_answer_ms "$(ms $((t1 - t0)))" ms "source running pgbench -c4 during the fork"
    inv=$(invariant); rec "$m" loaded "$r" consistent "$([ "$inv" = ok ] && echo 1 || echo 0)" flag "$inv"
    fork_drop "$m"
  else
    rec "$m" loaded "$r" fork_refused_after_ms "$(ms $((t1 - t0)))" ms "$(errmsg "$err")"
    fork_drop "$m" 2>/dev/null
  fi
  kill -TERM $pb 2>/dev/null; wait $pb 2>/dev/null
  rec "$m" loaded "$r" source_tps_during "$(awk '/^progress:/{s+=$4;n++} END{if(n) printf "%.1f", s/n}' "$BASE/logs/pgb_load.txt")" tps "mean of 2 s samples from load start to end of fork check"
}

# ---------- source write throughput, nothing else running ----------
# Each repetition starts from a fresh snapshot of the golden cluster, the same starting state every fork gets.
baseline() { # rep
  log "baseline source write $1/$R"
  set_parent_src; settle
  pgbench -p $SRC_PORT -n -c 4 -j 4 -T "$W" bench > "$BASE/logs/pgb.txt" 2>&1
  rec_tps source baseline "$1" "-c4 -j4 -T$W on the source" "$BASE/logs/pgb.txt"
  fresh_source      # the writes changed the source: put a pristine one back for the next unit
}

# ---------- host-sleep guard ----------
# When the Mac sleeps, the VM is paused: its monotonic clock stops while wall time goes on. wall - uptime
# is therefore constant while the VM runs and jumps by the length of every pause. A unit of work during
# which it moved is discarded (its rows are cut from the CSV) and run again.
drift() { awk -v w="$EPOCHSECONDS" -v u="$(cut -d' ' -f1 /proc/uptime)" 'BEGIN{printf "%d", w-u}'; }
guarded() { # command args... ; returns after one clean (pause-free) run
  local try lines d0 d1
  for try in $(seq 40); do
    lines=$(wc -l < "$CSV"); d0=$(drift)
    "$@"
    sleep 1; d1=$(drift)
    if [ $((d1 - d0)) -le 2 ] && [ $((d0 - d1)) -le 2 ]; then return 0; fi
    log "host pause of about $((d1 - d0)) s during '$*'; discarding and repeating (try $try)"
    echo "$(date -u +%FT%TZ) pause $((d1 - d0)) s during: $*" >> "$OUTDIR/pauses.txt"
    head -n "$lines" "$CSV" > "$CSV.tmp" && mv "$CSV.tmp" "$CSV"
    pkill -u "$USER" -x pgbench 2>/dev/null; reset_base; fresh_source; set_parent_src
    sleep 60
  done
  return 1
}

# ---------- main ----------
setup_fs
CSV_DIR=$OUTDIR; mkdir -p "$CSV_DIR"
{
  echo "date: $(date -u +%FT%TZ)"; uname -a; lscpu | grep -E 'Model name|^CPU\(s\)'; free -m | sed -n 2p
  postgres --version; pgbench --version; btrfs --version; echo "mount: $(findmnt -no SOURCE,FSTYPE,OPTIONS $MNT)"
  sudo btrfs filesystem usage -b $MNT | sed -n 1,12p
  echo "args: sizes=$SIZES quick=$QUICK long=$LONG reps=$R write_secs=$W"
} > "$OUTDIR/versions.txt" 2>&1

for SIZE in $SIZES; do
  size_params "$SIZE"
  BASE=$MNT/$SIZE; mkdir -p "$BASE"
  CSV=$OUTDIR/raw_$SIZE.csv
  echo "size,method,experiment,rep,metric,value,unit,note" > "$CSV"
  reset_base; make_golden; reset_base
  fresh_source
  rec - setup - db_bytes "$(q $SRC_PORT bench "SELECT pg_database_size('bench')")" bytes "scale $SCALE"
  rec - setup - accounts_rows "$EXPECT_ROWS" rows ""
  # Warm-up, not recorded: one fork by each method that copies, with writes, so that the page cache,
  # the filesystem and the WAL pool are in the same state for the first recorded unit as for the last.
  REAL_CSV=$CSV; CSV=/dev/null; W_REAL=$W; W=10
  for m in dump file_clone snap; do rep_exp "$m" 0; done
  W=$W_REAL; CSV=$REAL_CSV
  fresh_source
  # Interleaved: repetition r runs every unit once, starting one unit further along than repetition r-1,
  # so no method or the source baseline is always measured first.
  UNITS=(baseline dump wal_log file_copy file_clone snap)
  for r in $(seq "$R"); do
    for i in $(seq 0 $(( ${#UNITS[@]} - 1 ))); do
      u=${UNITS[$(( (i + r - 1) % ${#UNITS[@]} ))]}
      if [ "$u" = baseline ]; then guarded baseline "$r"; else guarded rep_exp "$u" "$r"; fi
    done
  done
  for m in dump wal_log file_clone snap; do guarded series "$m" fan; guarded series "$m" chain; done
  for m in wal_log file_clone dump snap cpreflink; do
    for r in $(seq "$R"); do log "loaded $m rep $r/$R"; guarded loaded_rep "$m" "$r"; done
  done
  rec - setup - db_bytes_end "$(q $SRC_PORT bench "SELECT pg_database_size('bench')")" bytes "source size at end of run"
  pg_ctl -D "$BASE/src" -m fast -w -s stop
  reset_base
  if [ "$SIZE" = 10gb ]; then
    rec neon setup - failed 1 flag "not run at 10gb: the Neon stack in the 4 GB VM was only attempted at the smaller sizes"
  else
    bash "$HERE/neon.sh" "$OUTDIR" "$SIZE" "$SCALE" "$R" "$W" "$CHEAP_N"
  fi
done
python3 -I "$HERE/summarize.py" "$OUTDIR" > "$OUTDIR/summary.md"
python3 -I "$HERE/check.py" "$OUTDIR" | tee "$OUTDIR/checks.txt" >&2
CHECK_RC=${PIPESTATUS[0]}
[ -f "$OUTDIR/pauses.txt" ] && log "host pauses were detected and the affected units repeated: see pauses.txt"
log "done (checks exit $CHECK_RC)"
exit $CHECK_RC
