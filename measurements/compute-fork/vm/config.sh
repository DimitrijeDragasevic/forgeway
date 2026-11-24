# Shared settings for setup.sh and measure.sh (sourced, not run).
# The variables are used by the scripts that source this file.
# shellcheck shell=bash disable=SC2034
STATE=/var/lib/mf-compute-fork

# Data set held in memory by the service: 200 MiB.
DATASET_BYTES=209715200

FC_VERSION=v1.18.0
FC_URL=https://github.com/firecracker-microvm/firecracker/releases/download/$FC_VERSION/firecracker-$FC_VERSION-aarch64.tgz
FC_SHA256=2a6130ff0338901ff9d7fbd73ce046c6b1c6123889dc84a34d678aa53bd0c0c2
# Guest kernel and root filesystem published by Firecracker's CI.
FC_KERNEL_URL=http://spec.ccfc.min.s3.amazonaws.com/firecracker-ci/v1.15/aarch64/vmlinux-6.1.155
FC_KERNEL_SHA256=e3544b10603acbf3db492cb52e000d22ba202cb4b63b9add027565683e11c591
FC_ROOTFS_URL=http://spec.ccfc.min.s3.amazonaws.com/firecracker-ci/v1.15/aarch64/ubuntu-24.04.squashfs
FC_ROOTFS_SHA256=0efb6a3ff2982baa6ca7e3d940966516ba7ddd2df5deb3e6c2161d369a15d608

# microVM shape: one vCPU, enough memory for the data set and the guest's page cache.
FC_VCPUS=1
FC_MEM_MIB=512

# Counter value the source is advanced to before every snapshot.
COUNTER_TARGET=42
