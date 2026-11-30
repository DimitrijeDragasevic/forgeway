#!/usr/bin/env bash
# Offline tests of this slice, on the host, with stand-ins only: no VM,
# Firecracker or CRIU is started. Runs at low priority, so a measurement
# running on the same Mac is disturbed as little as possible.
#
#   bash test.sh
#
# The Python tests (checks, summary, lib.sh, run.sh under stand-ins), the
# static guard against a pipe into an early-exiting reader (vm/pipe-guard.sh), the tests of
# the census and guest-quiet helpers run.sh uses (../lib/test-vm-census.sh,
# ../lib/test-guest-quiet.py), then,
# when Go is installed, gofmt, go vet (for this OS and for linux/arm64, where
# the code runs) and go test of each Go module. test_run_sim.py needs the
# slice's files tracked by git (it copies them as run.sh does).
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
rc=0
for t in "$HERE"/vm/test_*.py; do
  echo "== ${t#"$HERE"/}"
  nice -n 10 python3 -I "$t" || rc=1
done
echo "== vm/pipe-guard.sh"
nice -n 10 bash "$HERE/vm/pipe-guard.sh" || rc=1
echo "== ../lib/test-vm-census.sh"
nice -n 10 bash "$HERE/../lib/test-vm-census.sh" || rc=1
echo "== ../lib/test-guest-quiet.py"
nice -n 10 python3 -I "$HERE/../lib/test-guest-quiet.py" || rc=1
if command -v go >/dev/null; then
  export GOTOOLCHAIN=local
  for m in "$HERE"/src/*/; do
    echo "== ${m#"$HERE"/}"
    (
      cd "$m"
      bad=$(gofmt -l .)
      [[ -z $bad ]] || { echo "gofmt: $bad"; exit 1; }
      nice -n 10 go vet ./...
      GOOS=linux GOARCH=arm64 nice -n 10 go vet ./...
      nice -n 10 go test -count=1 ./...
    ) || rc=1
  done
else
  echo "== go not installed: the Go tests did not run"
fi
((rc == 0)) && echo "== all passed" || echo "== FAILED"
exit "$rc"
