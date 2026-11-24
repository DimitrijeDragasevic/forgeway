"""Tests for summarize.py, run on a made-up samples.jsonl: python3 -I test_summarize.py (run from vm/).

What they pin: a copy with no answer stays in the tables and the run's summary
still succeeds; which copies count as without diagnostics; the slow share is
taken over those; the second ask of a failed copy is shown; the run's counts
reach the first paragraph; the first table gives the samples that answered and
their count; the slow restore row and the re-hash times leave out what is not
a timed, answered sample; lost pins are left out of the pinned figures and
counted; a figure over too few copies says "not measured"."""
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

    def test_the_first_copy_cell_says_it_was_traced_and_captured_and_the_headline_is_the_plain_series(self):
        during = row(self.md, "Many copies", "| Firecracker | go | during |")
        self.assertTrue(during.split("|")[7].endswith("(traced, captured) "))
        self.assertFalse(during.split("|")[8].strip().endswith(")"))  # the 10th copy: none in this run
        h = self.summ["copies_headline"]["microvm/go"]
        self.assertEqual((h["probe"], h["all"]["n"], h["slow"]), ("plain", 2, 1))
        self.assertIn("Firecracker go: 620 ms", self.md)



def restore(k, first, variant="warm", **extra):
    return copy(k, first, kind="restore", variant=variant, verify_ok=first is not None, verify_ms=50.0) | extra


def row(md, section, start):
    """The one line of the section headed `## {section}...` that starts with `start`."""
    (body,) = [b for b in md.split("\n## ") if b.startswith(section)]
    (line,) = [l for l in body.splitlines() if l.startswith(start)]
    return line


PINS_AND_RESTORES = ROWS[:-1] + [
    # four timed restores: two answered, one answered /state and not /verify, one gave no answer; and the untimed
    # warm-up, slow
    restore(1, 100.0), restore(2, 120.0),
    restore(3, 130.0, wedged=True, failed_copy=True, verify_ok=False, verify_ms=30000.0),
    restore(4, None, no_state_answer=True, failed_copy=True, verify_ms=30000.0,
            probe={"first_response_from_cmd_start_ms": None, "attempts": 900, "max_inflight": 60, "refused": 0,
                   "timed_out": 40}),
    restore(0, 5000.0, variant="warmup"),
    # three pinned copies held their pin; the fourth, slow, lost it
    copy(1, 200.0, mode="pinned", pin_held=True), copy(2, 210.0, mode="pinned", pin_held=True),
    copy(3, 220.0, mode="pinned", pin_held=True), copy(4, 5000.0, mode="pinned", pin_held=False),
    ROWS[-1] | {"failed_copies": 3, "failed_copies_by_kind": {"no_state_answer": 2, "wedged": 1}, "pins_lost": 1}]


class PinsAndRestores(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.summ, cls.md = summarize(PINS_AND_RESTORES)

    def test_a_first_table_cell_with_a_restore_that_gave_no_answer_gives_those_that_answered_and_their_count(self):
        c = self.summ["timing"]["microvm/go"]["restore_warm"]
        self.assertEqual((c["n"], c["of"], c["max"]), (3, 4, 130.0))
        self.assertTrue(row(self.md, "Time from command", "| Firecracker | go |")
                        .endswith("| 120 ms [100–130] (n=3), 3 of 4 answered | not measured |"))

    def test_the_failed_copies_per_method_and_kind_are_in_the_first_paragraph(self):
        self.assertIn("per method and kind: microvm copy 1, microvm restore 2", self.md.split("\n\n")[1])

    def test_the_slow_restore_row_leaves_out_the_warm_up_restore(self):
        s = self.summ["slow"]["microvm/go/restore/during"]["without_diagnostics"]
        self.assertEqual((s["n"], s["slow"]), (4, 1))

    def test_the_rehash_time_leaves_out_restores_without_a_right_verify_answer_and_counts_them(self):
        line = row(self.md, "Where the time goes", "| Firecracker | go | /verify (re-hash 200 MiB) after restore |")
        self.assertTrue(line.split("|")[4].startswith(" 50.0 ms"))
        self.assertIn("; 2 left out, with no right answer to /verify", line)
        self.assertNotIn("30,000", line)

    def test_a_copy_whose_pin_did_not_hold_is_left_out_of_the_pinned_figures_and_counted(self):
        c = self.summ["copies"]["microvm/go/pinned"]
        self.assertEqual((c["all"]["n"], c["all"]["max"]), (3, 220.0))
        self.assertIn("| 4 (1 pins lost, left out) |", row(self.md, "Many copies", "| Firecracker | go | pinned |"))
        p = self.summ["pinned"]["go"]["pinned"]
        self.assertEqual((p["n"], p["slow"], p["pin_lost"]), (3, 0, 1))
        # the copy still counts in the state check
        self.assertEqual(self.summ["state"]["microvm/go"]["restored"], 15)

    def test_a_resolution_delay_with_fewer_than_half_of_the_traced_copies_readable_is_not_measured(self):
        # the during copies 1 and 3 are traced and carry no trace readings
        line = row(self.md, "Firecracker copies with the guest's neighbour entry pinned", "| go | during |")
        self.assertIn("| not measured (0 of 2 traced copies readable) |", line)

    def test_a_build_with_fewer_than_half_of_its_pins_held_is_not_measured_in_pinned_mode(self):
        rows = [r | {"pin_held": False} if r.get("probe_mode") == "pinned" and r["copy"] > 1 else r
                for r in PINS_AND_RESTORES]
        summ, md = summarize(rows)
        self.assertNotIn("microvm/go/pinned", summ["copies"])
        self.assertIn("| 4 | not measured (1 of 4 pins held) |", row(md, "Many copies", "| Firecracker | go | pinned |"))
        line = row(md, "Firecracker copies with the guest's neighbour entry pinned", "| go | pinned |")
        self.assertIn("not measured (1 of 4 pins held)", line)
        self.assertTrue(line.endswith("| 3 | - |"))


if __name__ == "__main__":
    unittest.main()
