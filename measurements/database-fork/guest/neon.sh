#!/usr/bin/env bash
# Method 5: Neon, run locally from its published arm64 container images (upstream docker-compose setup, in ./neon/).
# Called by bench.sh after the btrfs methods: neon.sh OUTDIR SIZE SCALE R W SERIES_N
# Records its numbers in the same raw_<size>.csv; when Neon cannot run it records one `failed` row with the reason.
set -u -o pipefail
shopt -s extglob
HERE=$(cd "$(dirname "$0")" && pwd)
. "$HERE/lib.sh"
OUTDIR=$1 SIZE=$2 SCALE=$3 R=$4 W=$5 NMAX=$6
CSV=$OUTDIR/raw_$SIZE.csv
EXPECT_ROWS=$((SCALE * 100000))
export PGHOST=127.0.0.1 PGUSER=cloud_admin PGPASSWORD=cloud_admin PGCONNECT_TIMEOUT=5
PROJ=mfneon
ND=$HERE/neon
PS=http://127.0.0.1:9898
export PG_VERSION=17            # Neon's newest compute image here is PostgreSQL 17
export TAG=${NEON_TAG:-latest}

fail() { log "neon: $*"; rec neon setup - failed 1 flag "$*"; cleanup_neon; exit 0; }

cleanup_neon() {
  sudo docker ps -aq --filter "name=mfneon_b_" | xargs -r sudo docker rm -f >/dev/null 2>&1
  (cd "$ND" && sudo docker compose -p $PROJ down -v >/dev/null 2>&1)
  sudo find "$ND/pageserver_config" -mindepth 1 -maxdepth 1 ! -name pageserver.toml ! -name identity.toml -exec rm -rf {} + 2>/dev/null
}

# ---------- docker inside the VM ----------
if ! command -v docker >/dev/null; then
  sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq docker.io docker-compose-v2 >/dev/null 2>&1 \
    || sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq docker.io docker-compose >/dev/null 2>&1 \
    || fail "could not install docker in the VM: $(sudo apt-get install -y docker.io 2>&1 | tail -1)"
fi
sudo systemctl start docker >/dev/null 2>&1
sudo docker compose version >/dev/null 2>&1 || fail "docker compose plugin missing"
cleanup_neon

{ echo "neon images:"; echo "docker: $(sudo docker --version)"; } >> "$OUTDIR/versions.txt"
log "neon: pulling images (tag $TAG)"
(cd "$ND" && sudo -E docker compose -p $PROJ pull --quiet 2>&1 | tail -3) >"$OUTDIR/neon_pull.log" 2>&1
(cd "$ND" && sudo -E docker compose -p $PROJ build --quiet compute1 2>&1 | tail -5) >>"$OUTDIR/neon_pull.log" 2>&1
sudo docker image inspect built-compute >/dev/null 2>&1 || fail "image pull or build failed: $(tail -1 "$OUTDIR/neon_pull.log")"
sudo docker image ls --digests --format '{{.Repository}}:{{.Tag}} {{.Digest}} {{.ID}}' | grep -E "neon|compute" >> "$OUTDIR/versions.txt"
sudo docker image inspect built-compute --format 'compute image architecture: {{.Architecture}}' >> "$OUTDIR/versions.txt"

# ---------- storage side and the main compute ----------
chmod a+rwx "$ND/pageserver_config"   # the pageserver runs as an unprivileged user inside its container
log "neon: starting stack"
(cd "$ND" && sudo -E docker compose -p $PROJ up -d >"$OUTDIR/neon_up.log" 2>&1) || fail "compose up failed: $(tail -1 "$OUTDIR/neon_up.log")"
for i in $(seq 120); do
  pg_isready -h 127.0.0.1 -p 55433 -U cloud_admin >/dev/null 2>&1 && break
  sleep 2
