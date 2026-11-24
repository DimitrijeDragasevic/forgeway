# Shared helpers for the guest-side benchmark. Sourced by bench.sh. Runs inside the VM.
export PATH=/usr/lib/postgresql/18/bin:$PATH
MNT=/mnt/data
SOCK=/tmp/mf-pg
SRC_PORT=5440
NEXT_PORT=5441
export PGHOST=$SOCK PGUSER=postgres

now_us() { echo "${EPOCHREALTIME/./}"; }
# microseconds -> milliseconds with 3 decimals
ms() { printf '%d.%03d' $(( $1 / 1000 )) $(( $1 % 1000 )); }
log() { echo "[$(date +%H:%M:%S)] $*" >&2; }

# rec METHOD EXPERIMENT REP METRIC VALUE UNIT [NOTE]   (appends to $CSV; SIZE is global)
rec() {
  local note="${7:-}"; note="${note//,/;}"; note="${note//$'\n'/ }"
  printf '%s,%s,%s,%s,%s,%s,%s,%s\n' "$SIZE" "$1" "$2" "$3" "$4" "$5" "$6" "$note" >> "$CSV"
}

# q PORT DB SQL : run one statement, print tuples only
q() { psql -X -qAt -v ON_ERROR_STOP=1 -p "$1" -d "$2" -c "$3"; }

# Filesystem accounting (btrfs with single/single profiles, so raw bytes == logical bytes).
fs_used() { sudo btrfs filesystem usage -b "$MNT" | awk '$1=="Used:"{print $2; exit}'; }
fs_free() { sudo btrfs filesystem usage -b "$MNT" | awk '$1=="Free"{print $3; exit}'; }
# Filesystem used bytes minus the source's pg_wal directory. pg_wal is a recycled pool whose size drifts with
# checkpoints and would swamp small forks; WAL a fork writes is reported separately as wal_* metrics.
disk_mark() { echo $(( $(fs_used) - $(du -sb "$BASE/src/pg_wal" | cut -f1) )); }
lsn() { q "$1" postgres "SELECT pg_current_wal_lsn()"; }                       # lsn PORT
lsn_diff() { q "$1" postgres "SELECT pg_wal_lsn_diff('$3','$2')"; }            # lsn_diff PORT FROM TO -> bytes
# du_fields PATH -> "total exclusive shared" bytes, from btrfs's own extent-sharing accounting
du_fields() { sudo btrfs filesystem du -s --raw "$1" 2>/dev/null | awk 'NR==2{print $1, $2, $3}'; }
# Flush everything so the filesystem counters are stable before reading them.
settle() { q "$SRC_PORT" postgres "CHECKPOINT" >/dev/null 2>&1; sync; sudo btrfs filesystem sync "$MNT" >/dev/null; sudo btrfs subvolume sync "$MNT" >/dev/null 2>&1; sleep 2; }

# First successful query that reads a row. Identical for every method.
# Fails after $1 seconds, or early when a snapshot-style fork's server has shut down.
first_answer() { # timeout_s
  local deadline=$(( $(now_us) + $1 * 1000000 )) r
  while :; do
    r=$(psql -X -qAt -p "$F_PORT" -d "$F_DB" -c "SELECT aid FROM pgbench_accounts WHERE aid = 1" 2>/dev/null)
    [ "$r" = 1 ] && return 0
    [ -n "${F_LOG:-}" ] && grep -q 'database system is shut down' "$F_LOG" 2>/dev/null && return 1
    [ "$(now_us)" -gt "$deadline" ] && return 1
    sleep 0.005
  done
}

# fork_cmd METHOD NAME : the fork command only (no waiting for the answer).
# Reads the parent from P_PORT P_DB P_DIR (P_DIR only for filesystem methods); sets F_PORT F_DB F_DIR F_LOG.
fork_cmd() {
  local m=$1 n=$2
  F_DB=bench F_DIR= F_LOG= F_PORT=$P_PORT
  case $m in
    dump)
      F_DB=$n
      createdb -p "$P_PORT" "$n" && { pg_dump -p "$P_PORT" -Fc "$P_DB" | pg_restore -p "$P_PORT" -d "$n" --no-owner; } ;;
    wal_log)
      F_DB=$n; q "$P_PORT" postgres "CREATE DATABASE $n TEMPLATE $P_DB STRATEGY WAL_LOG" ;;
    file_clone)
      F_DB=$n; PGOPTIONS="-c file_copy_method=clone" q "$P_PORT" postgres "CREATE DATABASE $n TEMPLATE $P_DB STRATEGY FILE_COPY" ;;
    file_copy)
      F_DB=$n; PGOPTIONS="-c file_copy_method=copy" q "$P_PORT" postgres "CREATE DATABASE $n TEMPLATE $P_DB STRATEGY FILE_COPY" ;;
    snap|cpreflink)
      F_DIR=$BASE/$n F_PORT=$NEXT_PORT F_LOG=$BASE/logs/$n.log; NEXT_PORT=$((NEXT_PORT + 1))
      if [ "$m" = snap ]; then
        sudo btrfs subvolume snapshot "$P_DIR" "$F_DIR" >/dev/null || return 1
      else
        sudo btrfs subvolume create "$F_DIR" >/dev/null && sudo chown "$USER" "$F_DIR" && chmod 700 "$F_DIR" \
          && cp -a --reflink=always "$P_DIR/." "$F_DIR/" || return 1
      fi
      # The copied postmaster.pid names the live source; without removing it the fork refuses to start.
      rm -f "$F_DIR/postmaster.pid"
      pg_ctl -D "$F_DIR" -l "$F_LOG" -o "-p $F_PORT" -W -s start ;;
  esac
}

