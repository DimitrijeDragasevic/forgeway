#!/usr/bin/env bash
# Runs on the HOST. Usage: vm/sync.sh [--list]
# Pipes the slice's sources into the VM (no mounts are used): the files under site/, harness/, test/ and vm/ that git
# tracks or would track (git ls-files: committed, staged or untracked, never ignored), so that what the VM runs is what
# run.sh hashes. The VM's copies of harness/, test/, vm/ and the site's own files are cleared first, so a file deleted
# here does not survive there; site/vendor/ (fetched by provision.sh) is kept. --list prints the file list and exits.
set -euo pipefail
HERE="$(cd "$(dirname "$0")/.." && pwd)"
VM=mf-browser-determinism
# a tracked file deleted in the working tree is listed by git but no longer exists
list() { git -C "$HERE" ls-files -co --exclude-standard -- site harness test vm | while IFS= read -r f; do [ -f "$HERE/$f" ] && echo "$f"; done | LC_ALL=C sort -u; }
if [ "${1:-}" = --list ]; then list; exit 0; fi
list | COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata -C "$HERE" -cf - -T - \
  | limactl shell "$VM" -- bash -c 'set -e; mkdir -p "$HOME/bd/site"; rm -rf "$HOME/bd/harness" "$HOME/bd/test" "$HOME/bd/vm";
      find "$HOME/bd/site" -mindepth 1 -maxdepth 1 ! -name vendor -exec rm -rf {} +; tar -C "$HOME/bd" -xf -'