done
pg_isready -h 127.0.0.1 -p 55433 -U cloud_admin >/dev/null 2>&1 || fail "main compute never accepted connections: $(sudo docker logs --tail 3 ${PROJ}-compute1-1 2>&1 | tail -3)"
TENANT=$(curl -s $PS/v1/tenant | jq -r '.[0].id')
MAIN_TL=$(curl -s $PS/v1/tenant/$TENANT/timeline | jq -r '.[0].timeline_id')
[ -n "$TENANT" ] && [ "$MAIN_TL" != null ] || fail "no tenant or timeline in the pageserver"

MP=55433
log "neon: loading pgbench scale $SCALE"
pgbench -h 127.0.0.1 -p $MP -U cloud_admin -i -s "$SCALE" -q postgres >/dev/null 2>&1 || fail "pgbench init on the Neon compute failed"
q $MP postgres "CREATE TABLE fork_marker(tag text)" >/dev/null
q $MP postgres "CHECKPOINT" >/dev/null

lsn_int() { echo $(( 0x${1%/*} << 32 | 0x${1#*/} )); }
# wait until the pageserver has ingested everything the main compute has flushed
wait_ingest() { # timeline
  local want got
  want=$(lsn_int "$(q $MP postgres 'SELECT pg_current_wal_flush_lsn()')")
  for i in $(seq 300); do
    got=$(lsn_int "$(curl -s $PS/v1/tenant/$TENANT/timeline/$1 | jq -r .last_record_lsn)")
    [ "$got" -ge "$want" ] && return 0; sleep 1
  done; return 1
}
storage_bytes() { # bytes held by pageserver + three safekeepers
  local t=0 c n
  for c in safekeeper1 safekeeper2 safekeeper3; do
    n=$(sudo docker exec ${PROJ}-$c-1 du -sb /data 2>/dev/null | awk '{print $1}')
    t=$((t + ${n:-0}))
  done
  # the pageserver directory is a bind mount (it holds the layer files and the remote-storage directory)
  n=$(sudo du -sb "$ND/pageserver_config" 2>/dev/null | awk '{print $1}'); t=$((t + ${n:-0}))
  echo $t
}
root_used() { sync; df --output=used -B1 / | tail -1 | tr -d ' '; }
settle_neon() { q $MP postgres "CHECKPOINT" >/dev/null; wait_ingest $MAIN_TL; sleep 3; }
rec neon setup - db_bytes "$(q $MP postgres "SELECT pg_database_size('postgres')")" bytes "scale $SCALE, PostgreSQL 17 compute"
wait_ingest $MAIN_TL || fail "pageserver did not ingest the loaded data"
curl -s -X PUT "$PS/v1/tenant/$TENANT/timeline/$MAIN_TL/checkpoint?wait_until_uploaded=true" >/dev/null