# fork_path METHOD : directory whose block sharing we account for (the fork's own files)
fork_path() {
  case $1 in
    snap|cpreflink) echo "$F_DIR" ;;
    *) echo "$BASE/src/base/$(q "$P_PORT" postgres "SELECT oid FROM pg_database WHERE datname='$F_DB'")" ;;
  esac
}

fork_drop() { # method
  case $1 in
    snap|cpreflink)
      pg_ctl -D "$F_DIR" -m fast -w -s stop >/dev/null 2>&1
      sudo btrfs subvolume delete "$F_DIR" >/dev/null 2>&1 ;;
    *) q "$P_PORT" postgres "DROP DATABASE IF EXISTS $F_DB WITH (FORCE)" >/dev/null 2>&1 ;;
  esac
}

# stop a snapshot fork's server but keep its files (used by the series)
fork_stop_keep() { pg_ctl -D "$F_DIR" -m fast -w -s stop >/dev/null 2>&1; }

# Fork holds all rows and is independent of its parent (a marker written on each side is invisible on the other).
verify_fork() { # tag ; echo "ok" or the reason
  local t=$1 rows
  rows=$(q "$F_PORT" "$F_DB" "SELECT count(*) FROM pgbench_accounts") || { echo "count_failed"; return 1; }
  [ "$rows" = "$EXPECT_ROWS" ] || { echo "rows=$rows"; return 1; }
  q "$F_PORT" "$F_DB" "INSERT INTO fork_marker VALUES ('fork-$t')" >/dev/null
  q "$P_PORT" "$P_DB" "INSERT INTO fork_marker VALUES ('src-$t')" >/dev/null
  local a b c d
  a=$(q "$P_PORT" "$P_DB" "SELECT count(*) FROM fork_marker WHERE tag='fork-$t'")
  b=$(q "$F_PORT" "$F_DB" "SELECT count(*) FROM fork_marker WHERE tag='src-$t'")
  c=$(q "$F_PORT" "$F_DB" "SELECT count(*) FROM fork_marker WHERE tag='fork-$t'")
  d=$(q "$P_PORT" "$P_DB" "SELECT count(*) FROM fork_marker WHERE tag='src-$t'")
  if [ "$a$b$c$d" = 0011 ]; then echo ok; else echo "isolation=$a$b$c$d"; return 1; fi
}

# TPC-B invariant: the four sums are equal in any consistent state. Echo "ok" or the sums.
invariant() {
  local r a t b h
  r=$(q "$F_PORT" "$F_DB" "SELECT (SELECT coalesce(sum(abalance),0) FROM pgbench_accounts) || ',' || (SELECT coalesce(sum(tbalance),0) FROM pgbench_tellers) || ',' || (SELECT coalesce(sum(bbalance),0) FROM pgbench_branches) || ',' || (SELECT coalesce(sum(delta),0) FROM pgbench_history)") || { echo "query_failed"; return 1; }
  IFS=, read -r a t b h <<<"$r"
  if [ "$a" = "$t" ] && [ "$t" = "$b" ] && [ "$b" = "$h" ]; then echo ok; else echo "sums=$r"; return 1; fi
}

# rec_tps METHOD EXPERIMENT REP NOTE PGBENCH_OUTPUT : record the throughput, or a failure when pgbench printed none
rec_tps() {
  local t; t=$(pgbench_tps "$5")
  if [ -n "$t" ]; then rec "$1" "$2" "$3" write_tps "$t" tps "$4"
  else rec "$1" "$2" "$3" failed 1 flag "pgbench produced no result: $(errmsg "$5")"; fi
}
errmsg() { head -c 200 "$1" | tr '\n' ' '; }
pgbench_tps() { grep -o 'tps = [0-9.]*' "$1" | tail -1 | awk '{print $3}'; }
