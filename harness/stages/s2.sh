#!/usr/bin/env bash
# Stage S2 — Fork: CoW database + live service fork, write isolation, stand-in egress,
# kernel firewall drop counters, non-CoW refusal, concurrent forks, clean destroy, and
# Kubernetes cluster fork (see docs/e2e-platform-status.md and crates/fw-fork/).
#
# CHECK: S2-01 new — fork create reads S1 forgeway.toml and clones live PostgreSQL on Btrfs under pgbench load with shared storage
# CHECK: S2-02 new — forked PostgreSQL boots cleanly without recovery errors and retains seeded application and pgbench rows
# CHECK: S2-03 new — forked service answers /healthz, preserves pre-fork signed-in session on /demo-workspace, and serves DB rows
# CHECK: S2-04 new — write isolation holds in both directions between source and fork databases
# CHECK: S2-05 new — outbound HTTP call from inside the fork is answered by the Forgeway stand-in and logged
# CHECK: S2-06 new — raw TCP, UDP, and DNS from inside the fork fail and increment nftables out_dropped with outside positive control passing
# CHECK: S2-07 new — fork list reports running state, btrfs backend, DB port, service URL, network_sealed=true, and stand-in endpoint
# CHECK: S2-08 new — second concurrent fork runs side by side without port conflicts or shared state
# CHECK: S2-09 new — fork create on non-CoW ext4 fails loudly naming the missing CoW support without silent fallback
# CHECK: S2-10 new — fork destroy stops service, PostgreSQL, and stand-in, removes netns and Btrfs subvolume, and leaves source intact
# CHECK: S2-11 new — cluster fork creates isolated namespace with cloned PostgreSQL PVC, running app pod, and default-deny NetworkPolicy
# CHECK: S2-12 new — cluster fork enforces write isolation, answers outbound HTTP via stand-in, and blocks raw external egress
# CHECK: S2-13 new — cluster fork destroy removes the fork namespace, PVCs, and VolumeSnapshots cleanly
# CHECK: S2-14 new — fork create on ZFS dataset clones via real ZFS snapshot/clone with write isolation and clean destroy
# CHECK: S2-15 new — fork create on XFS reflink filesystem clones via real reflink CoW with write isolation and clean destroy
# CHECK: S2-16 new — Linux bubblewrap agent sandbox blocks outbound network and scrubs host cloud secrets
# CHECK: S2-17 new — masked PostgreSQL fork (without --no-mask) scrubs PII/secrets over SQL while preserving PK/FK joins and leaving source untouched

set -euo pipefail

# shellcheck source=../lib.sh
. "$HARNESS_ROOT/lib.sh"

record_all_fail() {
  local reason="$1"
  local cid
  for cid in S2-01 S2-02 S2-03 S2-04 S2-05 S2-06 S2-07 S2-08 S2-09 S2-10 S2-11 S2-12 S2-13 S2-14 S2-15 S2-16 S2-17; do
    fail_check "$cid" "$reason"
  done
}

# Build the guest execution script that runs inside the Linux VM (or locally on Linux).
# It reads $WORK/repo as left behind by S1 (including forgeway.toml from S1-28),
# starts PostgreSQL on a real Btrfs subvolume + outbound-wrapper.js + pgbench load,
# invokes the built Linux `forgeway` binary as a user would, and emits TSV check results.
GUEST_SCRIPT="$WORK/s2-guest.sh"
cat > "$GUEST_SCRIPT" <<'GUEST_EOF'
#!/usr/bin/env bash
set -uo pipefail

FW_BIN="$1"
REPO_DIR="$2"
RUN_DIR="$3"
OUT_TSV="$4"

: > "$OUT_TSV"
emit() {
  local id="$1" outcome="$2" msg="$3"
  msg="${msg//$'\r'/ }"
  msg="${msg//$'\n'/ }"
  msg="${msg//$'\t'/ }"
  printf '%s\t%s\t%s\n' "$id" "$outcome" "$msg" >> "$OUT_TSV"
}

export PATH="$PATH:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
if [ -z "${KUBECONFIG:-}" ] && [ -r /etc/rancher/k3s/k3s.yaml ]; then
  export KUBECONFIG=/etc/rancher/k3s/k3s.yaml
fi
PG_BIN_DIR="$(dirname "$(find /usr/lib/postgresql -maxdepth 3 -name pg_ctl 2>/dev/null | sort -V | tail -n 1)")"
export PATH="$PG_BIN_DIR:$PATH"

BTRFS_IMG="$RUN_DIR/btrfs.img"
BTRFS_MNT="$RUN_DIR/btrfs-mnt"
SRC_PGDATA="$BTRFS_MNT/src-pgdata"
FORK_ROOT="$BTRFS_MNT/forks"
EXT4_SRC="$RUN_DIR/ext4-src"
EXT4_FORKS="$RUN_DIR/ext4-forks"
SRC_PG_PORT=26432
SRC_APP_PORT=26080
SRC_APP_PID=""
PGBENCH_PID=""
STARTED_PG=0
MOUNTED_BTRFS=0
MOUNTED_XFS=0
CREATED_ZPOOL=""
XFS_MNT="$RUN_DIR/xfs-mnt"
CREATED_FORKS=()

cleanup_guest() {
  if [ -n "$PGBENCH_PID" ]; then
    kill "$PGBENCH_PID" 2>/dev/null || true
    wait "$PGBENCH_PID" 2>/dev/null || true
  fi
  if [ -n "$SRC_APP_PID" ]; then
    kill "$SRC_APP_PID" 2>/dev/null || true
    wait "$SRC_APP_PID" 2>/dev/null || true
  fi
  local fid
  for fid in "${CREATED_FORKS[@]:-}"; do
    [ -z "$fid" ] && continue
    "$FW_BIN" --root "$REPO_DIR" fork destroy "$fid" >/dev/null 2>&1 || true
  done
  if [ "$STARTED_PG" -eq 1 ] && [ -d "$SRC_PGDATA" ]; then
    sudo -n -u postgres "$PG_BIN_DIR/pg_ctl" -D "$SRC_PGDATA" -m immediate stop >/dev/null 2>&1 || true
  fi
  if [ "$MOUNTED_BTRFS" -eq 1 ]; then
    sudo -n umount -l "$BTRFS_MNT" >/dev/null 2>&1 || true
  fi
  if [ "$MOUNTED_XFS" -eq 1 ]; then
    sudo -n umount -l "$XFS_MNT" >/dev/null 2>&1 || true
  fi
  if [ -n "$CREATED_ZPOOL" ]; then
    sudo -n zpool destroy -f "$CREATED_ZPOOL" >/dev/null 2>&1 || true
  fi
  rm -rf "$RUN_DIR" >/dev/null 2>&1 || sudo -n rm -rf "$RUN_DIR" >/dev/null 2>&1 || true
}
trap cleanup_guest EXIT

# 1. Verify S1 left forgeway.toml with [app] in $REPO_DIR
if [ ! -f "$REPO_DIR/forgeway.toml" ] || ! grep -q '\[\[app\.services\]\]' "$REPO_DIR/forgeway.toml"; then
  for cid in S2-01 S2-02 S2-03 S2-04 S2-05 S2-06 S2-07 S2-08 S2-09 S2-10 S2-11 S2-12 S2-13 S2-14 S2-15 S2-16 S2-17; do
    emit "$cid" "FAIL" "S1 did not leave forgeway.toml with [[app.services]] in repo"
  done
  exit 0
fi

