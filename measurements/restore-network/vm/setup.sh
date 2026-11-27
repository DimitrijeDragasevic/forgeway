#!/usr/bin/env bash
# Prepares everything the measurement needs inside the VM. Runs as root and is
# idempotent: downloads are kept in $STATE between runs; binaries and the
# microVM root filesystem are rebuilt from src/ every time.
set -euo pipefail
SRC=$(cd "$(dirname "$0")/.." && pwd)
source "$SRC/vm/config.sh"

mkdir -p "$STATE"/{bin,dl}

log() { printf '[setup] %s\n' "$*" >&2; }

# --- packages -------------------------------------------------------------
PKGS=(criu golang-go squashfs-tools e2fsprogs jq curl iproute2 iptables util-linux)
missing=()
for p in "${PKGS[@]}"; do dpkg -s "$p" >/dev/null 2>&1 || missing+=("$p"); done
if ((${#missing[@]})); then
  log "installing ${missing[*]}"
  apt-get update -qq
  DEBIAN_FRONTEND=noninteractive apt-get install -y -qq "${missing[@]}" >/dev/null
fi

# --- downloads (pinned, checksummed) ----------------------------------------
fetch() { # url dest sha256
  local url=$1 dest=$2 sum=$3
  if [[ ! -f $dest ]] || ! echo "$sum  $dest" | sha256sum -c --status; then
    log "downloading $url"
    curl -fsSL --retry 3 -o "$dest.part" "$url"
    echo "$sum  $dest.part" | sha256sum -c --status || { log "checksum mismatch for $url"; exit 1; }
    mv "$dest.part" "$dest"
  fi
}
fetch "$FC_URL" "$STATE/dl/firecracker.tgz" "$FC_SHA256"
fetch "$FC_KERNEL_URL" "$STATE/dl/vmlinux" "$FC_KERNEL_SHA256"
fetch "$FC_ROOTFS_URL" "$STATE/dl/rootfs.squashfs" "$FC_ROOTFS_SHA256"
# The version is read whole before it is matched: a pipe into grep -q can,
# under pipefail, fail on a match when the writer dies of SIGPIPE.
fc_have=''
[[ -x /usr/local/bin/firecracker ]] && fc_have=$(/usr/local/bin/firecracker --version 2>&1 || true)
if [[ $fc_have != *"$FC_VERSION"* ]]; then
  tmp=$(mktemp -d)
  tar -xzf "$STATE/dl/firecracker.tgz" -C "$tmp"
  install -m 0755 "$tmp/release-$FC_VERSION-aarch64/firecracker-$FC_VERSION-aarch64" /usr/local/bin/firecracker
  rm -rf "$tmp"
fi

# --- binaries -------------------------------------------------------------
# GOTOOLCHAIN=local: the distribution's Go builds everything, and nothing is
# downloaded. src/svc's go.mod says go 1.24, the release whose GODEBUG
# defaults turn MPTCP on for listeners; versions.sh refuses an older Go.
export GOCACHE=$STATE/gocache GOPATH=$STATE/gopath GOFLAGS=-trimpath CGO_ENABLED=0 GOTOOLCHAIN=local
for m in svc mfdb mftool; do
  (cd "$SRC/src/$m" && go build -o "$STATE/bin/$m" .)
done

# --- microVM root filesystem (read-only ext4) --------------------------------
# Firecracker's CI Ubuntu 24.04 root filesystem with the service, the
# stand-in database and the init script added under /opt/mf.
if [[ ! -d $STATE/rootfs ]]; then
  log "unpacking root filesystem"
  unsquashfs -q -d "$STATE/rootfs.part" "$STATE/dl/rootfs.squashfs" >/dev/null
  mv "$STATE/rootfs.part" "$STATE/rootfs"
fi
mkdir -p "$STATE/rootfs/opt/mf"
cp "$STATE/bin/svc" "$STATE/bin/mfdb" "$STATE/rootfs/opt/mf/"
install -m 0755 "$SRC/vm/guest-init.sh" "$STATE/rootfs/opt/mf/init"
log "building microVM root filesystem"
size_mb=$(($(du -sm "$STATE/rootfs" | cut -f1) + 100))
rm -f "$STATE/rootfs.ext4"
mkfs.ext4 -q -F -L mfroot -d "$STATE/rootfs" "$STATE/rootfs.ext4" "${size_mb}M"
cp "$STATE/dl/vmlinux" "$STATE/vmlinux"
log "ready"
