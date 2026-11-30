#!/usr/bin/env bash
# Runs inside the VM. Installs the tools, configures PostgreSQL and builds
# everything under ~/rc/code/src into ~/rc/bin. Safe to run again.
set -euo pipefail
SRC=~/rc/code/src
BIN=~/rc/bin
mkdir -p "$BIN"

# The guest's own upgrades, off. Ubuntu's apt-daily-upgrade timer fired under
# the final of 2026-11-27: its unattended upgrade had needrestart restart
# PostgreSQL mid-run, and the VM's stop cut the upgrade short. The timers and
# the upgrade service are stopped and masked, dpkg --configure -a finishes an
# upgrade left unconfigured (noted in ~/rc/provision-notes.txt, which
# versions.txt shows), and provision fails unless systemctl reports every unit
# masked and dpkg --audit lists nothing. bench.py guards the run itself.
UNITS=()
while IFS= read -r u; do UNITS+=("$u"); done < <(python3 -I ~/rc/code/vm/analysis.py --upgrade-units)
[ "${#UNITS[@]}" -gt 0 ] || { echo "no upgrade units from vm/analysis.py" >&2; exit 1; }
sudo systemctl stop apt-daily.timer apt-daily-upgrade.timer apt-daily.service apt-daily-upgrade.service
sudo systemctl stop unattended-upgrades.service
sudo systemctl mask "${UNITS[@]}"
audit=$(sudo dpkg --audit || true)
sudo DEBIAN_FRONTEND=noninteractive dpkg --configure -a >/dev/null
if [ -n "$audit" ]; then
  echo "$(date -u '+%Y-%m-%d %H:%M:%S') UTC: provision.sh ran dpkg --configure -a; dpkg --audit had listed: $(awk '/^ [^ ]/ {printf "%s ", $1}' <<<"$audit")" >> ~/rc/provision-notes.txt
fi
# One unit at a time, one line each: for a unit it does not know,
# systemctl is-enabled prints no state line, which would shift every later
# unit's state onto the wrong unit; an empty line reads as "no state".
states=$(for u in "${UNITS[@]}"; do printf '%s\n' "$(systemctl is-enabled "$u" || true)"; done)
python3 -I ~/rc/code/vm/analysis.py --check-masked <<<"$states"
left=$(sudo dpkg --audit || true)
[ -z "$left" ] || { echo "dpkg --audit still lists packages after dpkg --configure -a" >&2; exit 1; }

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

# UTC in the guest and in PostgreSQL. Lima gives the guest the host's zone
# name, PostgreSQL takes it at install and reports its zone to every client,
# and the recordings keep that report; results record no zone name. Set on
# every run because Lima may set the zone again at boot. bench.py refuses to
# start if either is not UTC (analysis.zone_problems).
[ "$(readlink -f /etc/localtime)" = /usr/share/zoneinfo/Etc/UTC ] || sudo timedatectl set-timezone Etc/UTC
if [ "$(sudo -u postgres psql -qtAc "SHOW timezone")" != UTC ] ||
   [ "$(sudo -u postgres psql -qtAc "SHOW log_timezone")" != UTC ]; then
  sudo -u postgres psql -qc "ALTER SYSTEM SET timezone = 'UTC'"
  sudo -u postgres psql -qc "ALTER SYSTEM SET log_timezone = 'UTC'"
  sudo -u postgres psql -qtAc "SELECT pg_reload_conf()" >/dev/null
fi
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