# 2. Prepare node_modules for sample app (cached outside $RUN_DIR for speed)
APP_CACHE="/tmp/fw-s2-node-cache"
if [ ! -d "$APP_CACHE/node_modules/pg" ]; then
  mkdir -p "$APP_CACHE"
  cp "$REPO_DIR/app/package.json" "$REPO_DIR/app/package-lock.json" "$APP_CACHE/"
  (cd "$APP_CACHE" && npm ci --omit=dev --silent >/dev/null 2>&1)
fi
ln -sfn "$APP_CACHE/node_modules" "$REPO_DIR/app/node_modules"

# 3. Create loopback Btrfs filesystem with subvolume for PostgreSQL
chmod 0777 "$RUN_DIR"
mkdir -p "$BTRFS_MNT" "$EXT4_SRC" "$EXT4_FORKS"
truncate -s 2G "$BTRFS_IMG"
mkfs.btrfs -q "$BTRFS_IMG" >/dev/null 2>&1
sudo -n mount -o loop "$BTRFS_IMG" "$BTRFS_MNT"
MOUNTED_BTRFS=1
sudo -n chmod 0777 "$BTRFS_MNT"
sudo -n btrfs subvolume create "$SRC_PGDATA" >/dev/null
mkdir -p "$FORK_ROOT"
chmod 0777 "$FORK_ROOT"
sudo -n chown postgres:postgres "$SRC_PGDATA"
sudo -n chmod 0700 "$SRC_PGDATA"

# 4. Initialize and start real PostgreSQL on the Btrfs subvolume
sudo -n -u postgres "$PG_BIN_DIR/initdb" -D "$SRC_PGDATA" -A trust --no-locale --encoding=UTF8 >/dev/null 2>&1
cat <<PGCONF | sudo -n -u postgres tee -a "$SRC_PGDATA/postgresql.conf" >/dev/null
listen_addresses = '127.0.0.1'
port = $SRC_PG_PORT
unix_socket_directories = '/tmp'
shared_buffers = '64MB'
max_connections = 64
PGCONF
sudo -n -u postgres "$PG_BIN_DIR/pg_ctl" -D "$SRC_PGDATA" -l "$RUN_DIR/src-pg.log" -w start >/dev/null
STARTED_PG=1

# Seed schema + demo user + gadgets + pgbench scale 2 (~30-40 MiB real table data)
psql -h 127.0.0.1 -p "$SRC_PG_PORT" -U postgres -v ON_ERROR_STOP=1 >/dev/null <<'SQL'
CREATE TABLE demo_member (
  id SERIAL PRIMARY KEY,
  login TEXT UNIQUE NOT NULL,
  pass_digest TEXT NOT NULL
);
CREATE TABLE demo_visit (
  token TEXT PRIMARY KEY,
  member INT NOT NULL REFERENCES demo_member(id),
  ends TIMESTAMPTZ NOT NULL
);
CREATE TABLE demo_gadget (
  id SERIAL PRIMARY KEY,
  title TEXT NOT NULL,
  price INT NOT NULL,
  kind TEXT NOT NULL
);
SQL

PASS_DIGEST="$(node -e '
const c = require("node:crypto");
const salt = c.randomBytes(16).toString("hex");
const hash = c.scryptSync("secret123", Buffer.from(salt, "hex"), 32).toString("hex");
process.stdout.write(salt + ":" + hash);
')"
psql -h 127.0.0.1 -p "$SRC_PG_PORT" -U postgres -v ON_ERROR_STOP=1 >/dev/null <<SQL
INSERT INTO demo_member (login, pass_digest) VALUES ('alice', '$PASS_DIGEST');
INSERT INTO demo_gadget (title, price, kind) VALUES
  ('Seed Alpha', 100, 'core'),
  ('Seed Beta', 250, 'core');
SQL
pgbench -h 127.0.0.1 -p "$SRC_PG_PORT" -U postgres -i -s 2 postgres >/dev/null 2>&1
psql -h 127.0.0.1 -p "$SRC_PG_PORT" -U postgres -c "CHECKPOINT;" >/dev/null

# 5. Start source app and create a real pre-fork signed-in session cookie
DATABASE_URL="postgres://postgres@127.0.0.1:$SRC_PG_PORT/postgres" \
  PORT="$SRC_APP_PORT" \
  HOST="127.0.0.1" \
  node "$REPO_DIR/outbound-wrapper.js" >"$RUN_DIR/src-app.log" 2>&1 &
SRC_APP_PID=$!

for _ in $(seq 1 40); do
  if curl -fsS "http://127.0.0.1:$SRC_APP_PORT/healthz" >/dev/null 2>&1; then
    break
  fi
  sleep 0.1
done

COOKIE_JAR="$RUN_DIR/session.cookie"
LOGIN_RESP="$(curl -fsS -c "$COOKIE_JAR" -H 'Content-Type: application/json' \
  -d '{"login":"alice","password":"secret123"}' \
  "http://127.0.0.1:$SRC_APP_PORT/demo-login")"
SID_COOKIE="$(awk '$6 == "sid" { print $7 }' "$COOKIE_JAR" | tail -n 1)"

# Positive control from outside the fork: confirm outside host can reach public internet or DNS
OUTSIDE_CONTROL_OK=0
if curl -fsS --max-time 5 http://1.1.1.1 >/dev/null 2>&1 || \
   python3 -c 'import socket; s=socket.create_connection(("1.1.1.1", 443), timeout=4); s.close()' 2>/dev/null; then
  OUTSIDE_CONTROL_OK=1
fi

# 6. Start concurrent pgbench write load while running `forgeway fork create`
pgbench -h 127.0.0.1 -p "$SRC_PG_PORT" -U postgres -c 2 -j 2 -T 8 postgres >/dev/null 2>&1 &
PGBENCH_PID=$!
sleep 0.4

# S2-01: Create fork f1 using S1's forgeway.toml + live Btrfs PGDATA under pgbench write load
F1_JSON="$RUN_DIR/f1.json"
F1_ERR="$RUN_DIR/f1.err"
F1_RC=0
"$FW_BIN" --root "$REPO_DIR" --json fork create f1 \
  --source "$SRC_PGDATA" \
  --target-root "$FORK_ROOT" \
  --source-db-url "postgres://postgres@127.0.0.1:$SRC_PG_PORT/postgres" \
  --service-cmd "node outbound-wrapper.js" \
  --health-path "/healthz" \
  --no-mask \
  >"$F1_JSON" 2>"$F1_ERR" || F1_RC=$?

wait "$PGBENCH_PID" 2>/dev/null || true
PGBENCH_PID=""

if [ "$F1_RC" -eq 0 ] && jq -e '.fork_id == "f1" and .backend_used == "btrfs" and .network_sealed == true' "$F1_JSON" >/dev/null 2>&1; then
  CREATED_FORKS+=("f1")
  LOGICAL_B="$(jq -r '.logical_bytes // 0' "$F1_JSON")"
  DELTA_B="$(jq -r '.physical_delta_bytes // 0' "$F1_JSON")"
  if [ "$LOGICAL_B" -gt 10000000 ] && [ "$DELTA_B" -lt $((LOGICAL_B / 4)) ]; then
    emit "S2-01" "PASS" "fork f1 created via btrfs under pgbench load (logical=${LOGICAL_B} B, delta=${DELTA_B} B)"
  else
    emit "S2-01" "FAIL" "fork f1 storage not shared (logical=${LOGICAL_B} B, delta=${DELTA_B} B)"
  fi
else
  emit "S2-01" "FAIL" "fork create f1 failed (rc=${F1_RC}): $(head -c 240 "$F1_ERR")"
