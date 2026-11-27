#!/usr/bin/env bash
# Prints the versions of everything the restore VM used (run as root in the
# VM) and exits 1 when the measurement cannot mean what the README says: no
# KVM in the VM, or a Go older than 1.24 (src/svc's go line).
set -uo pipefail
SRC=$(cd "$(dirname "$0")/.." && pwd)
source "$SRC/vm/config.sh"

rc=0
echo "date: $(date -u +%FT%TZ)"
echo "os: $(. /etc/os-release && echo "$PRETTY_NAME")"
echo "kernel: $(uname -r)"
echo "cpus: $(nproc)"
echo "memtotal_kb: $(awk '/^MemTotal:/ {print $2}' /proc/meminfo)"
echo "swap_total_kb: $(awk '/^SwapTotal:/ {print $2}' /proc/meminfo)"
echo "dev_kvm: $(ls -l /dev/kvm 2>&1)"
# From the journal of this boot, which keeps the kernel's boot lines after
# they have left the kernel's ring buffer.
kvm=$(journalctl -k -b -o cat --no-pager | grep -E 'kvm \[|CPU: All CPU\(s\) started at')
echo "kvm_boot (journalctl -k -b):"
sed 's/^/  /' <<<"$kvm"
gov=$(go version)
echo "go: $gov"
echo "python3: $(python3 --version 2>&1)"
echo "firecracker: $(firecracker --version 2>&1 | head -1)"
echo "firecracker_tgz_sha256: $FC_SHA256"
echo "guest_kernel: $FC_KERNEL_URL sha256=$FC_KERNEL_SHA256"
echo "guest_rootfs: $FC_ROOTFS_URL sha256=$FC_ROOTFS_SHA256"
echo "iptables: $(iptables --version 2>&1)"
echo "iproute2: $(ip -V 2>&1)"
echo "psi: $(head -1 /proc/pressure/cpu 2>&1)"
if [[ -z $kvm ]]; then
  echo "kvm_boot: MISSING (no KVM lines in this boot's kernel journal)"
  rc=1
fi
if ! [[ $gov =~ go1\.([0-9]+) ]] || ((BASH_REMATCH[1] < 24)); then
  echo "go: TOO OLD (src/svc's go.mod says go 1.24)"
  rc=1
fi
# The pressure readings (PSI) are part of every series record.
if [[ ! -r /proc/pressure/cpu || ! -r /proc/pressure/memory ]]; then
  echo "psi: MISSING (/proc/pressure is not readable)"
  rc=1
fi
exit "$rc"