NEXT_NP=55500
new_id() { openssl rand -hex 16; }
# neon_fork PARENT_TL PARENT_PORT NAME : branch the timeline and start a compute on it. Sets F_TL F_PORT F_DB.
neon_fork() {
  local parent=$1 pport=$2 n=$3 lsn
  F_TL=$(new_id); F_PORT=$NEXT_NP; NEXT_NP=$((NEXT_NP + 1)); F_DB=postgres; F_LOG=
  lsn=$(q "$pport" postgres 'SELECT pg_current_wal_flush_lsn()') || return 1
  curl -sf -X POST -H 'Content-Type: application/json' \
    -d "{\"new_timeline_id\":\"$F_TL\",\"ancestor_timeline_id\":\"$parent\",\"ancestor_start_lsn\":\"$lsn\",\"pg_version\":17}" \
    "$PS/v1/tenant/$TENANT/timeline/" >/dev/null || return 1
  sudo docker run -d --name "mfneon_b_$n" --network ${PROJ}_default -e PG_VERSION=17 -e TENANT_ID=$TENANT -e TIMELINE_ID=$F_TL \
    -v "$ND/compute_wrapper/var/db/postgres/configs/:/var/db/postgres/configs/" -v "$ND/compute_wrapper/shell/:/shell/" \
    -p $F_PORT:55433 --entrypoint /shell/compute.sh built-compute >/dev/null
}
neon_drop() { # name timeline
  sudo docker rm -f "mfneon_b_$1" >/dev/null 2>&1
  curl -s -X DELETE "$PS/v1/tenant/$TENANT/timeline/$2" >/dev/null
}
neon_verify() { # tag parent_port ; independence of branch and parent
  local t=$1 a b c d rows
  rows=$(q "$F_PORT" postgres "SELECT max(aid) FROM pgbench_accounts") || { echo "query_failed"; return 1; }
  [ "$rows" = "$EXPECT_ROWS" ] || { echo "max_aid=$rows"; return 1; }
  q "$F_PORT" postgres "INSERT INTO fork_marker VALUES ('fork-$t')" >/dev/null
  q "$2" postgres "INSERT INTO fork_marker VALUES ('src-$t')" >/dev/null
  a=$(q "$2" postgres "SELECT count(*) FROM fork_marker WHERE tag='fork-$t'")
  b=$(q "$F_PORT" postgres "SELECT count(*) FROM fork_marker WHERE tag='src-$t'")
  c=$(q "$F_PORT" postgres "SELECT count(*) FROM fork_marker WHERE tag='fork-$t'")
  d=$(q "$2" postgres "SELECT count(*) FROM fork_marker WHERE tag='src-$t'")
  [ "$a$b$c$d" = 0011 ] && echo ok || { echo "isolation=$a$b$c$d"; return 1; }
}

# ---------- one branch at a time ----------
neon_rep() { local r=$1 t0 t1 s0 s1 s2 f0 f1 f2 out
  log "neon idle rep $r/$R"
  settle_neon; s0=$(storage_bytes); f0=$(root_used)
  t0=$(now_us)
  if neon_fork $MAIN_TL $MP "r$r" && first_answer 300; then
    t1=$(now_us)
    rec neon idle "$r" time_to_answer_ms "$(ms $((t1 - t0)))" ms "branch API call + compute container start + first query"
  else
    rec neon idle "$r" failed 1 flag "branch or compute start failed: $(sudo docker logs --tail 2 mfneon_b_r$r 2>&1 | tr '\n' ' ' | head -c 200)"
    neon_drop "r$r" "$F_TL"; return
  fi
  sleep 3; s1=$(storage_bytes); f1=$(root_used)
  rec neon idle "$r" extra_disk_at_fork "$((s1 - s0))" bytes "du of the pageserver directory and the three safekeepers; root filesystem delta $((f1 - f0))"
  out=$(neon_verify "r$r" $MP); rec neon idle "$r" independent "$([ "$out" = ok ] && echo 1 || echo 0)" flag "$out"
  rec neon idle "$r" fork_complete "$([ "$out" = ok ] && echo 1 || echo 0)" flag ""
  pgbench -h 127.0.0.1 -p "$F_PORT" -U cloud_admin -n -c 4 -j 4 -T "$W" postgres > "$OUTDIR/neon_pgb.txt" 2>&1
  rec neon idle "$r" write_tps "$(pgbench_tps "$OUTDIR/neon_pgb.txt")" tps "-c4 -j4 -T$W on the branch"
  curl -s -X PUT "$PS/v1/tenant/$TENANT/timeline/$F_TL/checkpoint?wait_until_uploaded=true" >/dev/null
  sleep 3; s2=$(storage_bytes); f2=$(root_used)
  rec neon idle "$r" extra_disk_after_writes "$((s2 - s0))" bytes "du of the pageserver directory and the three safekeepers after a forced layer flush; root filesystem delta $((f2 - f0))"
  neon_drop "r$r" "$F_TL"
}

