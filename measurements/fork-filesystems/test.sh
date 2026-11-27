#!/usr/bin/env bash
# The slice's offline tests: the parsers of the tools' output (vm/test_figures.py),
# the making and checking of the filesystems (vm/test_filesystems.py), the
# settling and reading of them (vm/test_fs.py), the bench's units and the run's
# checks on a simulated run (vm/test_bench.py), the bench's main end to end with
# only the operating system stood in for (vm/test_main.py), run.sh's refusals
# and rejections (test/exits.sh), the guard that Python run as root in the VM
# writes no bytecode (test/root-bytecode.sh) and the tests of the census helper
# run.sh uses (../lib/test-vm-census.sh). None starts a VM or runs a command as root.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
rc=0
for t in test_figures test_filesystems test_fs test_bench test_main; do
  python3 -I "$here/vm/$t.py" || rc=1
done
bash "$here/test/exits.sh" || rc=1
bash "$here/test/root-bytecode.sh" || rc=1
bash "$here/../lib/test-vm-census.sh" || rc=1
exit $rc
