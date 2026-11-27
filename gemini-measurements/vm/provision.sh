#!/usr/bin/env bash
# Idempotent guest provisioning inside gm-bench* (Ubuntu 26.04 arm64).
# Installs all tools inside the VM only; disables NTP so nothing steps the guest clock.
set -euo pipefail

STAMP="/opt/gm/.provisioned_v2"
sudo mkdir -p /opt/gm /opt/gm/fc /opt/gm/browser
sudo chown -R "$(id -u):$(id -g)" /opt/gm

sudo timedatectl set-ntp false || true
if [ -e /dev/kvm ]; then
  sudo chmod 666 /dev/kvm
fi

if [ -f "$STAMP" ]; then
  echo "[provision] already provisioned ($STAMP)"
  exit 0
fi

if ! command -v podman >/dev/null 2>&1 || ! command -v mkfs.xfs >/dev/null 2>&1 || ! command -v node >/dev/null 2>&1 || ! ls /usr/lib/postgresql/*/bin/postgres >/dev/null 2>&1; then
  echo "[provision] installing system packages..."
  sudo apt-get update -qq
  sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq \
    build-essential pkg-config git curl ca-certificates jq bc unzip xz-utils \
    btrfs-progs btrfs-compsize xfsprogs squashfs-tools util-linux e2fsprogs \
    iproute2 iptables nftables tcpdump procps psmisc lsof \
    postgresql postgresql-contrib \
    python3 python3-venv python3-pip python3-psycopg \
    golang-go \
    podman crun criu \
    nodejs npm \
    libnss3 libnspr4 libatk1.0-0t64 libatk-bridge2.0-0t64 libcups2t64 \
    libdrm2 libxkbcommon0 libxcomposite1 libxdamage1 libxfixes3 libxrandr2 \
    libgbm1 libpango-1.0-0 libcairo2 libasound2t64 fonts-liberation fonts-dejavu-core
fi

sudo systemctl stop postgresql || true
sudo systemctl disable postgresql || true

# Install Firecracker v1.18.0 arm64 + CI kernel & ubuntu rootfs for Slice 2
FC_VER="v1.18.0"
if [ ! -x /opt/gm/fc/firecracker ]; then
  echo "[provision] downloading Firecracker ${FC_VER} aarch64..."
  curl -fsSL "https://github.com/firecracker-microvm/firecracker/releases/download/${FC_VER}/firecracker-${FC_VER}-aarch64.tgz" -o /tmp/fc.tgz
  tar -xzf /tmp/fc.tgz -C /tmp
  install -m 0755 "/tmp/release-${FC_VER}-aarch64/firecracker-${FC_VER}-aarch64" /opt/gm/fc/firecracker
  rm -rf /tmp/fc.tgz "/tmp/release-${FC_VER}-aarch64"
fi

if [ ! -f /opt/gm/fc/vmlinux.bin ]; then
  echo "[provision] downloading Firecracker CI aarch64 kernel & squashfs rootfs..."
  curl -fsSL "http://spec.ccfc.min.s3.amazonaws.com/firecracker-ci/v1.15/aarch64/vmlinux-6.1.155" -o /opt/gm/fc/vmlinux.bin
  curl -fsSL "http://spec.ccfc.min.s3.amazonaws.com/firecracker-ci/v1.15/aarch64/ubuntu-24.04.squashfs" -o /opt/gm/fc/ubuntu.squashfs
fi

# Install latest Playwright + Chromium + headless shell for Slices 4 & 5
if [ ! -d /opt/gm/browser/pw-browsers ] || [ -z "$(ls -A /opt/gm/browser/pw-browsers 2>/dev/null || true)" ]; then
  echo "[provision] installing Playwright + Chromium in /opt/gm/browser..."
  rm -rf /opt/gm/browser/node_modules /opt/gm/browser/package-lock.json
  cat > /opt/gm/browser/package.json <<'EOF'
{
  "name": "gm-browser-bench",
  "version": "1.0.0",
  "private": true,
  "dependencies": {
    "playwright": "latest",
    "pngjs": "7.0.0",
    "pg": "8.14.1"
  }
}
EOF
  (
    cd /opt/gm/browser &&
    PLAYWRIGHT_BROWSERS_PATH=/opt/gm/browser/pw-browsers npm install --no-audit --no-fund --silent &&
    if ! PLAYWRIGHT_BROWSERS_PATH=/opt/gm/browser/pw-browsers npx playwright install chromium chromium-headless-shell; then
      echo "ubuntu24.04-arm64" > /opt/gm/browser/.host_override
      PLAYWRIGHT_HOST_PLATFORM_OVERRIDE=ubuntu24.04-arm64 PLAYWRIGHT_BROWSERS_PATH=/opt/gm/browser/pw-browsers npx playwright install chromium chromium-headless-shell
    fi
  )
fi

sudo podman system migrate || true
date -u +"%Y-%m-%dT%H:%M:%SZ" > "$STAMP"
echo "[provision] complete."
