#!/usr/bin/env bash
# Prints the versions of everything the measurement used (run as root in the
# VM) and exits 1 when the measurement cannot mean what the README says: no
# KVM in the VM, or a Go older than 1.24 (the MPTCP part tests Go 1.24's
# default).
set -uo pipefail
SRC=$(cd "$(dirname "$0")/.." && pwd)
source "$SRC/vm/config.sh"

rc=0
echo "date: $(date -u +%FT%TZ)"
echo "os: $(. /etc/os-release && echo "$PRETTY_NAME")"
echo "kernel: $(uname -r)"
echo "cpus: $(nproc)"
echo "memtotal_kb: $(awk '/^MemTotal:/ {print $2}' /proc/meminfo)"
echo "dev_kvm: $(ls -l /dev/kvm 2>&1)"
# From the journal of this boot, which keeps the kernel's boot lines after
# they have left the kernel's ring buffer.
kvm=$(journalctl -k -b -o cat --no-pager | grep -E 'kvm \[|CPU: All CPU\(s\) started at')
echo "kvm_boot (journalctl -k -b):"
sed 's/^/  /' <<<"$kvm"
gov=$(go version)
echo "go: $gov"
fc=$(firecracker --version 2>&1) || true
echo "firecracker: ${fc%%$'\n'*}"
echo "firecracker_tgz_sha256: $FC_SHA256"
echo "guest_kernel: $FC_KERNEL_URL sha256=$FC_KERNEL_SHA256"
echo "guest_rootfs: $FC_ROOTFS_URL sha256=$FC_ROOTFS_SHA256"
echo "criu: $(criu --version | tr '\n' ' ')"
echo "criu_check: $(criu check 2>&1 | tail -1)"
echo "iptables: $(iptables --version 2>&1)"
echo "iproute2: $(ip -V 2>&1)"
echo "net.mptcp.enabled: $(sysctl -n net.mptcp.enabled 2>&1)"
# The README's statements that KVM runs in the VM and that the service was
# built by Go 1.24 or later rest on these lines.
if [[ -z $kvm ]]; then
  echo "kvm_boot: MISSING (no KVM lines in this boot's kernel journal)"
  rc=1
fi
if ! [[ $gov =~ go1\.([0-9]+) ]] || ((BASH_REMATCH[1] < 24)); then
  echo "go: TOO OLD (the MPTCP part needs Go 1.24 or later, whose listeners ask for MPTCP by default)"
  rc=1
fi
exit "$rc"
