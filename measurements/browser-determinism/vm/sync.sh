#!/usr/bin/env bash
# Runs on the HOST: pipes site/, harness/ and vm/ into the VM (no mounts are used). The VM's copies of harness/,
# vm/ and the site's own files are cleared first, so a file deleted here does not survive there; site/vendor/
# (fetched by provision.sh) is kept.
set -euo pipefail
HERE="$(cd "$(dirname "$0")/.." && pwd)"
VM=mf-browser-determinism
COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata -C "$HERE" -cf - site harness vm \
  | limactl shell "$VM" -- bash -c 'set -e; mkdir -p "$HOME/bd/site"; rm -rf "$HOME/bd/harness" "$HOME/bd/vm";
      find "$HOME/bd/site" -mindepth 1 -maxdepth 1 ! -name vendor -exec rm -rf {} +; tar -C "$HOME/bd" -xf -'
