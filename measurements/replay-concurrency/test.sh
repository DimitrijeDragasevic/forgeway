#!/usr/bin/env bash
# The slice's offline tests: the analysis checks (vm/test_analysis.py) and
# run.sh's refusals and rejections (test/exits.sh). Neither starts a VM.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
rc=0
python3 -I "$here/vm/test_analysis.py" || rc=1
bash "$here/test/exits.sh" || rc=1
exit $rc