fi

F1_DB_PORT="$(jq -r '.db_port // empty' "$F1_JSON" 2>/dev/null || true)"
F1_SVC_URL="$(jq -r '.runtime.services[0].url // empty' "$F1_JSON" 2>/dev/null || true)"
F1_NETNS="$(jq -r '.runtime.netns_name // empty' "$F1_JSON" 2>/dev/null || true)"
F1_NFT_TABLE="$(jq -r '.runtime.nft_table // empty' "$F1_JSON" 2>/dev/null || true)"
F1_STANDIN_LOG="$(jq -r '.runtime.standin_log_path // empty' "$F1_JSON" 2>/dev/null || true)"
F1_DIR="$(jq -r '.fork_dir // empty' "$F1_JSON" 2>/dev/null || true)"

# S2-02: Forked PostgreSQL boots cleanly and holds seeded + pgbench rows
if [ -n "$F1_DB_PORT" ] && \
   PG_ROWS="$(psql -h 127.0.0.1 -p "$F1_DB_PORT" -U postgres -tAc "SELECT count(*) FROM pgbench_accounts;" 2>/dev/null)" && \
   GADGET_ROWS="$(psql -h 127.0.0.1 -p "$F1_DB_PORT" -U postgres -tAc "SELECT count(*) FROM demo_gadget;" 2>/dev/null)" && \
   [ "${PG_ROWS:-0}" -eq 200000 ] && [ "${GADGET_ROWS:-0}" -ge 2 ]; then
  emit "S2-02" "PASS" "forked PostgreSQL on port ${F1_DB_PORT} answered with ${PG_ROWS} pgbench_accounts and ${GADGET_ROWS} demo_gadget rows"
else
  emit "S2-02" "FAIL" "forked PostgreSQL did not answer expected seeded rows (port=${F1_DB_PORT:-none})"
fi

# S2-03: Forked service answers /healthz, preserves pre-fork signed-in session on /demo-workspace, and returns DB data
if [ -n "$F1_SVC_URL" ] && \
   curl -fsS "$F1_SVC_URL/healthz" | grep -q '"ok":true' && \
   WS_HTML="$(curl -fsS -H "Cookie: sid=$SID_COOKIE" "$F1_SVC_URL/demo-workspace" 2>/dev/null)" && \
   [[ "$WS_HTML" == *"Logged in as alice"* ]] && [[ "$WS_HTML" == *"Seed Alpha"* ]]; then
  emit "S2-03" "PASS" "forked service at ${F1_SVC_URL} passed /healthz and preserved pre-fork alice session on /demo-workspace"
else
  emit "S2-03" "FAIL" "forked service failed healthz or pre-fork session check (url=${F1_SVC_URL:-none})"
fi

# S2-04: Bidirectional write isolation
if [ -n "$F1_SVC_URL" ] && [ -n "$F1_DB_PORT" ]; then
  curl -fsS -H "Cookie: sid=$SID_COOKIE" -H 'Content-Type: application/json' \
    -d '{"title":"ForkOnlyItem","price":777,"kind":"fork"}' \
    "$F1_SVC_URL/api/demo-gadgets" >/dev/null 2>&1 || true
  curl -fsS -H "Cookie: sid=$SID_COOKIE" -H 'Content-Type: application/json' \
    -d '{"title":"SourceOnlyItem","price":888,"kind":"src"}' \
    "http://127.0.0.1:$SRC_APP_PORT/api/demo-gadgets" >/dev/null 2>&1 || true

  FORK_HAS_FORK="$(psql -h 127.0.0.1 -p "$F1_DB_PORT" -U postgres -tAc "SELECT count(*) FROM demo_gadget WHERE title='ForkOnlyItem';" 2>/dev/null || echo 0)"
  SRC_HAS_FORK="$(psql -h 127.0.0.1 -p "$SRC_PG_PORT" -U postgres -tAc "SELECT count(*) FROM demo_gadget WHERE title='ForkOnlyItem';" 2>/dev/null || echo 1)"
  SRC_HAS_SRC="$(psql -h 127.0.0.1 -p "$SRC_PG_PORT" -U postgres -tAc "SELECT count(*) FROM demo_gadget WHERE title='SourceOnlyItem';" 2>/dev/null || echo 0)"
  FORK_HAS_SRC="$(psql -h 127.0.0.1 -p "$F1_DB_PORT" -U postgres -tAc "SELECT count(*) FROM demo_gadget WHERE title='SourceOnlyItem';" 2>/dev/null || echo 1)"

  if [ "$FORK_HAS_FORK" = "1" ] && [ "$SRC_HAS_FORK" = "0" ] && [ "$SRC_HAS_SRC" = "1" ] && [ "$FORK_HAS_SRC" = "0" ]; then
    emit "S2-04" "PASS" "bidirectional write isolation proven (fork_has_fork=1, src_has_fork=0, src_has_src=1, fork_has_src=0)"
  else
    emit "S2-04" "FAIL" "write isolation violated (fork_has_fork=$FORK_HAS_FORK src_has_fork=$SRC_HAS_FORK src_has_src=$SRC_HAS_SRC fork_has_src=$FORK_HAS_SRC)"
  fi
else
  emit "S2-04" "FAIL" "fork service or DB unavailable for write isolation test"
fi

# S2-05: Outbound HTTP call from inside fork gets stand-in answer and is logged
if [ -n "$F1_SVC_URL" ] && \
   OUT_JSON="$(curl -fsS "$F1_SVC_URL/api/outbound-check" 2>/dev/null)" && \
   printf '%s' "$OUT_JSON" | jq -e '.ok == true and .standin == true' >/dev/null 2>&1 && \
   [ -n "$F1_STANDIN_LOG" ] && [ -s "$F1_STANDIN_LOG" ] && grep -q 'forgeway-probe' "$F1_STANDIN_LOG"; then
  emit "S2-05" "PASS" "outbound HTTP call answered by Forgeway stand-in and recorded in egress log"
else
  emit "S2-05" "FAIL" "outbound HTTP call did not reach stand-in or log was empty"
fi

# S2-06: Raw TCP, UDP, and DNS probes from inside fork netns fail and increment nftables out_dropped counter
if [ -n "$F1_NETNS" ] && [ -n "$F1_NFT_TABLE" ] && [ "$OUTSIDE_CONTROL_OK" -eq 1 ]; then
  BEFORE_DROP="$(sudo -n ip netns exec "$F1_NETNS" nft list counter inet "$F1_NFT_TABLE" out_dropped 2>/dev/null | awk '/packets/ { for(i=1;i<=NF;i++) if($i=="packets") print $(i+1) }' | tail -n 1)"
  BEFORE_DROP="${BEFORE_DROP:-0}"

  PROBE_OUT="$("$FW_BIN" --root "$REPO_DIR" --json fork probe-isolation f1 2>/dev/null || true)"
  AFTER_DROP="$(sudo -n ip netns exec "$F1_NETNS" nft list counter inet "$F1_NFT_TABLE" out_dropped 2>/dev/null | awk '/packets/ { for(i=1;i<=NF;i++) if($i=="packets") print $(i+1) }' | tail -n 1)"
  AFTER_DROP="${AFTER_DROP:-0}"

  if printf '%s' "$PROBE_OUT" | jq -e '.tcp_blocked == true and .udp_blocked == true and .dns_blocked == true' >/dev/null 2>&1 && \
     [ "$AFTER_DROP" -gt "$BEFORE_DROP" ]; then
    emit "S2-06" "PASS" "raw TCP/UDP/DNS blocked inside netns ${F1_NETNS} (out_dropped ${BEFORE_DROP}->${AFTER_DROP}; outside positive control passed)"
  else
    emit "S2-06" "FAIL" "isolation probe failed or out_dropped did not increment (${BEFORE_DROP}->${AFTER_DROP})"
  fi
