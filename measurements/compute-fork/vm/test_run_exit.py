"""Tests for run.sh's exit status: python3 -I test_run_exit.py (run from vm/; needs bash).

run.sh starts a background sampler, then replaces its EXIT handler with one
that kills the sampler and stops the VM. After a normal end the sampler has
already been killed and reaped, so the handler's kill fails; under set -e that
failure used to turn every clean run's exit status into 1. These tests run
run.sh's own stop_vm and EXIT handler lines, taken from the file, in a bash
with run.sh's options, with the sampler already gone."""
import re
import subprocess
import unittest
from pathlib import Path

RUN_SH = (Path(__file__).resolve().parent.parent / "run.sh").read_text()
HANDLERS = re.findall(r"^trap '(.+)' EXIT$", RUN_SH, re.M)
STOP_VM = re.search(r"^stop_vm\(\) \{.*\}$", RUN_SH, re.M).group(0)


def run(handler, body):
    script = "\n".join([
        "set -euo pipefail",
        "started_here=0 VM=none",
        STOP_VM,
        "sleep 0 & sampler=$!",
        "kill $sampler 2>/dev/null || true; wait $sampler 2>/dev/null || true",  # as run.sh ends a run
        f"trap '{handler}' EXIT",
        body,
    ])
    return subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=30).returncode


class ExitHandler(unittest.TestCase):
    def test_run_sh_sets_the_sampler_handler(self):
        self.assertEqual(len(HANDLERS), 1, "run.sh should set exactly one EXIT handler that kills the sampler")
        self.assertIn("kill $sampler", HANDLERS[0])

    def test_a_clean_run_exits_0_although_the_sampler_has_already_exited(self):
        self.assertEqual(run(HANDLERS[0], "exit 0"), 0)

    def test_a_failing_run_still_exits_non_zero(self):
        self.assertEqual(run(HANDLERS[0], "false"), 1)
        self.assertEqual(run(HANDLERS[0], "exit 3"), 3)

    def test_the_handler_without_the_guard_is_caught(self):
        # The form that made every clean run exit 1: proves the test above can fail.
        self.assertEqual(run("kill $sampler 2>/dev/null; stop_vm", "exit 0"), 1)


if __name__ == "__main__":
    unittest.main()
