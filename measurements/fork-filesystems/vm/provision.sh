#!/usr/bin/env bash
# Runs inside the VM, at every run (run.sh). Installs PostgreSQL 18 from PGDG
# as database-fork does, the ZFS, XFS and Btrfs tools, turns NTP off, then makes and
# checks the measured filesystems (filesystems.py; README.md "Filesystems").
# Any failure exits non-zero, and run.sh refuses the run (exit 10).
set -euo pipefail
CODE=~/ff/code

if ! test -x /usr/lib/postgresql/18/bin/postgres || ! python3 -c 'import psycopg' 2>/dev/null ||
  ! command -v zfs >/dev/null || ! command -v mkfs.xfs >/dev/null || ! command -v filefrag >/dev/null ||
  ! command -v mkfs.btrfs >/dev/null; then
  sudo apt-get update -qq
  # zfsutils-linux is the userland only: the module comes with the image's
  # kernel (linux-modules-*-generic ships zfs.ko), so nothing is built (no dkms).
  sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq postgresql-common curl ca-certificates python3-psycopg \
    zfsutils-linux xfsprogs e2fsprogs btrfs-progs
  sudo /usr/share/postgresql-common/pgdg/apt.postgresql.org.sh -y
  grep -q "^create_main_cluster = false" /etc/postgresql-common/createcluster.conf ||
    echo "create_main_cluster = false" | sudo tee -a /etc/postgresql-common/createcluster.conf >/dev/null
  sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq postgresql-18 postgresql-client-18
  sudo systemctl disable --now postgresql || true
fi
# Nothing in the guest steps or slews its clock (plain mode runs no guest agent either).
sudo timedatectl set-ntp false
# -B: root writes no __pycache__ into ~/ff/code, which the user's next run clears (test/root-bytecode.sh).
sudo python3 -I -B "$CODE/vm/filesystems.py" --conf "$CODE/vm/disks.conf" --owner "$(id -u):$(id -g)"
echo provisioned