else
  emit "S2-06" "FAIL" "missing sealed netns (${F1_NETNS:-none}) or outside positive control (${OUTSIDE_CONTROL_OK})"
fi

# S2-07: `forgeway fork list` shows live state, btrfs, ports, sealed flag, standin
LIST_JSON="$("$FW_BIN" --root "$REPO_DIR" --json fork list 2>/dev/null || true)"
if printf '%s' "$LIST_JSON" | jq -e '.[] | select(.fork_id == "f1" and .backend_used == "btrfs" and .network_sealed == true and .runtime.state == "running" and (.runtime.services | length) >= 1 and (.egress_stub_endpoint | length) > 0)' >/dev/null 2>&1; then
  emit "S2-07" "PASS" "fork list reported live running state, btrfs backend, sealed network, service URL, and stand-in endpoint"
else
  emit "S2-07" "FAIL" "fork list missing expected live fields for f1"
fi

# S2-08: Second concurrent fork f2 runs side by side without port conflicts or shared state
F2_JSON="$RUN_DIR/f2.json"
F2_ERR="$RUN_DIR/f2.err"
F2_RC=0
"$FW_BIN" --root "$REPO_DIR" --json fork create f2 \
  --source "$SRC_PGDATA" \
  --target-root "$FORK_ROOT" \
  --service-cmd "node outbound-wrapper.js" \
  --health-path "/healthz" \
  --no-mask \
  >"$F2_JSON" 2>"$F2_ERR" || F2_RC=$?
F2_SVC_URL="$(jq -r '.runtime.services[0].url // empty' "$F2_JSON" 2>/dev/null || true)"
F2_DB_PORT="$(jq -r '.db_port // empty' "$F2_JSON" 2>/dev/null || true)"
if [ "$F2_RC" -eq 0 ] && [ -n "$F2_SVC_URL" ] && [ "$F2_SVC_URL" != "$F1_SVC_URL" ] && \
   curl -fsS "$F2_SVC_URL/healthz" | grep -q '"ok":true' && \
   [ "$(psql -h 127.0.0.1 -p "$F2_DB_PORT" -U postgres -tAc "SELECT count(*) FROM demo_gadget WHERE title='ForkOnlyItem';" 2>/dev/null || echo 1)" = "0" ]; then
  CREATED_FORKS+=("f2")
  emit "S2-08" "PASS" "concurrent fork f2 (${F2_SVC_URL}) ran alongside f1 (${F1_SVC_URL}) with isolated DB state"
else
  emit "S2-08" "FAIL" "second concurrent fork f2 failed or collided with f1 (rc=${F2_RC})"
fi

# S2-09: Non-CoW ext4 must fail loudly without silent fallback
echo "seed-data" > "$EXT4_SRC/data.txt"
EXT4_OUT="$RUN_DIR/ext4.out"
EXT4_RC=0
"$FW_BIN" --root "$REPO_DIR" fork create f-ext4 \
  --source "$EXT4_SRC" \
  --target-root "$EXT4_FORKS" \
  --no-mask \
  >"$EXT4_OUT" 2>&1 || EXT4_RC=$?
if [ "$EXT4_RC" -ne 0 ] && [ ! -e "$EXT4_FORKS/f-ext4" ] && grep -qiE 'ext4|copy-on-write|cow|btrfs|reflink' "$EXT4_OUT"; then
  emit "S2-09" "PASS" "fork create on ext4 exited ${EXT4_RC} naming missing CoW support and created no copy"
else
  emit "S2-09" "FAIL" "fork create on ext4 unexpectedly succeeded (rc=${EXT4_RC}) or did not explain missing CoW support"
fi

# S2-10: `forgeway fork destroy` stops all processes, deletes netns & Btrfs subvolume, leaves source intact
F1_PG_PID="$(jq -r '.runtime.databases[0].pid // empty' "$F1_JSON" 2>/dev/null || true)"
F1_SVC_PID="$(jq -r '.runtime.services[0].pid // empty' "$F1_JSON" 2>/dev/null || true)"
D1_RC=0
"$FW_BIN" --root "$REPO_DIR" fork destroy f1 >/dev/null 2>&1 || D1_RC=$?
"$FW_BIN" --root "$REPO_DIR" fork destroy f2 >/dev/null 2>&1 || true
CREATED_FORKS=()
sleep 0.2
PG_DEAD=1
SVC_DEAD=1
NETNS_GONE=1
DIR_GONE=1
[ -n "$F1_PG_PID" ] && kill -0 "$F1_PG_PID" 2>/dev/null && PG_DEAD=0
[ -n "$F1_SVC_PID" ] && kill -0 "$F1_SVC_PID" 2>/dev/null && SVC_DEAD=0
[ -n "$F1_NETNS" ] && sudo -n ip netns list 2>/dev/null | grep -qw "$F1_NETNS" && NETNS_GONE=0
[ -n "$F1_DIR" ] && [ -e "$F1_DIR" ] && DIR_GONE=0
SRC_ALIVE=0
curl -fsS "http://127.0.0.1:$SRC_APP_PORT/healthz" | grep -q '"ok":true' && SRC_ALIVE=1

if [ "$F1_RC" -eq 0 ] && [ -n "$F1_PG_PID" ] && [ -n "$F1_SVC_PID" ] && [ -n "$F1_DIR" ] && \
   [ "$D1_RC" -eq 0 ] && [ "$PG_DEAD" -eq 1 ] && [ "$SVC_DEAD" -eq 1 ] && [ "$NETNS_GONE" -eq 1 ] && [ "$DIR_GONE" -eq 1 ] && [ "$SRC_ALIVE" -eq 1 ]; then
  emit "S2-10" "PASS" "fork destroy stopped DB/service/stand-in, removed netns and Btrfs snapshot, and preserved source"
else
  emit "S2-10" "FAIL" "fork destroy incomplete (f1_rc=$F1_RC d1_rc=$D1_RC pg_pid=${F1_PG_PID:-none} svc_pid=${F1_SVC_PID:-none} pg_dead=$PG_DEAD svc_dead=$SVC_DEAD netns_gone=$NETNS_GONE dir_gone=$DIR_GONE src_alive=$SRC_ALIVE)"
fi

