"""Tests for summarize.py, run on a made-up samples.jsonl: python3 -I test_summarize.py (run from vm/).

What they pin: a copy with no answer stays in the tables and the run's summary
still succeeds; which copies count as without diagnostics; the slow share is
taken over those; the second ask of a failed copy is shown; the run's counts
reach the first paragraph."""
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SUMMARIZE = Path(__file__).resolve().parent / "summarize.py"
CONFIG = {"kind": "config", "started": "2026-11-24T00:00:00Z", "quick": True, "runs": 1, "series": 1, "copies": 4,
          "snapshot_reps": 1, "pcap_every": 10, "counter_target": 5, "verify_timeout_s": 30, "vm_cpus": 4}


def copy(k, first, mode="during", traced=False, pcap=False, **extra):
    r = {"kind": "copy", "method": "microvm", "build": "go", "variant": "warm", "run": 1, "series": 1, "copy": k,
         "probe_mode": mode, "traced": traced, "pcap": pcap, "missing_readings": [], "state_ok": first is not None,
         "first_response_ms": first, "cmd_exit_ms": 12.0, "failed_copy": False, "no_state_answer": False,
         "wedged": False, "net_drops": {"tap0_tx_dropped": 0, "tap0_qdisc_drops": 0, "arp_unresolved_discards": 0},
         "probe": {"first_response_from_cmd_start_ms": first, "attempts": 3, "max_inflight": 2, "refused": 0,
                   "timed_out": 0, "answered_attempt": 3, "answered_sent_ms": 4.0}}
    return r | extra


def summarize(rows):
    with tempfile.TemporaryDirectory() as d:
        (Path(d) / "samples.jsonl").write_text("".join(json.dumps(r) + "\n" for r in rows))
        p = subprocess.run([sys.executable, "-I", str(SUMMARIZE), d], capture_output=True, text=True)
        if p.returncode:
            raise AssertionError(p.stderr)
        return json.loads((Path(d) / "summary.json").read_text()), (Path(d) / "summary.md").read_text()


ROWS = [CONFIG,
        # a traced and captured copy, a traced copy, two without diagnostics, and one of those gave no answer
        copy(1, 2000.0, traced=True, pcap=True),
        copy(3, 300.0, traced=True),
        copy(2, 250.0),
        copy(4, None, failed_copy=True, no_state_answer=True,
             probe={"first_response_from_cmd_start_ms": None, "attempts": 900, "max_inflight": 60, "refused": 0,
                    "timed_out": 40}),
        copy(1, 240.0, mode="plain"),
        copy(2, 1000.0, mode="plain"),
        {"kind": "second_ask", "of": {"kind": "copy", "method": "microvm", "build": "go", "variant": "warm", "run": 1,
                                      "copy": 4, "probe_mode": "during", "series": 1},
         "timeout_s": 30, "state_answered": True, "state_correct": True, "verify_answered": True, "verify_ok": True},
        {"kind": "end", "finished": True, "failed_checks": 0, "failed_copies": 1,
         "failed_copies_by_kind": {"no_state_answer": 1, "wedged": 0},
         "missing_readings": {"thread_times": 2}, "missing_readings_total": 2, "pins_lost": 0, "clocks": {}}]


class Summarize(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.summ, cls.md = summarize(ROWS)

    def test_a_copy_with_no_answer_stays_in_the_tables_as_over_the_limit(self):
        c = self.summ["copies"]["microvm/go/during"]
        self.assertEqual((c["all"]["n"], c["all"]["max"]), (4, "over the limit"))
        self.assertIn("over the limit", self.md)
        s = self.summ["slow"]["microvm/go/copy/during"]
        self.assertEqual(s["no_answer"], 1)
        self.assertEqual(self.summ["state"]["microvm/go"]["no_state_answer"], 1)

    def test_without_diagnostics_leaves_out_traced_and_captured_copies(self):
        c = self.summ["copies"]["microvm/go/during"]["without_diagnostics"]
        self.assertEqual((c["n"], c["min"]), (2, 250.0))

    def test_the_slow_share_is_over_the_copies_without_diagnostics_with_the_traced_share_beside_it(self):
        s = self.summ["slow"]["microvm/go/copy/during"]
        self.assertEqual((s["without_diagnostics"]["n"], s["without_diagnostics"]["slow"]), (2, 1))
        self.assertEqual((s["traced"]["n"], s["traced"]["slow"]), (2, 1))
        # exactly 1,000 ms is slow
        self.assertEqual(self.summ["slow"]["microvm/go/copy/plain"]["without_diagnostics"]["slow"], 1)

    def test_the_three_sets_compare_plain_series_with_the_mixed_series(self):
        e = self.summ["diagnostics_effect"]
        self.assertEqual([e[k]["n"] for k in ("go/(a)", "go/(b)", "go/(c)")], [2, 2, 2])

    def test_a_failed_copy_is_listed_with_what_it_answered_when_asked_again(self):
        (f,) = self.summ["failed_copies"]
        self.assertTrue(f["second_ask"]["verify_answered"])
        rows = [line for line in self.md.splitlines() if line.startswith("| microvm | go | copy | during | 1 | 4 |")]
        # the slow-restores table and the failed-copies table
        self.assertEqual(len(rows), 2)
        self.assertTrue(rows[0].startswith("| microvm | go | copy | during | 1 | 4 | over the limit | 12.0 ms | 900 | - |"))
        self.assertIn("| /state | over the limit | 12 ms | yes, yes | yes, yes |", rows[1])

    def test_the_runs_counts_are_in_the_first_paragraph(self):
        first = self.md.split("\n\n")[1]
        self.assertIn("1 failed copies (no state answer 1, wedged 0", first)
        self.assertIn("2 missing diagnostic readings (thread times 2)", first)

    def test_a_run_without_an_end_record_is_summarised_and_says_so(self):
        _, md = summarize(ROWS[:-1])
        self.assertIn("The run did not finish", md)


if __name__ == "__main__":
    unittest.main()
