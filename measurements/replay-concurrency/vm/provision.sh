#!/usr/bin/env bash
# Runs inside the VM. Installs the tools, configures PostgreSQL and builds
# everything under ~/rc/code/src into ~/rc/bin. Safe to run again.
set -euo pipefail
SRC=~/rc/code/src
BIN=~/rc/bin
mkdir -p "$BIN"

if ! command -v pg_ctlcluster >/dev/null || ! command -v go >/dev/null || ! python3 -c 'import psycopg2' 2>/dev/null; then
  sudo DEBIAN_FRONTEND=noninteractive apt-get update -q
  sudo DEBIAN_FRONTEND=noninteractive apt-get install -yq --no-install-recommends \
    postgresql golang-go python3-psycopg2 gcc libc6-dev ca-certificates file >/dev/null
fi

# PostgreSQL: one database, trust authentication on loopback so that no
# authentication nonce (a random value) enters the database traffic.
PGVER=$(find /etc/postgresql -mindepth 1 -maxdepth 1 -printf '%f\n' | sort -n | tail -1)
HBA=/etc/postgresql/$PGVER/main/pg_hba.conf
if ! sudo grep -q 'replay-concurrency' "$HBA"; then
  sudo sed -i '1i # replay-concurrency: trust on loopback\nhost bench bench 127.0.0.1/32 trust' "$HBA"
  sudo systemctl restart postgresql
fi
# Outputs are read whole, never piped to grep -q (test/pipe-guard.sh says why).
[ "$(sudo -u postgres psql -qtAc "SELECT 1 FROM pg_roles WHERE rolname='bench'")" = 1 ] ||
  sudo -u postgres psql -qc "CREATE ROLE bench LOGIN"
[ "$(sudo -u postgres psql -qtAc "SELECT 1 FROM pg_database WHERE datname='bench'")" = 1 ] ||
  sudo -u postgres psql -qc "CREATE DATABASE bench OWNER bench"
psql -h 127.0.0.1 -U bench bench -qc "
CREATE TABLE IF NOT EXISTS orders (
  seq bigserial PRIMARY KEY, order_id text NOT NULL, customer text NOT NULL, item text NOT NULL,
  qty int NOT NULL, warehouse text NOT NULL, quote_id text NOT NULL, unit_cents int NOT NULL,
  total_cents int NOT NULL, created_at timestamptz NOT NULL, quoted_at timestamptz NOT NULL)"

# Build. The Go module cache is filled from the network the first time.
cd "$SRC/go"
CGO_ENABLED=0 go build -trimpath -o "$BIN/service-go" ./cmd/service
CGO_ENABLED=0 go build -trimpath -o "$BIN/pricing" ./cmd/pricing
CGO_ENABLED=0 go build -trimpath -o "$BIN/boundary" ./cmd/boundary
CGO_ENABLED=0 go build -trimpath -o "$BIN/goffsets" ./cmd/goffsets
gcc -O2 -Wall -fPIC -shared -U_FORTIFY_SOURCE -o "$BIN/libctl.so" "$SRC/ctl/preload.c" -ldl -lpthread
gcc -O2 -Wall -o "$BIN/tracer" "$SRC/ctl/tracer.c"
cp "$SRC/py/service.py" "$BIN/service.py"
[[ $(file "$BIN/service-go") == *'statically linked'* ]] || { echo "service-go is not static" >&2; exit 1; }
# Where the tracer finds the M and its generator state in this build of the
# service (field offsets from its DWARF data; goffsets fails if one is missing).
"$BIN/goffsets" "$BIN/service-go" > "$BIN/service-go.goff"
echo provisioned