# Host-sleep guard, same idea as in bench.sh: a pause moves (wall clock - uptime); discard and repeat the unit.
drift() { awk -v w="$EPOCHSECONDS" -v u="$(cut -d' ' -f1 /proc/uptime)" 'BEGIN{printf "%d", w-u}'; }
guarded() {
  local try lines d0 d1
  for try in $(seq 40); do
    lines=$(wc -l < "$CSV"); d0=$(drift)
    "$@"; sleep 1; d1=$(drift)
    if [ $((d1 - d0)) -le 2 ] && [ $((d0 - d1)) -le 2 ]; then return 0; fi
    echo "$(date -u +%FT%TZ) pause $((d1 - d0)) s during: neon $*" >> "$OUTDIR/pauses.txt"
    head -n "$lines" "$CSV" > "$CSV.tmp" && mv "$CSV.tmp" "$CSV"
    sudo docker ps -aq --filter "name=mfneon_b_" | xargs -r sudo docker rm -f >/dev/null 2>&1
    sleep 60
  done
  return 1
}
for r in $(seq "$R"); do guarded neon_rep "$r"; done

# ---------- series: fan and chain ----------
neon_series() { # mode
  local mode=$1 k t0 t1 parent=$MAIN_TL pport=$MP tls=() names=() stop="" start=$SECONDS s0
  settle_neon; s0=$(storage_bytes)
  for k in $(seq "$NMAX"); do
    [ $((SECONDS - start)) -gt 900 ] && { stop="time cap of 900s reached"; break; }
    t0=$(now_us)
    if ! { neon_fork "$parent" "$pport" "s${mode}_$k" && first_answer 300; }; then stop="fork $k failed"; neon_drop "s${mode}_$k" "$F_TL"; break; fi
    t1=$(now_us)
    rec neon "series_$mode" "$k" time_to_answer_ms "$(ms $((t1 - t0)))" ms ""
    tls+=("$F_TL"); names+=("s${mode}_$k")
    [ "$k" = 1 ] && { out=$(neon_verify "s$mode" "$pport"); rec neon "series_$mode" 1 independent "$([ "$out" = ok ] && echo 1 || echo 0)" flag "$out"; }
    if [ "$k" = 1 ] || [ "$k" = 10 ] || [ "$k" = 100 ]; then sleep 2; rec neon "series_$mode" "$k" extra_disk_total "$(( $(storage_bytes) - s0 ))" bytes "du with $k branches existing"; fi
    if [ "$mode" = chain ]; then
      # branch the next link from this one; the previous link's compute is no longer needed
      [ "$k" -gt 1 ] && sudo docker rm -f "mfneon_b_schain_$((k - 1))" >/dev/null 2>&1
      parent=$F_TL; pport=$F_PORT
    else
      sudo docker rm -f "mfneon_b_s${mode}_$k" >/dev/null 2>&1    # keep the branch, stop its compute
    fi
  done
  local n=${#tls[@]}
  [ -z "$stop" ] && stop="all $NMAX planned branches done"
  rec neon "series_$mode" "$n" extra_disk_total "$(( $(storage_bytes) - s0 ))" bytes "du with $n branches existing (final)"
  rec neon "series_$mode" "$n" forks_made "$n" forks "stopped: $stop"
  local i
  for (( i=n-1; i>=0; i-- )); do neon_drop "${names[$i]}" "${tls[$i]}"; done
}
guarded neon_series fan
guarded neon_series chain

# ---------- baseline: the Neon main compute's own write throughput ----------
for r in $(seq "$R"); do
  pgbench -h 127.0.0.1 -p $MP -U cloud_admin -n -c 4 -j 4 -T "$W" postgres > "$OUTDIR/neon_pgb.txt" 2>&1
  rec neon_source baseline "$r" write_tps "$(pgbench_tps "$OUTDIR/neon_pgb.txt")" tps "-c4 -j4 -T$W on the Neon main timeline"
done
cleanup_neon
log "neon: done"
