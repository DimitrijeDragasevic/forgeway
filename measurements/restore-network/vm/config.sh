# Shared settings for setup.sh, versions.sh and measure.sh (sourced, not run).
# The variables are used by the scripts that source this file.
# shellcheck shell=bash disable=SC2034
STATE=/var/lib/mf-restore-network

# Firecracker, guest kernel and root filesystem: the same pinned files as the
# compute-fork slice.
FC_VERSION=v1.18.0
FC_URL=https://github.com/firecracker-microvm/firecracker/releases/download/$FC_VERSION/firecracker-$FC_VERSION-aarch64.tgz
FC_SHA256=2a6130ff0338901ff9d7fbd73ce046c6b1c6123889dc84a34d678aa53bd0c0c2
FC_KERNEL_URL=http://spec.ccfc.min.s3.amazonaws.com/firecracker-ci/v1.15/aarch64/vmlinux-6.1.155
FC_KERNEL_SHA256=e3544b10603acbf3db492cb52e000d22ba202cb4b63b9add027565683e11c591
FC_ROOTFS_URL=http://spec.ccfc.min.s3.amazonaws.com/firecracker-ci/v1.15/aarch64/ubuntu-24.04.squashfs
FC_ROOTFS_SHA256=0efb6a3ff2982baa6ca7e3d940966516ba7ddd2df5deb3e6c2161d369a15d608

# microVM shape. The service holds no data set, so 256 MiB is enough.
FC_VCPUS=1
FC_MEM_MIB=256

# How many times the source's counter (plain) or database value (dbext, dbin)
# is advanced before its snapshot.
COUNTER_TARGET=3

# Seconds waited after every teardown, in both network modes, before the next
# pool entry or restore: ip netns del returns before the kernel has destroyed
# the namespace, and that destruction must not run into the next window.
SETTLE_S=2

# The stand-in database's port: on the namespace's tap address for dbext, on
# the guest's loopback for dbin.
DB_PORT=15432
# Port of the service run natively in the VM for the MPTCP and CRIU part.
NATIVE_PORT=18080
