#!/usr/bin/env bash
# Builds the restore diagnostic's uffd handler (README.md, Stage B's restore diagnostic)
# in a throwaway Lima VM, mf-uffd-build, copies the handler and its Cargo.lock to OUT,
# and deletes the VM, also when the build fails. Nothing is installed on the host and
# no host folder is mounted in the VM. FC_SRC is Firecracker v1.18.0's source tarball
# (its sha256 is checked in the VM).
# usage: build.sh FC_SRC OUT
set -euo pipefail
FC_SRC=${1:?usage: build.sh FC_SRC OUT}
OUT=${2:?usage: build.sh FC_SRC OUT}
HERE=$(cd "$(dirname "$0")" && pwd)
VM=mf-uffd-build
IN=/tmp/mfu-in

command -v limactl >/dev/null || { echo "limactl not found" >&2; exit 1; }
# Whether the build VM is listed; the list is read whole (no pipe into a reader that stops early).
listed() { local names; names=$(limactl list --format '{{.Name}}' 2>/dev/null || true); [[ $'\n'$names$'\n' == *$'\n'"$VM"$'\n'* ]]; }
if listed; then
  echo "$VM exists already; delete it first: limactl delete --force $VM" >&2; exit 1
fi
mkdir -p "$OUT"
cleanup() { limactl delete --force "$VM" >/dev/null 2>&1 || true; }
trap cleanup EXIT
limactl create --name "$VM" --tty=false "$HERE/lima-build.yaml"
limactl start --tty=false --timeout 10m "$VM"
echo "MFU build VM started"
limactl shell --workdir / "$VM" -- mkdir -p "$IN"
files=("$FC_SRC" "$HERE/no-populate.patch" "$HERE/Cargo.toml" "$HERE/build-in-vm.sh")
[[ -e $HERE/Cargo.lock ]] && files+=("$HERE/Cargo.lock")
for f in "${files[@]}"; do
  name=${f##*/}; [[ $f == "$FC_SRC" ]] && name=fc.tar.gz
  limactl copy "$f" "$VM:$IN/$name"
done
limactl shell --workdir / "$VM" -- sudo bash "$IN/build-in-vm.sh" "$IN"
limactl copy "$VM:/build/out/mf-uffd-handler" "$OUT/mf-uffd-handler"
limactl copy "$VM:/build/out/Cargo.lock" "$OUT/Cargo.lock"
echo "MFU copied out: handler sha256 $(shasum -a 256 "$OUT/mf-uffd-handler" | cut -d' ' -f1)"
cleanup
trap - EXIT
if listed; then echo "MFU $VM still listed" >&2; exit 1; fi
echo "MFU $VM deleted"
