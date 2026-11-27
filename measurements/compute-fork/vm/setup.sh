#!/usr/bin/env bash
# Prepares everything the measurement needs inside the VM. Runs as root and is
# idempotent: downloads and the data set are kept in $STATE between runs,
# binaries, images and the microVM root filesystem are rebuilt from src/.
set -euo pipefail
SRC=$(cd "$(dirname "$0")/.." && pwd)
source "$SRC/vm/config.sh"

mkdir -p "$STATE"/{bin,dl,build}

log() { printf '[setup] %s\n' "$*" >&2; }

# --- packages -------------------------------------------------------------
PKGS=(podman criu golang-go squashfs-tools e2fsprogs jq curl iproute2 iptables util-linux openssl conntrack tcpdump)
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
# the version command's own status counts: a failed run is not the pinned version
if ! { [[ -x /usr/local/bin/firecracker ]] && fc_out=$(/usr/local/bin/firecracker --version) && grep -q "$FC_VERSION" <<<"$fc_out"; }; then
  tmp=$(mktemp -d)
  tar -xzf "$STATE/dl/firecracker.tgz" -C "$tmp"
  install -m 0755 "$tmp/release-$FC_VERSION-aarch64/firecracker-$FC_VERSION-aarch64" /usr/local/bin/firecracker
  rm -rf "$tmp"
fi

# --- binaries -------------------------------------------------------------
export GOCACHE=$STATE/gocache GOPATH=$STATE/gopath GOFLAGS=-trimpath CGO_ENABLED=0
(cd "$SRC/src/svc-go" && go build -o "$STATE/bin/svc-go" .)
(cd "$SRC/src/mftool" && go build -o "$STATE/bin/mftool" .)
cp "$SRC/src/svc-py/svc.py" "$STATE/bin/svc.py"

# --- data set: DATASET_BYTES of AES-CTR keystream, the same on every run ------
if [[ ! -f $STATE/dataset.bin ]] || [[ $(stat -c %s "$STATE/dataset.bin") != "$DATASET_BYTES" ]]; then
  log "generating data set"
  head -c "$DATASET_BYTES" /dev/zero |
    openssl enc -aes-128-ctr -nosalt -K 6d662d636f6d707574652d666f726b00 -iv 00000000000000000000000000000000 \
    >"$STATE/dataset.bin"
  sha256sum "$STATE/dataset.bin" | cut -d' ' -f1 >"$STATE/dataset.sha256"
fi
[[ -f $STATE/dataset.sha256 ]] || sha256sum "$STATE/dataset.bin" | cut -d' ' -f1 >"$STATE/dataset.sha256"

# --- base userland: Firecracker's CI Ubuntu 24.04 root filesystem ------------
# Used both as the Python container's base image and as the microVM's root
# filesystem, so the Python build runs the same interpreter in every method.
if [[ ! -d $STATE/rootfs ]]; then
  log "unpacking root filesystem"
  unsquashfs -q -d "$STATE/rootfs.part" "$STATE/dl/rootfs.squashfs" >/dev/null
  mv "$STATE/rootfs.part" "$STATE/rootfs"
fi

# --- container images -----------------------------------------------------
if ! podman image exists localhost/mf-base-ubuntu:24.04; then
  log "importing base image"
  tar -C "$STATE/rootfs" --exclude=./opt/mf -c . | podman import -q - localhost/mf-base-ubuntu:24.04 >/dev/null
fi
ctx=$STATE/build/ctx
rm -rf "$ctx" && mkdir -p "$ctx"
ln "$STATE/dataset.bin" "$ctx/dataset.bin" 2>/dev/null || cp "$STATE/dataset.bin" "$ctx/dataset.bin"
cp "$STATE/bin/svc-go" "$STATE/bin/svc.py" "$ctx/"
cat >"$ctx/Containerfile.go" <<'EOF'
FROM scratch
COPY dataset.bin /data/dataset.bin
COPY svc-go /svc
CMD ["/svc"]
EOF
cat >"$ctx/Containerfile.python" <<'EOF'
FROM localhost/mf-base-ubuntu:24.04
COPY dataset.bin /data/dataset.bin
COPY svc.py /svc.py
CMD ["/usr/bin/python3", "/svc.py"]
EOF
for b in go python; do
  log "building image mf-svc-$b"
  podman build -q -f "$ctx/Containerfile.$b" -t "localhost/mf-svc-$b" "$ctx" >/dev/null
done

# --- microVM root filesystem (read-only ext4) --------------------------------
mkdir -p "$STATE/rootfs/opt/mf"
cp "$STATE/bin/svc-go" "$STATE/bin/svc.py" "$STATE/rootfs/opt/mf/"
ln -f "$STATE/dataset.bin" "$STATE/rootfs/opt/mf/dataset.bin" 2>/dev/null || cp "$STATE/dataset.bin" "$STATE/rootfs/opt/mf/dataset.bin"
install -m 0755 "$SRC/vm/guest-init.sh" "$STATE/rootfs/opt/mf/init"
install -m 0755 "$SRC/vm/guest-diag.sh" "$STATE/rootfs/opt/mf/diag"
install -m 0644 "$SRC/vm/diag.py" "$STATE/rootfs/opt/mf/diag.py"
log "building microVM root filesystem"
size_mb=$(( $(du -sm "$STATE/rootfs" | cut -f1) + 200 ))
rm -f "$STATE/rootfs.ext4"
mkfs.ext4 -q -F -L mfroot -d "$STATE/rootfs" "$STATE/rootfs.ext4" "${size_mb}M"
cp "$STATE/dl/vmlinux" "$STATE/vmlinux"
log "ready"
