#!/usr/bin/env bash
# The slice's offline tests: the analysis checks (vm/test_analysis.py),
# run.sh's refusals and rejections (test/exits.sh), the guard against piping
# into grep -q (test/pipe-guard.sh) and the tests of the census helper run.sh
# uses (../lib/test-vm-census.sh). None starts a VM.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
rc=0
python3 -I "$here/vm/test_analysis.py" || rc=1
bash "$here/test/exits.sh" || rc=1
bash "$here/test/pipe-guard.sh" || rc=1
bash "$here/../lib/test-vm-census.sh" || rc=1
exit $rc