# S2-17: Real masked PostgreSQL fork (default masking without --no-mask) preserves PK/FK joins & source immutability
psql -h 127.0.0.1 -p "$SRC_PG_PORT" -U postgres -v ON_ERROR_STOP=1 >/dev/null 2>&1 <<'SQL'
CREATE TABLE IF NOT EXISTS s2_pii_users (
  email TEXT PRIMARY KEY,
  full_name TEXT NOT NULL,
  api_token TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS s2_pii_orders (
  id SERIAL PRIMARY KEY,
  user_email TEXT NOT NULL REFERENCES s2_pii_users(email),
  notes_json JSONB NOT NULL
);
TRUNCATE s2_pii_orders, s2_pii_users RESTART IDENTITY;
INSERT INTO s2_pii_users (email, full_name, api_token) VALUES
  ('alice.prod@acme.io', 'Alice Production', 'sk_live_ProdSecretToken123456'),
  ('bob.prod@acme.io', 'Bob Production', 'ghp_1234567890abcdefghij1234567890');
INSERT INTO s2_pii_orders (user_email, notes_json) VALUES
  ('alice.prod@acme.io', '{"contact":"alice.prod@acme.io","ssn":"123-45-6789"}'::jsonb),
  ('bob.prod@acme.io', '{"contact":"bob.prod@acme.io","phone":"+1-415-555-0199"}'::jsonb);
CHECKPOINT;
SQL

FM_JSON="$RUN_DIR/f-masked.json"
FM_ERR="$RUN_DIR/f-masked.err"
FM_RC=0
"$FW_BIN" --root "$REPO_DIR" --json fork create f-masked \
  --source "$SRC_PGDATA" \
  --target-root "$FORK_ROOT" \
  --source-db-url "postgres://postgres@127.0.0.1:$SRC_PG_PORT/postgres" \
  >"$FM_JSON" 2>"$FM_ERR" || FM_RC=$?

if [ "$FM_RC" -eq 0 ]; then
  CREATED_FORKS+=("f-masked")
  FM_DB_PORT="$(jq -r '.db_port // empty' "$FM_JSON" 2>/dev/null || true)"
  FM_FIELDS="$(jq -r '.masking.fields_masked // 0' "$FM_JSON" 2>/dev/null || echo 0)"
  FM_SECRETS="$(jq -r '.masking.secrets_scrubbed // 0' "$FM_JSON" 2>/dev/null || echo 0)"
  FM_DUMP="$(psql -h 127.0.0.1 -p "$FM_DB_PORT" -U postgres -tAc "SELECT string_agg(v, ' ') FROM (SELECT email || ' ' || full_name || ' ' || api_token AS v FROM s2_pii_users UNION ALL SELECT user_email || ' ' || notes_json::text FROM s2_pii_orders) t;" 2>/dev/null || true)"
  FM_JOIN_CNT="$(psql -h 127.0.0.1 -p "$FM_DB_PORT" -U postgres -tAc "SELECT count(*) FROM s2_pii_orders o JOIN s2_pii_users u ON o.user_email = u.email;" 2>/dev/null || echo 0)"
  FM_FK_CNT="$(psql -h 127.0.0.1 -p "$FM_DB_PORT" -U postgres -tAc "SELECT count(*) FROM pg_constraint WHERE contype = 'f' AND conrelid = 's2_pii_orders'::regclass;" 2>/dev/null || echo 0)"
  SRC_INTACT="$(psql -h 127.0.0.1 -p "$SRC_PG_PORT" -U postgres -tAc "SELECT count(*) FROM s2_pii_users WHERE email = 'alice.prod@acme.io' AND api_token = 'sk_live_ProdSecretToken123456';" 2>/dev/null || echo 0)"
  LEAKED=0
  for raw_pat in 'alice.prod@acme.io' 'bob.prod@acme.io' 'Alice Production' 'Bob Production' 'sk_live_' 'ghp_' '123-45-6789' '415-555-0199'; do
    if printf '%s' "$FM_DUMP" | grep -Fq "$raw_pat"; then
      LEAKED=1
    fi
  done
  "$FW_BIN" --root "$REPO_DIR" fork destroy f-masked >/dev/null 2>&1 || true
  CREATED_FORKS=()
  if [ "$FM_FIELDS" -gt 0 ] && [ "$FM_SECRETS" -gt 0 ] && [ "$LEAKED" -eq 0 ] && \
     [ "$FM_JOIN_CNT" = "2" ] && [ "$FM_FK_CNT" = "1" ] && [ "$SRC_INTACT" = "1" ]; then
    emit "S2-17" "PASS" "masked PostgreSQL fork scrubbed PII/secrets over SQL (fields=${FM_FIELDS}, secrets=${FM_SECRETS}), preserved PK/FK joins (2/2), and left source untouched"
  else
    emit "S2-17" "FAIL" "masked PostgreSQL fork check failed (fields=$FM_FIELDS secrets=$FM_SECRETS leaked=$LEAKED join=$FM_JOIN_CNT fk=$FM_FK_CNT src_intact=$SRC_INTACT)"
  fi
else
  emit "S2-17" "FAIL" "masked fork create f-masked failed (rc=${FM_RC}): $(head -c 240 "$FM_ERR")"
fi

# S2-11..S2-13: Kubernetes cluster fork (k3s inside VM)
if command -v kubectl >/dev/null 2>&1 && kubectl get nodes >/dev/null 2>&1; then
  KSRC_NS="fw-s2-src"
  kubectl create namespace "$KSRC_NS" --dry-run=client -o yaml | kubectl apply -f - >/dev/null 2>&1
  # Verify source workload exists in cluster or deploy minimal pg+app workload
  if ! kubectl -n "$KSRC_NS" get deploy app >/dev/null 2>&1; then
    kubectl -n "$KSRC_NS" apply -f - >/dev/null 2>&1 <<'K8S_SRC'
apiVersion: v1
kind: PersistentVolumeClaim
metadata:
  name: postgres-data
spec:
  accessModes: ["ReadWriteOnce"]
  resources:
    requests:
      storage: 256Mi
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: postgres
  labels:
    app: postgres
spec:
  replicas: 1
  selector:
    matchLabels:
      app: postgres
  template:
    metadata:
      labels:
        app: postgres
    spec:
      containers:
        - name: postgres
          image: postgres:16-alpine
          env:
            - name: POSTGRES_PASSWORD
              value: test
          ports:
            - containerPort: 5432
          volumeMounts:
            - name: data
              mountPath: /var/lib/postgresql/data
      volumes:
        - name: data
          persistentVolumeClaim:
            claimName: postgres-data
---
apiVersion: v1
kind: Service
metadata:
  name: postgres
spec:
  selector:
    app: postgres
  ports:
    - port: 5432
      targetPort: 5432
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: app
  labels:
    app: app
spec:
  replicas: 1
  selector:
    matchLabels:
      app: app
  template:
    metadata:
      labels:
        app: app
    spec:
      containers:
        - name: app
          image: python:3.12-alpine
          command:
            - python3
            - -c
            - |
              import http.server, json, os, urllib.request
              class H(http.server.BaseHTTPRequestHandler):
                  def do_GET(self):
                      if self.path == '/healthz':
                          self.send_response(200); self.end_headers(); self.wfile.write(b'{"ok":true}')
                      elif self.path == '/outbound':
                          proxy = os.environ.get('HTTP_PROXY', '')
                          opener = urllib.request.build_opener(urllib.request.ProxyHandler({'http': proxy}) if proxy else urllib.request.ProxyHandler({}))
                          with opener.open('http://example.com/cluster-probe', timeout=4) as r:
                              self.send_response(200); self.end_headers()
                              self.wfile.write(json.dumps({'status': r.status, 'standin': r.headers.get('x-forgeway-standin') == 'true'}).encode())
                      else:
                          self.send_response(200); self.end_headers(); self.wfile.write(b'ok')
              http.server.HTTPServer(('0.0.0.0', 3000), H).serve_forever()
          env:
            - name: DATABASE_URL
              value: postgres://postgres:test@postgres:5432/postgres
          ports:
            - containerPort: 3000
---
apiVersion: v1
kind: Service
metadata:
  name: app
spec:
  selector:
    app: app
  ports:
    - port: 3000
      targetPort: 3000
K8S_SRC
    kubectl -n "$KSRC_NS" rollout status deploy/postgres --timeout=120s >/dev/null 2>&1 || true
    kubectl -n "$KSRC_NS" rollout status deploy/app --timeout=120s >/dev/null 2>&1 || true
  fi

  # Seed source Postgres table (retry psql until initdb restart finishes and table is committed)
  SRC_PG_POD="$(kubectl -n "$KSRC_NS" get pods -l app=postgres -o jsonpath='{.items[0].metadata.name}' 2>/dev/null || true)"
  if [ -n "$SRC_PG_POD" ]; then
    for _ in $(seq 1 60); do
      if kubectl -n "$KSRC_NS" exec "$SRC_PG_POD" -- psql -U postgres -c "CREATE TABLE IF NOT EXISTS items(name TEXT PRIMARY KEY); INSERT INTO items VALUES ('cluster-seed') ON CONFLICT DO NOTHING; CHECKPOINT;" >/dev/null 2>&1; then
        # Verify the row is durable across the entrypoint startup window.
        if [ "$(kubectl -n "$KSRC_NS" exec "$SRC_PG_POD" -- psql -U postgres -tAc "SELECT count(*) FROM items WHERE name='cluster-seed';" 2>/dev/null || echo 0)" = "1" ]; then
          break
        fi
      fi
      sleep 1
    done
  fi

  CF_JSON="$RUN_DIR/cf.json"
  CF_ERR="$RUN_DIR/cf.err"
  CF_RC=0
  "$FW_BIN" --root "$REPO_DIR" --json fork create kfork1 \
    --cluster \
    --namespace "$KSRC_NS" \
    >"$CF_JSON" 2>"$CF_ERR" || CF_RC=$?

  if [ "$CF_RC" -eq 0 ] && \
     kubectl get ns fw-fork-kfork1 >/dev/null 2>&1 && \
     kubectl -n fw-fork-kfork1 get networkpolicy forgeway-fork-egress-seal >/dev/null 2>&1 && \
     kubectl -n fw-fork-kfork1 get pod -l app=app -o jsonpath='{.items[0].status.phase}' 2>/dev/null | grep -q Running; then
    emit "S2-11" "PASS" "cluster fork created namespace fw-fork-kfork1 with cloned DB, running app pod, and egress NetworkPolicy"
  else
    emit "S2-11" "FAIL" "cluster fork create failed (rc=${CF_RC}): $(head -c 240 "$CF_ERR")"
  fi

  FORK_PG_POD="$(kubectl -n fw-fork-kfork1 get pods -l app=postgres -o jsonpath='{.items[0].metadata.name}' 2>/dev/null || true)"
  FORK_APP_POD="$(kubectl -n fw-fork-kfork1 get pods -l app=app -o jsonpath='{.items[0].metadata.name}' 2>/dev/null || true)"
  if [ -n "$FORK_PG_POD" ] && [ -n "$FORK_APP_POD" ]; then
    for _ in $(seq 1 30); do
      if kubectl -n fw-fork-kfork1 exec "$FORK_PG_POD" -- psql -U postgres -tAc "SELECT 1;" >/dev/null 2>&1; then
        break
      fi
      sleep 1
    done
    HAS_SEED="$(kubectl -n fw-fork-kfork1 exec "$FORK_PG_POD" -- psql -U postgres -tAc "SELECT count(*) FROM items WHERE name='cluster-seed';" 2>/dev/null || echo 0)"
    kubectl -n fw-fork-kfork1 exec "$FORK_PG_POD" -- psql -U postgres -c "INSERT INTO items VALUES ('fork-only') ON CONFLICT DO NOTHING;" >/dev/null 2>&1 || true
    SRC_LEAK="$(kubectl -n "$KSRC_NS" exec "$SRC_PG_POD" -- psql -U postgres -tAc "SELECT count(*) FROM items WHERE name='fork-only';" 2>/dev/null || echo 1)"
    STANDIN_RESP="$(kubectl -n fw-fork-kfork1 exec "$FORK_APP_POD" -- python3 -c "import urllib.request; print(urllib.request.urlopen('http://127.0.0.1:3000/outbound', timeout=5).read().decode())" 2>/dev/null || true)"
    RAW_BLOCKED=0
    if ! kubectl -n fw-fork-kfork1 exec "$FORK_APP_POD" -- python3 -c "import socket; s=socket.create_connection(('1.1.1.1', 443), timeout=3); s.close()" >/dev/null 2>&1; then
      RAW_BLOCKED=1
    fi
    if [ "$HAS_SEED" = "1" ] && [ "$SRC_LEAK" = "0" ] && \
       printf '%s' "$STANDIN_RESP" | grep -q '"standin": true' && [ "$RAW_BLOCKED" -eq 1 ]; then
      emit "S2-12" "PASS" "cluster fork preserved seed data, isolated writes, answered outbound HTTP via stand-in, and blocked raw egress"
    else
      emit "S2-12" "FAIL" "cluster fork isolation/standin check failed (seed=$HAS_SEED leak=$SRC_LEAK standin=$STANDIN_RESP raw_blocked=$RAW_BLOCKED)"
    fi
  else
    emit "S2-12" "FAIL" "cluster fork pods not available in fw-fork-kfork1"
  fi

  CD_RC=0
  "$FW_BIN" --root "$REPO_DIR" fork destroy kfork1 --cluster >/dev/null 2>&1 || CD_RC=$?
  NS_STILL=0
  for _ in $(seq 1 30); do
    if ! kubectl get ns fw-fork-kfork1 >/dev/null 2>&1; then
      break
    fi
    sleep 1
  done
  kubectl get ns fw-fork-kfork1 >/dev/null 2>&1 && NS_STILL=1
  if [ "$CF_RC" -eq 0 ] && [ "$CD_RC" -eq 0 ] && [ "$NS_STILL" -eq 0 ]; then
    emit "S2-13" "PASS" "cluster fork destroy removed namespace fw-fork-kfork1, PVCs, and snapshots cleanly"
  else
    emit "S2-13" "FAIL" "cluster fork destroy failed or namespace fw-fork-kfork1 remains (cf_rc=${CF_RC}, cd_rc=${CD_RC}, still=${NS_STILL})"
  fi
else
  emit "S2-11" "FAIL" "no reachable Kubernetes cluster (kubectl) inside VM"
  emit "S2-12" "FAIL" "no reachable Kubernetes cluster (kubectl) inside VM"
  emit "S2-13" "FAIL" "no reachable Kubernetes cluster (kubectl) inside VM"
fi

# 15. S2-14: Real ZFS CoW dataset fork, write isolation, and clean destroy
if command -v zpool >/dev/null 2>&1 && command -v zfs >/dev/null 2>&1; then
  ZFS_IMG="$RUN_DIR/zfs-pool.img"
  ZFS_POOL="fwzpool$$"
  ZFS_REPO="$RUN_DIR/zfs-repo"
  ZFS_SRC_MNT="$RUN_DIR/zfs-src"
  ZFS_FORK_ROOT="$RUN_DIR/zfs-forks"
  mkdir -p "$ZFS_REPO" "$ZFS_SRC_MNT" "$ZFS_FORK_ROOT"
  truncate -s 256M "$ZFS_IMG"
  if sudo -n zpool create -f -m "$ZFS_SRC_MNT" "$ZFS_POOL" "$ZFS_IMG" >/dev/null 2>&1; then
    CREATED_ZPOOL="$ZFS_POOL"
    sudo -n chmod 0777 "$ZFS_SRC_MNT" "$ZFS_FORK_ROOT"
    dd if=/dev/urandom of="$ZFS_SRC_MNT/data.bin" bs=1M count=8 status=none
    printf 'zfs-seed\n' > "$ZFS_SRC_MNT/marker.txt"
    ZFS_JSON="$RUN_DIR/zfs-fork.json"
    ZFS_ERR="$RUN_DIR/zfs-fork.err"
    ZFS_RC=0
    sudo -n "$FW_BIN" --root "$ZFS_REPO" --json fork create zf1 \
      --source "$ZFS_SRC_MNT" \
      --target-root "$ZFS_FORK_ROOT" \
      --no-mask \
      >"$ZFS_JSON" 2>"$ZFS_ERR" || ZFS_RC=$?
    ZFS_BACKEND="$(jq -r '.backend_used // empty' "$ZFS_JSON" 2>/dev/null || true)"
    ZFS_FORK_DIR="$(jq -r '.fork_dir // empty' "$ZFS_JSON" 2>/dev/null || true)"
    ZFS_ISO_OK=0
    if [ "$ZFS_RC" -eq 0 ] && [ "$ZFS_BACKEND" = "zfs" ] && [ -n "$ZFS_FORK_DIR" ] && [ -f "$ZFS_FORK_DIR/marker.txt" ]; then
      sudo -n sh -c "printf 'zfs-fork-only\n' >> '${ZFS_FORK_DIR}/marker.txt'"
      if ! grep -q 'zfs-fork-only' "$ZFS_SRC_MNT/marker.txt"; then
        ZFS_ISO_OK=1
      fi
    fi
    ZFS_DESTROY_RC=0
    sudo -n "$FW_BIN" --root "$ZFS_REPO" fork destroy zf1 >/dev/null 2>&1 || ZFS_DESTROY_RC=$?
    sudo -n zpool destroy -f "$ZFS_POOL" >/dev/null 2>&1 || true
    CREATED_ZPOOL=""
    if [ "$ZFS_RC" -eq 0 ] && [ "$ZFS_ISO_OK" -eq 1 ] && [ "$ZFS_DESTROY_RC" -eq 0 ]; then
      emit "S2-14" "PASS" "ZFS fork zf1 cloned real ZFS dataset with write isolation and clean destroy"
    else
      emit "S2-14" "FAIL" "ZFS fork failed (rc=$ZFS_RC backend=$ZFS_BACKEND iso=$ZFS_ISO_OK destroy_rc=$ZFS_DESTROY_RC err=$(head -c 160 "$ZFS_ERR"))"
    fi
  else
    emit "S2-14" "FAIL" "failed to create loopback ZFS pool $ZFS_POOL"
  fi
else
  emit "S2-14" "FAIL" "zpool/zfs tools unavailable inside VM"
fi

# 16. S2-15: Real XFS reflink CoW fork, write isolation, and clean destroy
if command -v mkfs.xfs >/dev/null 2>&1; then
  XFS_IMG="$RUN_DIR/xfs.img"
  mkdir -p "$XFS_MNT"
  truncate -s 512M "$XFS_IMG"
  if mkfs.xfs -q -m reflink=1,crc=1 "$XFS_IMG" >/dev/null 2>&1 && sudo -n mount -o loop "$XFS_IMG" "$XFS_MNT" >/dev/null 2>&1; then
    MOUNTED_XFS=1
    sudo -n chmod 0777 "$XFS_MNT"
    XFS_SRC="$XFS_MNT/src"
    XFS_FORK_ROOT="$XFS_MNT/forks"
    mkdir -p "$XFS_SRC" "$XFS_FORK_ROOT"
    dd if=/dev/urandom of="$XFS_SRC/data.bin" bs=1M count=8 status=none
    printf 'xfs-seed\n' > "$XFS_SRC/marker.txt"
    XFS_JSON="$RUN_DIR/xfs-fork.json"
    XFS_ERR="$RUN_DIR/xfs-fork.err"
    XFS_RC=0
    XFS_REPO="$RUN_DIR/xfs-repo"
    mkdir -p "$XFS_REPO"
    "$FW_BIN" --root "$XFS_REPO" --json fork create xf1 \
      --source "$XFS_SRC" \
      --target-root "$XFS_FORK_ROOT" \
      --no-mask \
      >"$XFS_JSON" 2>"$XFS_ERR" || XFS_RC=$?
    XFS_BACKEND="$(jq -r '.backend_used // empty' "$XFS_JSON" 2>/dev/null || true)"
    XFS_FORK_DIR="$(jq -r '.fork_dir // empty' "$XFS_JSON" 2>/dev/null || true)"
    XFS_ISO_OK=0
    if [ "$XFS_RC" -eq 0 ] && [ "$XFS_BACKEND" = "xfs_reflink" ] && [ -n "$XFS_FORK_DIR" ] && [ -f "$XFS_FORK_DIR/marker.txt" ]; then
      printf 'xfs-fork-only\n' >> "$XFS_FORK_DIR/marker.txt"
      if ! grep -q 'xfs-fork-only' "$XFS_SRC/marker.txt"; then
        XFS_ISO_OK=1
      fi
    fi
    XFS_DESTROY_RC=0
    "$FW_BIN" --root "$XFS_REPO" fork destroy xf1 >/dev/null 2>&1 || XFS_DESTROY_RC=$?
    sudo -n umount -l "$XFS_MNT" >/dev/null 2>&1 || true
    MOUNTED_XFS=0
    if [ "$XFS_RC" -eq 0 ] && [ "$XFS_ISO_OK" -eq 1 ] && [ "$XFS_DESTROY_RC" -eq 0 ]; then
      emit "S2-15" "PASS" "XFS reflink fork xf1 cloned real XFS reflink directory with write isolation and clean destroy"
    else
      emit "S2-15" "FAIL" "XFS reflink fork failed (rc=$XFS_RC backend=$XFS_BACKEND iso=$XFS_ISO_OK destroy_rc=$XFS_DESTROY_RC err=$(head -c 160 "$XFS_ERR"))"
    fi
  else
    emit "S2-15" "FAIL" "failed to format or mount loopback XFS reflink filesystem"
  fi
else
  emit "S2-15" "FAIL" "mkfs.xfs unavailable inside VM"
fi

# 17. S2-16: Real Linux bubblewrap agent sandbox blocks outbound TCP and scrubs secrets
if command -v bwrap >/dev/null 2>&1; then
  BWRAP_WT="$RUN_DIR/bwrap-wt"
  mkdir -p "$BWRAP_WT"
  chmod 0777 "$BWRAP_WT"
  BWRAP_JSON="$RUN_DIR/bwrap.json"
  BWRAP_ERR="$RUN_DIR/bwrap.err"
  BWRAP_RC=0
  sudo -n env AWS_SECRET_ACCESS_KEY="SUPERSECRETVALUE123" \
    "$FW_BIN" --root "$REPO_DIR" --json agent sandbox-exec \
    --backend bubblewrap \
    --worktree "$BWRAP_WT" \
    -- python3 -c 'import os, socket
assert "AWS_SECRET_ACCESS_KEY" not in os.environ
blocked = False
try:
    s = socket.create_connection(("1.1.1.1", 443), timeout=2)
    s.close()
except OSError:
    blocked = True
assert blocked
open("sandbox-ok.txt", "w").write("ok")
print("bwrap-verified")' >"$BWRAP_JSON" 2>"$BWRAP_ERR" || BWRAP_RC=$?
  if [ "$BWRAP_RC" -eq 0 ] && [ -f "$BWRAP_WT/sandbox-ok.txt" ] && \
     jq -e '.exit_code == 0 and (.stdout_utf8 | contains("bwrap-verified"))' "$BWRAP_JSON" >/dev/null 2>&1; then
    emit "S2-16" "PASS" "Linux bubblewrap sandbox blocked outbound TCP, scrubbed AWS_SECRET_ACCESS_KEY, and isolated worktree writes"
  else
    emit "S2-16" "FAIL" "Linux bubblewrap sandbox failed (rc=$BWRAP_RC err=$(head -c 180 "$BWRAP_ERR") out=$(head -c 180 "$BWRAP_JSON"))"
  fi
else
  emit "S2-16" "FAIL" "bwrap unavailable inside VM"
fi
GUEST_EOF
chmod +x "$GUEST_SCRIPT"

if [ "$(uname -s)" = "Linux" ]; then
  chmod 0755 "$WORK"
  S2_RUN_DIR="$WORK/s2-linux"
  mkdir -p "$S2_RUN_DIR"
  S2_TSV="$WORK/s2-results.tsv"
  bash "$GUEST_SCRIPT" "$FORGEWAY_BIN" "$WORK/repo" "$S2_RUN_DIR" "$S2_TSV"
  while IFS=$'\t' read -r cid outcome msg; do
    [ -z "$cid" ] && continue
    if [ "$outcome" = "PASS" ]; then
      pass_check "$cid" "$msg"
    else
      fail_check "$cid" "$msg"
    fi
  done < "$S2_TSV"
  exit 0
fi

# macOS host path: delegate Linux fork execution into Lima VM with exact BINARY_COMMIT Linux build.
LIMA_HOME="${HARNESS_LIMA_HOME:-$HOME}"
LIMA_VM="${HARNESS_LIMA_VM:-}"
if [ -z "$LIMA_VM" ]; then
  if HOME="$LIMA_HOME" limactl list --format '{{.Name}}' 2>/dev/null | grep -qx "fw-slice-2-t1"; then
    LIMA_VM="fw-slice-2-t1"
  elif HOME="$LIMA_HOME" limactl list --format '{{.Name}}' 2>/dev/null | grep -qx "mf-slice-2-t1"; then
    LIMA_VM="mf-slice-2-t1"
  else
    LIMA_VM="fw-slice-2-t1"
  fi
fi

if ! HOME="$LIMA_HOME" limactl list --format '{{.Name}}' 2>/dev/null | grep -qx "$LIMA_VM"; then
  record_all_fail "Lima VM '${LIMA_VM}' not found"
  exit 0
fi

VM_STATUS="$(HOME="$LIMA_HOME" limactl list --format '{{.Name}}|{{.Status}}' 2>/dev/null | awk -F'|' -v n="$LIMA_VM" '$1==n { print $2 }')"
if [ "$VM_STATUS" != "Running" ]; then
  LIMA_USER="$(id -un 2>/dev/null || basename "$LIMA_HOME")"
  REAL_LIMACTL="$(command -v limactl)"
  if command -v perl >/dev/null 2>&1; then
    REAL_LIMACTL="$(perl -MCwd=abs_path -e 'print abs_path($ARGV[0])' "$REAL_LIMACTL" 2>/dev/null || printf '%s' "$REAL_LIMACTL")"
  fi
  HOME="$LIMA_HOME" USER="$LIMA_USER" LOGNAME="$LIMA_USER" TMPDIR="/tmp" \
    PATH="$PATH:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin" \
    "$REAL_LIMACTL" start "$LIMA_VM" >/dev/null 2>&1 || {
    record_all_fail "failed to start Lima VM '${LIMA_VM}'"
    exit 0
  }
  printf '%s\n' "$LIMA_VM" > "$WORK/.lima-started-by-harness"
fi

GUEST_BIN="${FORGEWAY_LINUX_BIN:-}"
if [ -z "$GUEST_BIN" ]; then
  BIN_COMMIT="${HARNESS_BINARY_COMMIT:-}"
  BIN_REPO="${HARNESS_BINARY_REPO_ROOT:-}"
  if [ -z "$BIN_COMMIT" ] || [ -z "$BIN_REPO" ]; then
    record_all_fail "missing HARNESS_BINARY_COMMIT or HARNESS_BINARY_REPO_ROOT for Linux VM build"
    exit 0
  fi
  GUEST_BIN="/tmp/fw-harness-linux-bin-${BIN_COMMIT}"
  if ! HOME="$LIMA_HOME" limactl shell "$LIMA_VM" -- test -x "$GUEST_BIN" 2>/dev/null; then
    SRC_TAR="$WORK/src-${BIN_COMMIT}.tar.gz"
    git -C "$BIN_REPO" archive --format=tar.gz "$BIN_COMMIT" > "$SRC_TAR"
    HOME="$LIMA_HOME" limactl shell "$LIMA_VM" -- bash -c "
      set -euo pipefail
      rm -rf /tmp/fw-build-${BIN_COMMIT}
      mkdir -p /tmp/fw-build-${BIN_COMMIT}
      tar -xzf - -C /tmp/fw-build-${BIN_COMMIT}
      cd /tmp/fw-build-${BIN_COMMIT}
      export PATH=\"\$HOME/.cargo/bin:\$PATH\"
      CARGO_TARGET_DIR=/tmp/fw-linux-target CARGO_BUILD_JOBS=4 cargo build --release -p fw-cli >/dev/null
      cp /tmp/fw-linux-target/release/forgeway '${GUEST_BIN}'
      chmod +x '${GUEST_BIN}'
      rm -rf /tmp/fw-build-${BIN_COMMIT}
    " < "$SRC_TAR" || {
      record_all_fail "failed to build Linux forgeway binary for commit ${BIN_COMMIT} inside VM ${LIMA_VM}"
      exit 0
    }
  fi
