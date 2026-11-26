"""summarize.py on whole runs (fixtures): the files it writes, its exit code,
and how copies are counted into the per-step table."""
import contextlib
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import fixtures as fx  # noqa: E402
import summarize  # noqa: E402

# The records measure.sh writes to samples.jsonl; run.sh writes the rest to load.jsonl.
MEASURE_KINDS = {"config", "snapshot", "restore", "second_ask", "series", "end"}


class Main(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.out = Path(self.tmp.name)
        self.recs = fx.run()

    def tearDown(self):
        self.tmp.cleanup()

    def write(self, recs=None, load=True, extra=""):
        recs = self.recs if recs is None else recs
        lines = lambda keep: "".join(json.dumps(r) + "\n" for r in recs if keep(r.get("kind") in MEASURE_KINDS))
        (self.out / "samples.jsonl").write_text(lines(lambda m: m) + extra)
        if load:
            (self.out / "load.jsonl").write_text(lines(lambda m: not m))

    def main(self):
        so, se = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(so), contextlib.redirect_stderr(se):
            rc = summarize.main(["summarize.py", str(self.out)])
        return rc, so.getvalue(), se.getvalue()

    def summary(self):
        return json.loads((self.out / "summary.json").read_text())

    def test_a_valid_run_writes_its_summary_and_plot_and_exits_0(self):
        self.write()
        rc, so, _ = self.main()
        self.assertEqual(rc, 0)
        self.assertEqual(so.strip(), "failed checks 0, missing readings 0, failed copies 0, slow copies 0, "
                                     "off target 0, lost pins 0")
        for name in ("summary.json", "summary.md", *summarize.PLOTS.values()):
            self.assertTrue((self.out / name).stat().st_size > 0, name)
        s = self.summary()
        self.assertEqual(set(s["steps"]), {"invm none", "invm cpu-1", "invm cpu-4", "invm mem-40",
                                           "beside none", "beside cpu-4", "beside cpu-8"})
        self.assertAlmostEqual(s["steps"]["invm cpu-4"]["achieved"]["median"], 4.0, places=2)
        self.assertEqual(s["steps"]["beside cpu-8"]["copies"], 2)
        b8 = s["steps"]["beside cpu-8"]
        self.assertEqual((b8["host_busy_pct"]["median"], b8["cache_min_frac"]["median"]), (30.0, 1.0))
        self.assertEqual(s["calibration"]["mf-restore-load-1"], {"rate": 1000.0, "drift": 0.0})

    def test_a_failed_check_exits_1_and_is_printed(self):
        self.write([r for r in self.recs if r.get("kind") != "end"])
        rc, _, se = self.main()
        self.assertEqual(rc, 1)
        self.assertIn("FAILED: ", se)
        self.assertEqual(self.summary()["counts"]["failed_checks"], len(self.summary()["failed_checks"]))

    def test_a_missing_load_file_is_a_failed_check(self):
        self.write(load=False)
        rc, _, _ = self.main()
        self.assertEqual(rc, 1)
        self.assertIn("load.jsonl: missing", self.summary()["failed_checks"])

    def test_a_line_that_is_not_json_is_a_failed_check(self):
        self.write(extra="{truncated\n")
        rc, _, _ = self.main()
        self.assertEqual(rc, 1)
        self.assertTrue(any("samples.jsonl line" in x for x in self.summary()["failed_checks"]))


class Counting(unittest.TestCase):
    def setUp(self):
        self.recs = fx.run()

    def test_an_unanswered_copy_is_failed_and_slow_and_left_out_of_the_times(self):
        r = fx.find(self.recs, kind="restore", arm="invm", step="cpu-1", copy=1)
        self.recs.append(fx.unanswered(r))
        s, _ = summarize.summarize(self.recs)
        st = s["steps"]["invm cpu-1"]
        self.assertEqual((st["copies"], st["failed_copies"], st["slow_copies"], st["total_ms"]["n"]), (2, 1, 1, 1))
        self.assertEqual((s["counts"]["failed_copies"], s["counts"]["slow_copies"]), (1, 1))

    def test_the_warm_up_copy_is_not_counted_in_any_step(self):
        s, _ = summarize.summarize(self.recs)
        self.assertEqual(sum(v["copies"] for v in s["steps"].values()), 7 * 2)

    def test_the_markdown_has_one_column_per_planned_step_and_no_work_rate_row_for_the_in_vm_arm(self):
        s, _ = summarize.summarize(self.recs)
        md = summarize.markdown(s)
        invm = md.split("## Load in the restore VM")[1].split("## Load in VMs beside")[0]
        beside = md.split("## Load in VMs beside the restore VM")[1].split("## Checks")[0]
        self.assertIn("| figure | none | cpu-1 | cpu-4 | mem-40 |", invm)
        self.assertNotIn("host cores the load's work came to", invm)
        self.assertIn("host cores the load's work came to", beside)
        self.assertIn("| achieved demand: load VMs' busy vCPUs (plotted) |", beside)
        self.assertNotIn("achieved demand", invm)
        self.assertIn("14 cores, 10 performance and 4 efficiency", md)

    def test_copies_over_each_wait_line_are_counted_and_shared_among_the_copies_read(self):
        # cpu-1 has 2 repeats' worth of copies here: waits 5, 150, 10 (at the
        # line, not over it) and one copy whose reading is missing.
        recs = fx.run(reps=2)
        waits = {(1, 1): 5.0, (1, 2): 150.0, (2, 1): 10.0, (2, 2): None}
        for (rep_n, k), w in waits.items():
            r = fx.find(recs, kind="restore", arm="invm", step="cpu-1", rep=rep_n, copy=k)
            if w is None:
                del r["probe"]["threads_at_first_answer"]
            else:
                next(t for t in r["probe"]["threads_at_first_answer"]["threads"]
                     if t["thread"] == "fc_vcpu 0")["runqueue_wait_ms"] = w
        s, pts = summarize.summarize(recs)
        st = s["steps"]["invm cpu-1"]
        self.assertEqual((st["wait_read"], st["wait_over_1ms"], st["wait_over_10ms"], st["wait_over_100ms"]),
                         (3, 3, 1, 1))
        self.assertAlmostEqual(st["wait_over_10ms_share"], 1 / 3)
        self.assertIn("| copies with a vCPU wait over 10 ms (share of those read) | 0 (0%) | 1 (33%) |",
                      summarize.markdown(s))
        self.assertEqual(sorted(p["y"] for p in pts["wait"] if p["step"] == "cpu-1"), [5.0, 10.0, 150.0])

    def test_a_step_without_a_wait_reading_has_no_share(self):
        for r in self.recs:
            if r.get("kind") == "restore" and r.get("step") == "cpu-4" and r.get("arm") == "invm":
                del r["probe"]["threads_at_first_answer"]
        s, _ = summarize.summarize(self.recs)
        st = s["steps"]["invm cpu-4"]
        self.assertEqual((st["wait_read"], st["wait_over_1ms_share"]), (0, None))
        self.assertIn("0 (-)", summarize.markdown(s))


if __name__ == "__main__":
    unittest.main()
