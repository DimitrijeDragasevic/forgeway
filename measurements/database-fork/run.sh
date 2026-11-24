#!/usr/bin/env bash
# Reproduce the database-fork measurements. See README.md.
#   run.sh                 full run, data size 1 GB, results in results/
#   run.sh --sizes "1gb 10gb"   other data sizes (10gb needs a few hours)
#   run.sh --long          do not cap the series for the copying methods (stops only when the disk is full)
#   run.sh --quick         reduced run (about 300 MB, 1 repetition), results in results-quick/ (not committed)
# Creates the Lima VM and its data disk when missing, reuses them otherwise.
# The VM is stopped at the end if this script started it.
set -u -o pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
VM=mf-database-fork
DISK=mf-database-fork-data
QUICK=0; ARGS=()
while [ $# -gt 0 ]; do
  case $1 in
    --quick) QUICK=1; ARGS+=("$1") ;;
    --sizes) ARGS+=("$1" "$2"); shift ;;
    --long|--reps) ARGS+=("$1"); [ "$1" = --reps ] && { ARGS+=("$2"); shift; } ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
  shift
done
NAME=full; [ $QUICK = 1 ] && NAME=quick
RESULTS=$HERE/results; [ $QUICK = 1 ] && RESULTS=$HERE/results-quick
command -v limactl >/dev/null || { echo "limactl not found (brew install lima)" >&2; exit 1; }

# ---- VM: Ubuntu 24.04 arm64, vz, 4 CPUs, 4 GiB, 20 GiB root disk, a 110 GiB sparse raw data disk, no host mounts
limactl disk ls 2>/dev/null | awk 'NR>1{print $1}' | grep -qx "$DISK" || limactl disk create "$DISK" --size 110GiB --format raw -y
STATUS=$(limactl list --format '{{.Status}}' "$VM" 2>/dev/null)
if [ -z "$STATUS" ]; then
  limactl create -y --name="$VM" --vm-type=vz --cpus=4 --memory=4 --disk=20 --mount-none --containerd=none \
    --set ".additionalDisks=[{\"name\":\"$DISK\",\"format\":false}]" template:ubuntu-24.04 || exit 1
  STATUS=Stopped
fi
STARTED=0
if [ "$STATUS" != Running ]; then limactl start "$VM" || exit 1; STARTED=1; fi
stop_vm() { [ $STARTED = 1 ] && limactl stop "$VM"; }
sh_vm() { limactl shell "$VM" -- "$@"; }

# ---- once per VM: PostgreSQL 18 from the PGDG repository, btrfs tools
if ! sh_vm test -x /usr/lib/postgresql/18/bin/postgres || ! sh_vm command -v mkfs.btrfs >/dev/null; then
  sh_vm bash -c 'set -e
    sudo apt-get update -qq
    sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq postgresql-common btrfs-progs curl ca-certificates
    sudo /usr/share/postgresql-common/pgdg/apt.postgresql.org.sh -y
    echo "create_main_cluster = false" | sudo tee -a /etc/postgresql-common/createcluster.conf >/dev/null
    sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq postgresql-18 postgresql-client-18
    sudo systemctl disable --now postgresql || true' || { stop_vm; exit 1; }
fi

sh_vm pgrep -f 'mf/bench\.sh' >/dev/null && { echo "a benchmark is already running in $VM" >&2; stop_vm; exit 1; }

# ---- copy the guest scripts in, run detached inside the VM, poll, bring results back
COPYFILE_DISABLE=1 tar --no-xattrs -C "$HERE/guest" -cf - . | sh_vm bash -c 'sudo rm -rf ~/mf && mkdir ~/mf && tar -xf - -C ~/mf'
START_STAMP=$(date '+%Y-%m-%d %H:%M:%S'); POWER_START=$(pmset -g batt | tr '\n' ' ')
sh_vm bash -c "rm -rf ~/mf-out/$NAME ~/mf-out/$NAME.status ~/mf-out/$NAME.log; mkdir -p ~/mf-out; nohup bash -c 'bash ~/mf/bench.sh ~/mf-out/$NAME ${ARGS[*]:-} > ~/mf-out/$NAME.log 2>&1; echo \$? > ~/mf-out/$NAME.status' >/dev/null 2>&1 &"
echo "benchmark started in $VM; follow with: limactl shell $VM -- tail -f mf-out/$NAME.log"
while :; do
  sleep 20
  RC=$(sh_vm cat "mf-out/$NAME.status" 2>/dev/null)
  [ -n "$RC" ] && break
  sh_vm tail -n 1 "mf-out/$NAME.log" 2>/dev/null
done
# ---- stage the output outside results/; accept it only when the host did not sleep during the run
STAGE=$(mktemp -d "${TMPDIR:-/tmp}/mf-database-fork.XXXXXX")
sh_vm tar -C "mf-out/$NAME" -cf - . | tar -xf - -C "$STAGE"
sh_vm cat "mf-out/$NAME.log" > "$STAGE/run.log" 2>/dev/null
GUEST_USER=$(sh_vm id -un)
{ echo "host: $(sw_vers -productName) $(sw_vers -productVersion), $(sysctl -n machdep.cpu.brand_string)"; limactl --version
  echo "power at start: $POWER_START"; echo "power at end: $(pmset -g batt | tr '\n' ' ')"; } >> "$STAGE/versions.txt"
# no local user name in anything committed
grep -rl "$GUEST_USER" "$STAGE" 2>/dev/null | while read -r f; do sed -i '' "s/$GUEST_USER/user/g" "$f"; done
# A Sleep entry in the power log between start and end means the VM was paused: the run is not accepted.
SLEPT=$(pmset -g log | awk -v s="$START_STAMP" '($1" "$2) >= s && $4=="Sleep"' | head -3)
echo "guest exit status: $RC"
if [ -n "$SLEPT" ]; then
  { echo "REJECTED: the host slept during the run:"; echo "$SLEPT"; echo "output kept in $STAGE, results not replaced"; } >&2
  stop_vm; exit 3
fi
rm -rf "$RESULTS"; mv "$STAGE" "$RESULTS"; chmod 755 "$RESULTS"
cat "$RESULTS/summary.md" 2>/dev/null
stop_vm
exit "$RC"
