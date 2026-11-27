#!/usr/bin/env bash
# Runs inside the VM. Installs the tools, configures PostgreSQL and builds
# everything under ~/rr/src into ~/rr/bin. Safe to run again.
set -euo pipefail
SRC=~/rr/src
BIN=~/rr/bin
mkdir -p "$BIN"

if ! command -v pg_ctlcluster >/dev/null || ! command -v go >/dev/null || ! python3 -c 'import psycopg2' 2>/dev/null; then
  sudo DEBIAN_FRONTEND=noninteractive apt-get update -q
  sudo DEBIAN_FRONTEND=noninteractive apt-get install -yq --no-install-recommends \
    postgresql golang-go python3-psycopg2 gcc libc6-dev curl ca-certificates file >/dev/null
fi

# rr: from the distribution if it is packaged for arm64 here, recorded otherwise.
if ! command -v rr >/dev/null; then
  # the log is written by this user, not by sudo, on purpose
  # shellcheck disable=SC2024
  sudo DEBIAN_FRONTEND=noninteractive apt-get install -yq --no-install-recommends rr >"$BIN/rr-install.log" 2>&1 || true
fi

# gVisor runsc release-20261116.0, official arm64 build (the release tarball, checked against
# its published sha512). The version is also written to results/versions.txt.
# in each check below the command's own status counts: a failed command is no match
if ! { v=$("$BIN/gvisor/runsc" --version 2>/dev/null) && grep -q "release-20261116.0" <<<"$v"; }; then
  mkdir -p "$BIN/gvisor"
  U=https://storage.googleapis.com/gvisor/releases/release/20261116.0/aarch64
  (cd "$BIN/gvisor" && curl -fsSLO "$U/gvisor.tar.zstd" && curl -fsSLO "$U/gvisor.tar.zstd.sha512" &&
     sha512sum -c gvisor.tar.zstd.sha512 && tar --zstd -xf gvisor.tar.zstd && rm -f gvisor.tar.zstd)
fi

# PostgreSQL: one database, trust authentication on loopback so that no
# authentication nonce (a random value) enters the database traffic.
PGVER=$(ls /etc/postgresql | sort -n | tail -1)
HBA=/etc/postgresql/$PGVER/main/pg_hba.conf
if ! sudo grep -q 'record-replay' "$HBA"; then
  sudo sed -i '1i # record-replay: trust on loopback\nhost bench bench 127.0.0.1/32 trust' "$HBA"
  sudo systemctl restart postgresql
fi
{ out=$(sudo -u postgres psql -qtAc "SELECT 1 FROM pg_roles WHERE rolname='bench'") && grep -q 1 <<<"$out"; } ||
  sudo -u postgres psql -qc "CREATE ROLE bench LOGIN"
{ out=$(sudo -u postgres psql -qtAc "SELECT 1 FROM pg_database WHERE datname='bench'") && grep -q 1 <<<"$out"; } ||
  sudo -u postgres psql -qc "CREATE DATABASE bench OWNER bench"
psql -h 127.0.0.1 -U bench bench -qc "
CREATE TABLE IF NOT EXISTS orders (
  seq bigserial PRIMARY KEY, order_id text NOT NULL, customer text NOT NULL, item text NOT NULL,
  qty int NOT NULL, warehouse text NOT NULL, quote_id text NOT NULL, unit_cents int NOT NULL,
  total_cents int NOT NULL, created_at timestamptz NOT NULL, quoted_at timestamptz NOT NULL)"

# Build. The Go module cache is filled from the network the first time.
cd "$SRC/go"
[ -f go.sum ] || go mod tidy
CGO_ENABLED=0 go build -trimpath -o "$BIN/service-go" ./cmd/service
CGO_ENABLED=0 go build -trimpath -o "$BIN/pricing" ./cmd/pricing
CGO_ENABLED=0 go build -trimpath -o "$BIN/boundary" ./cmd/boundary
CGO_ENABLED=0 go build -trimpath -o "$BIN/randprobe" ./cmd/randprobe
gcc -O2 -Wall -fPIC -shared -U_FORTIFY_SOURCE -o "$BIN/libctl.so" "$SRC/ctl/preload.c" -ldl -lpthread
gcc -O2 -Wall -o "$BIN/tracer" "$SRC/ctl/tracer.c"
cp "$SRC/py/service.py" "$BIN/service.py"
{ out=$(file "$BIN/service-go") && grep -q 'statically linked' <<<"$out"; } || { echo "service-go is not static" >&2; exit 1; }
echo provisioned
