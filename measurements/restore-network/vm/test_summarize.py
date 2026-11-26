"""summarize.py's exit code is what run.sh accepts or rejects a run by: 0 for a
run that passes every check, 1 for one that does not, and 1 for a samples
file that is not all JSON. Each is run as run.sh runs it, as a program."""
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import fixtures as fx  # noqa: E402

SUMMARIZE = Path(__file__).resolve().parent / "summarize.py"


def run(records, extra=""):
    with tempfile.TemporaryDirectory() as d:
        out = Path(d)
        (out / "samples.jsonl").write_text("".join(json.dumps(r) + "\n" for r in records) + extra)
        p = subprocess.run([sys.executable, "-I", str(SUMMARIZE), str(out)], capture_output=True, text=True)
        summary = json.loads((out / "summary.json").read_text()) if (out / "summary.json").exists() else None
        md = (out / "summary.md").read_text() if (out / "summary.md").exists() else ""
        return p, summary, md


class Summarize(unittest.TestCase):
    def test_a_valid_run_exits_0_with_its_tables_and_counts(self):
        p, s, md = run(fx.run())
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(s["counts"], {"failed_checks": 0, "missing_readings": 0, "failed_copies": 0})
        self.assertEqual(s["tcp"]["dbext retry"]["outcomes"], {"remedy_ok": 2})
        self.assertEqual(s["network"]["single cold"]["total_ms"]["n"], 2)
        self.assertIn("| dbext stale | reset x2 |", md)

    def test_a_failed_check_exits_1_and_is_listed(self):
        recs = fx.run()
        fx.find(recs, kind="mptcp", variant="off")["godebug_env"] = ""
        p, s, md = run(recs)
        self.assertEqual(p.returncode, 1)
        self.assertEqual(s["counts"]["failed_checks"], 1)
        self.assertIn("not multipathtcp=0", md)

    def test_a_line_that_is_not_json_exits_1(self):
        p, s, _ = run(fx.run(), extra="{truncated\n")
        self.assertEqual(p.returncode, 1)
        self.assertIn("samples.jsonl line", s["failed_checks"][0])

    def test_a_failed_copy_alone_does_not_reject_the_run(self):
        recs = fx.run()
        fx.find(recs, kind="restore", group="series", mode="pool", copy=2)["probe"] = {"ok": False, "error": "x"}
        p, s, _ = run(recs)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(s["counts"]["failed_copies"], 1)


if __name__ == "__main__":
    unittest.main()