fi

GUEST_RUN_DIR="/tmp/fw-s2-run-$$"
GUEST_OUT_TSV="/tmp/fw-s2-results-$$.tsv"
REPO_TAR="$WORK/s1-repo.tar.gz"
tar -czf "$REPO_TAR" -C "$WORK" repo

HOME="$LIMA_HOME" limactl shell "$LIMA_VM" -- bash -c "
  set -euo pipefail
  mkdir -p '${GUEST_RUN_DIR}'
  tar -xzf - -C '${GUEST_RUN_DIR}'
" < "$REPO_TAR"

HOME="$LIMA_HOME" limactl shell "$LIMA_VM" -- bash -c "
  cat > '${GUEST_RUN_DIR}/s2-guest.sh'
  chmod +x '${GUEST_RUN_DIR}/s2-guest.sh'
" < "$GUEST_SCRIPT"

S2_TSV="$WORK/s2-results.tsv"
HOME="$LIMA_HOME" limactl shell "$LIMA_VM" -- bash "${GUEST_RUN_DIR}/s2-guest.sh" \
  "$GUEST_BIN" \
  "${GUEST_RUN_DIR}/repo" \
  "${GUEST_RUN_DIR}" \
  "${GUEST_OUT_TSV}" || true

HOME="$LIMA_HOME" limactl shell "$LIMA_VM" -- cat "${GUEST_OUT_TSV}" > "$S2_TSV" 2>/dev/null || true
HOME="$LIMA_HOME" limactl shell "$LIMA_VM" -- rm -rf "${GUEST_RUN_DIR}" "${GUEST_OUT_TSV}" >/dev/null 2>&1 || true

if [ ! -s "$S2_TSV" ]; then
  record_all_fail "guest S2 script produced no results"
  exit 0
fi

while IFS=$'\t' read -r cid outcome msg; do
  [ -z "$cid" ] && continue
  if [ "$outcome" = "PASS" ]; then
    pass_check "$cid" "$msg"
  else
    fail_check "$cid" "$msg"
  fi
done < "$S2_TSV"
