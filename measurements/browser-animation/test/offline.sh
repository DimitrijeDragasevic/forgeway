#!/usr/bin/env bash
# Usage: test/offline.sh [--node]
# Runs the slice's offline tests: the Node tests (checks, the driver against a stand-in browser, analyze and compare),
# then, on the host, test/pipe-guard.sh (no script pipes into grep -q), test/run-sim.sh (run.sh against stand-ins for
# limactl, pmset, caffeinate, ps, lsof, footprint, perl (the census clock), id, scutil and readlink, and the guest stand-ins of
# ../lib/guest-quiet-standins) and the tests of the census and guest-quiet helpers run.sh uses
# (../lib/test-vm-census.sh, ../lib/test-guest-quiet.py). --node runs the Node tests only
# (vm/measure.sh runs them so in the VM). No test starts a browser or a VM. Exits 1 if any test failed.
cd "$(dirname "$0")/.." || exit 1
fails=0
for t in test/checks.js test/run-one.js test/analyze-compare.js; do
  echo "== $t"
  node "$t" || { echo "FAILED: $t"; fails=$((fails + 1)); }
done
if [ "${1:-}" != --node ]; then
  echo "== test/pipe-guard.sh"
  bash test/pipe-guard.sh || { echo "FAILED: test/pipe-guard.sh"; fails=$((fails + 1)); }
  echo "== test/run-sim.sh"
  bash test/run-sim.sh || { echo "FAILED: test/run-sim.sh"; fails=$((fails + 1)); }
  echo "== ../lib/test-vm-census.sh"
  bash ../lib/test-vm-census.sh || { echo "FAILED: ../lib/test-vm-census.sh"; fails=$((fails + 1)); }
  echo "== ../lib/test-guest-quiet.py"
  python3 -I ../lib/test-guest-quiet.py || { echo "FAILED: ../lib/test-guest-quiet.py"; fails=$((fails + 1)); }
fi
echo "failures: $fails"; exit $((fails > 0))
