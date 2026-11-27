# Shared settings for setup.sh, versions.sh and measure.sh (sourced, not run).
# The variables are used by the scripts that source this file.
# shellcheck shell=bash disable=SC2034
STATE=/var/lib/mf-restore-load

# Firecracker, guest kernel and root filesystem: the same pinned files as the
# compute-fork and restore-network slices.
FC_VERSION=v1.18.0
FC_URL=https://github.com/firecracker-microvm/firecracker/releases/download/$FC_VERSION/firecracker-$FC_VERSION-aarch64.tgz
FC_SHA256=2a6130ff0338901ff9d7fbd73ce046c6b1c6123889dc84a34d678aa53bd0c0c2
FC_KERNEL_URL=http://spec.ccfc.min.s3.amazonaws.com/firecracker-ci/v1.15/aarch64/vmlinux-6.1.155
FC_KERNEL_SHA256=e3544b10603acbf3db492cb52e000d22ba202cb4b63b9add027565683e11c591
FC_ROOTFS_URL=http://spec.ccfc.min.s3.amazonaws.com/firecracker-ci/v1.15/aarch64/ubuntu-24.04.squashfs
FC_ROOTFS_SHA256=0efb6a3ff2982baa6ca7e3d940966516ba7ddd2df5deb3e6c2161d369a15d608

# microVM shape: restore-network's light service, 1 vCPU and 256 MiB.
FC_VCPUS=1
FC_MEM_MIB=256

# How many times the source's counter is advanced before its snapshot.
COUNTER_TARGET=3

# Seconds waited just before every timed restore, after its pool entry was
# made: ip netns del returns before the kernel has destroyed the namespace,
# and that destruction must not run into a window (restore-network).
SETTLE_S=2

# Where the load driver (load.py) keeps its state in the in-VM arm. Outside
# measure.sh's $RUN, so measure.sh's cleanup never touches a running load.
LOAD_DIR=/tmp/mf-restore-load-loadstate
