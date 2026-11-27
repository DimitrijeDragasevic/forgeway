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
# How long KVM keeps a halted vCPU's thread spinning on the CPU before it sleeps (ns).
echo "kvm_halt_poll_ns: $(cat /sys/module/kvm/parameters/halt_poll_ns 2>&1)"
# From the journal of this boot, which keeps the kernel's boot lines after
# they have left the kernel's ring buffer.
kvm=$(journalctl -k -b -o cat --no-pager | grep -E 'kvm \[|CPU: All CPU\(s\) started at')
echo "kvm_boot (journalctl -k -b):"
sed 's/^/  /' <<<"$kvm"
echo "podman: $(podman --version)"
echo "crun: $(crun --version | head -1) ($(crun --version | tail -1))"  # pipe-ok: a few lines; echo ignores the status and there is no errexit
echo "criu: $(criu --version | tr '\n' ' ')"
echo "go: $(go version)"
echo "firecracker: $(firecracker --version 2>&1 | head -1)"  # pipe-ok: status ignored (echo), no errexit; the first line is kept either way
echo "firecracker_tgz_sha256: $FC_SHA256"
echo "guest_kernel: $FC_KERNEL_URL sha256=$FC_KERNEL_SHA256"
echo "guest_rootfs: $FC_ROOTFS_URL sha256=$FC_ROOTFS_SHA256"
echo "guest_python: $(chroot "$STATE/rootfs" /usr/bin/python3 --version 2>&1)"
echo "dataset_sha256: $(cat "$STATE/dataset.sha256") bytes=$(stat -c %s "$STATE/dataset.bin")"
echo "criu_check: $(criu check 2>&1 | tail -1)"
echo "tcpdump: $(tcpdump --version 2>&1 | head -1)"  # pipe-ok: status ignored (echo), no errexit; the first line is kept either way
# The README's statement that KVM runs in the VM rests on these lines.
if [[ -z $kvm ]]; then
  echo "kvm_boot: MISSING (no KVM lines in this boot's kernel journal)"
  exit 1
fi
