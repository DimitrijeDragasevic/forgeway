#!/usr/bin/env bash
# Reproduces the compute-fork measurement.
#
#   ./run.sh          full run, raw output to results/
#   ./run.sh --quick  every method once, output to quick-results/ (not committed)
#
# Creates the Lima VM mf-compute-fork from lima.yaml when it is missing,
# reuses it when it exists, and leaves it in the state it found it (a VM that
# was stopped is stopped again). Nothing is installed on the host: scripts are
# copied into the VM, and results are copied back out.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
VM=mf-compute-fork
GUEST_SRC=/tmp/mf-compute-fork
GUEST_OUT=/tmp/mf-compute-fork-out

QUICK=
case ${1:-} in
  "") OUTDIR=$HERE/results ;;
  --quick) QUICK=--quick OUTDIR=$HERE/quick-results ;;
  *) echo "usage: $0 [--quick]" >&2; exit 2 ;;
esac

command -v limactl >/dev/null || { echo "limactl not found: install Lima first" >&2; exit 1; }
vm() { limactl shell --workdir / "$VM" -- "$@"; }

status=$(limactl list --format '{{.Status}}' "$VM" 2>/dev/null || true)
if [[ -z $status ]]; then
  echo "[run] creating VM $VM"
  limactl create --name "$VM" --tty=false "$HERE/lima.yaml"
  status=Stopped
fi
started_here=0
if [[ $status != Running ]]; then
  echo "[run] starting VM $VM"
  limactl start --tty=false "$VM" >/dev/null 2>&1
  started_here=1
fi
stop_vm() { ((started_here)) && { echo "[run] stopping VM $VM"; limactl stop "$VM" >/dev/null 2>&1; }; true; }
trap stop_vm EXIT

vm sudo rm -rf "$GUEST_SRC" "$GUEST_OUT"
vm mkdir -p "$GUEST_SRC" "$GUEST_OUT"
limactl copy -r "$HERE/vm" "$HERE/src" "$VM:$GUEST_SRC/"

echo "[run] setup inside the VM"
vm sudo bash "$GUEST_SRC/vm/setup.sh"

rm -rf "$OUTDIR"
mkdir -p "$OUTDIR"
echo "[run] measuring (log: ${OUTDIR#$HERE/}/measure.log)"
rc=0
vm sudo bash "$GUEST_SRC/vm/measure.sh" --out "$GUEST_OUT" $QUICK 2>&1 | tee "$OUTDIR/measure.log" || rc=$?

{
  echo "host: $(sysctl -n machdep.cpu.brand_string), macOS $(sw_vers -productVersion), $(limactl --version)"
  vm sudo bash "$GUEST_SRC/vm/versions.sh"
} >"$OUTDIR/versions.txt"
vm sudo python3 "$GUEST_SRC/vm/summarize.py" "$GUEST_OUT" >/dev/null || rc=1
for f in samples.jsonl summary.json summary.md; do
  limactl copy "$VM:$GUEST_OUT/$f" "$OUTDIR/$f"
done
echo "[run] results in ${OUTDIR#$HERE/}/ (summary.md); exit $rc"
exit "$rc"
