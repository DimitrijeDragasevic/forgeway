#!/bin/bash
# One-time setup of the VM, run as root while the route out is open.
# Installs the tools, formats and mounts the data disk, and creates the users.
# Starts no database and no application: PostgreSQL is installed with its
# service disabled and without a cluster.
set -euo pipefail
# v2 adds conntrack, so closing the route can flush tracked connections.
MARK=/var/lib/mf/setup-v2
[ -e "$MARK" ] && exit 0

NODE_VERSION=22.23.4
PLAYWRIGHT_VERSION=1.61.1
PG_MAJOR=16

export DEBIAN_FRONTEND=noninteractive
# Packages must not start services on install: no PostgreSQL before the route is closed.
printf '#!/bin/sh\nexit 101\n' > /usr/sbin/policy-rc.d; chmod 755 /usr/sbin/policy-rc.d
trap 'rm -f /usr/sbin/policy-rc.d' EXIT

apt-get update -qq
apt-get install -y -qq btrfs-progs nftables conntrack curl ca-certificates xz-utils jq python3 tcpdump \
  postgresql-common gnupg >/dev/null
mkdir -p /etc/postgresql-common
grep -q '^create_main_cluster = false' /etc/postgresql-common/createcluster.conf 2>/dev/null \
  || echo "create_main_cluster = false" >> /etc/postgresql-common/createcluster.conf
/usr/share/postgresql-common/pgdg/apt.postgresql.org.sh -y >/dev/null
apt-get install -y -qq "postgresql-$PG_MAJOR" "postgresql-client-$PG_MAJOR" >/dev/null
systemctl disable --now postgresql >/dev/null 2>&1 || true

# Node from nodejs.org, checked against the published SHA-256 list. Unpacked beside its
# place and moved there whole, so that a setup cut off half-way leaves no node binary
# that the check below would take for a complete install.
if [ ! -x "/opt/node-v$NODE_VERSION/bin/node" ]; then
  tmp=$(mktemp -d)
  f="node-v$NODE_VERSION-linux-arm64.tar.xz"
  curl -fsSL -o "$tmp/$f" "https://nodejs.org/dist/v$NODE_VERSION/$f"
  curl -fsSL -o "$tmp/SHASUMS256.txt" "https://nodejs.org/dist/v$NODE_VERSION/SHASUMS256.txt"
  (cd "$tmp" && grep " $f\$" SHASUMS256.txt | sha256sum -c - >/dev/null)
  rm -rf "/opt/node-v$NODE_VERSION.new"
  mkdir "/opt/node-v$NODE_VERSION.new"
  tar -xJf "$tmp/$f" -C "/opt/node-v$NODE_VERSION.new" --strip-components=1
  rm -rf "/opt/node-v$NODE_VERSION"
  mv "/opt/node-v$NODE_VERSION.new" "/opt/node-v$NODE_VERSION"
  rm -rf "$tmp"
fi
for b in node npm npx; do ln -sf "/opt/node-v$NODE_VERSION/bin/$b" "/usr/local/bin/$b"; done

# Playwright with its bundled Chromium, for the browser form of the session. Installed
# beside its place and moved there whole, for the same reason.
mkdir -p /opt/mf-browsers
if [ ! -d /opt/mf-tools/node_modules/playwright ]; then
  rm -rf /opt/mf-tools.new
  mkdir /opt/mf-tools.new
  (cd /opt/mf-tools.new && echo '{"private":true}' > package.json \
    && npm install --no-fund --no-audit --ignore-scripts "playwright@$PLAYWRIGHT_VERSION" >/dev/null)
  rm -rf /opt/mf-tools
  mv /opt/mf-tools.new /opt/mf-tools
fi
PLAYWRIGHT_BROWSERS_PATH=/opt/mf-browsers /opt/mf-tools/node_modules/.bin/playwright install --with-deps chromium >/dev/null

# Data disk: the one disk Lima attaches besides the root disk, formatted btrfs once.
if ! blkid -L mfdata >/dev/null 2>&1; then
  root_disk=$(lsblk -no PKNAME "$(findmnt -no SOURCE /)")
  # A whole disk that is not the root disk, carries no filesystem (the cloud-init
  # disk carries iso9660) and has no partitions.
  data_disk=$(lsblk -dno NAME,TYPE,FSTYPE | awk -v r="$root_disk" '$2=="disk" && $1!=r && NF==2 {print $1}' \
    | while read -r d; do [ "$(lsblk -no NAME "/dev/$d" | wc -l)" = 1 ] && echo "$d"; done | sed -n 1p)
  [ -n "$data_disk" ] || { echo "[setup] no data disk found" >&2; exit 1; }
  # Refuse a disk that already holds a filesystem or partitions.
  [ -z "$(lsblk -no FSTYPE "/dev/$data_disk" | tr -d '[:space:]')" ] || { echo "[setup] /dev/$data_disk is not empty" >&2; exit 1; }
  mkfs.btrfs -q -L mfdata "/dev/$data_disk"
fi
mkdir -p /data
grep -q 'LABEL=mfdata' /etc/fstab || echo 'LABEL=mfdata /data btrfs defaults,noatime 0 0' >> /etc/fstab
mountpoint -q /data || mount /data
mkdir -p /data/pg /data/app /data/dumps /data/out /data/private
chown postgres:postgres /data/pg
chmod 700 /data/private /data/dumps

# The application runs as its own user, so the firewall can count what it sends.
id mfapp >/dev/null 2>&1 || useradd --system --home-dir /data/app --shell /usr/sbin/nologin mfapp
chown mfapp:mfapp /data/app

mkdir -p /var/lib/mf/secrets && chmod 700 /var/lib/mf/secrets
touch "$MARK"
