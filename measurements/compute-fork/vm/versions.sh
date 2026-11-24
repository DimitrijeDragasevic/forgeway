#!/usr/bin/env bash
# Prints the versions of everything the measurement used (run as root in the VM).
set -uo pipefail
SRC=$(cd "$(dirname "$0")/.." && pwd)
source "$SRC/vm/config.sh"

echo "date: $(date -u +%FT%TZ)"
echo "os: $(. /etc/os-release && echo "$PRETTY_NAME")"
echo "kernel: $(uname -r)"
echo "cpus: $(nproc)"
echo "memtotal_kb: $(awk '/^MemTotal:/ {print $2}' /proc/meminfo)"
echo "dev_kvm: $(ls -l /dev/kvm 2>&1)"
echo "kvm_dmesg:"
dmesg | grep -E 'kvm \[|CPU: All CPU\(s\) started at' | sed 's/^/  /'
echo "podman: $(podman --version)"
echo "crun: $(crun --version | head -1) ($(crun --version | tail -1))"
echo "criu: $(criu --version | tr '\n' ' ')"
echo "go: $(go version)"
echo "firecracker: $(firecracker --version 2>&1 | head -1)"
echo "firecracker_tgz_sha256: $FC_SHA256"
echo "guest_kernel: $FC_KERNEL_URL sha256=$FC_KERNEL_SHA256"
echo "guest_rootfs: $FC_ROOTFS_URL sha256=$FC_ROOTFS_SHA256"
echo "guest_python: $(chroot "$STATE/rootfs" /usr/bin/python3 --version 2>&1)"
echo "dataset_sha256: $(cat "$STATE/dataset.sha256") bytes=$(stat -c %s "$STATE/dataset.bin")"
echo "criu_check: $(criu check 2>&1 | tail -1)"
