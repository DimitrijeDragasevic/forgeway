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
        self.assertEqual(s["counts"], {"failed_checks": 0, "missing_readings": 0, "failed_copies": 0,
                                       "lost_pins": 0})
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
        recs.append(fx.unanswered(fx.find(recs, kind="restore", group="series", mode="pool", copy=2)))
        p, s, _ = run(recs)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(s["counts"]["failed_copies"], 1)

    def test_failed_copies_are_counted_on_their_modes_row(self):
        # A mode whose copies hang must not look as fast as the other with
        # fewer samples: its row says how many did not answer, and how many
        # answered when asked again.
        recs = fx.run(runs=3)
        singles = [r for r in recs if r.get("kind") == "restore" and r.get("group") == "single"
                   and r.get("mode") == "cold"]
        recs.append(fx.unanswered(singles[0], body=dict(fx.STATE)))
        recs.append(fx.unanswered(singles[1]))
        p, s, md = run(recs)
        self.assertEqual(p.returncode, 0, p.stderr)
        cold, pool = s["network"]["single cold"], s["network"]["single pool"]
        self.assertEqual((cold["failed_copies"], cold["answered_when_asked_again"], cold["total_ms"]["n"]), (2, 1, 1))
        self.assertEqual((pool["failed_copies"], pool["total_ms"]["n"]), (0, 3))
        # columns: series cold, series pool, single cold, single pool
        self.assertIn("| failed copies (no answer; answered when asked again) | 0 (0) | 0 (0) | 2 (1) | 0 (0) |", md)

    def test_a_mode_whose_every_copy_failed_still_has_its_row(self):
        recs = fx.run(runs=1)
        recs.append(fx.unanswered(fx.find(recs, kind="restore", group="single", mode="pool")))
        _, s, _ = run(recs)
        self.assertEqual(s["network"]["single pool"]["failed_copies"], 1)
        self.assertIsNone(s["network"]["single pool"]["total_ms"])

    def test_lost_pins_are_counted_and_listed(self):
        recs = fx.run()
        fx.find(recs, kind="restore", group="single", mode="cold")["pin_held"] = False
        p, s, md = run(recs)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(s["counts"]["lost_pins"], 1)
        self.assertIn("### Lost pins", md)

    def test_a_mode_gap_with_too_few_copies_is_listed_as_a_note_and_does_not_reject_the_run(self):
        recs = fx.run(runs=1)  # a quick run's one single restore per mode
        fx.find(recs, kind="restore", group="single", mode="cold")["probe"]["first_response_mono_ns"] += 1000 * fx.MS
        p, s, md = run(recs)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(len(s["notes"]), 1)
        self.assertIn("### Notes\n\n- network single: snapshot loaded to first answer", md)


if __name__ == "__main__":
    unittest.main()
