#!/usr/bin/env bash
# Runs on the HOST: pipes site/, harness/ and vm/ into the VM (no mounts are used).
set -euo pipefail
HERE="$(cd "$(dirname "$0")/.." && pwd)"
VM=mf-browser-determinism
COPYFILE_DISABLE=1 tar -C "$HERE" -cf - site harness vm \
  | limactl shell "$VM" -- bash -c 'mkdir -p ~/bd && tar -C ~/bd -xf - 2>/dev/null'
