"""The plot: x is the achieved load, a copy that did not answer is still
drawn, the y axis is logarithmic, and each step's median is its copies'."""
import re
import sys
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import checks  # noqa: E402
import fixtures as fx  # noqa: E402
import plot  # noqa: E402

NS = "{http://www.w3.org/2000/svg}"


def points(recs, fig="first"):
    _, rows = checks.analyse(recs)
    return plot.points_from(rows["restore"], fig)


def vcpu(r):
    return next(t for t in r["probe"]["threads_at_first_answer"]["threads"] if t["thread"] == "fc_vcpu 0")


def remake(recs, arm, step, during):
    plan = fx.find(recs, kind="plan")
    kinds = ("machines", "load_start", "load_read", "load_stop", "cache", "host_cpu")
    keep = [r for r in recs if not (r.get("kind") in kinds and r.get("arm") == arm and r.get("step") == step)]
    return keep + fx.step_records(plan, arm, step, 1, during=during)


class Points(unittest.TestCase):
    def setUp(self):
        self.recs = fx.run()

    def test_x_is_the_achieved_load_not_the_requested_step(self):
        pts = points(remake(self.recs, "invm", "cpu-4", during=0.5))
        xs = {round(p["x"], 2) for p in pts if p["panel"] == "invm-cpu" and p["step"] == "cpu-4"}
        self.assertEqual(xs, {2.0})

    def test_the_warm_up_copy_is_left_out_and_each_planned_copy_is_in(self):
        pts = points(self.recs)
        self.assertEqual(len([p for p in pts if p["panel"] != "invm-mem" or p["step"] != "none"]), 7 * 2)
        self.assertNotIn("warmup", {p["step"] for p in pts} | {p.get("arm") for p in pts})

    def test_the_in_vm_baseline_is_also_on_the_memory_panel_at_its_memory_in_use(self):
        pts = [p for p in points(self.recs) if p["step"] == "none" and p["panel"] == "invm-mem"]
        self.assertEqual(len(pts), 2)
        self.assertAlmostEqual(pts[0]["x"], 25.0)  # 1 - 3,000,000 / 4,000,000 kB

    def test_a_copy_that_did_not_answer_is_a_point_without_a_time(self):
        r = fx.find(self.recs, kind="restore", arm="beside", step="cpu-8", copy=2)
        self.recs.append(fx.unanswered(r))
        p = next(p for p in points(self.recs) if p["step"] == "cpu-8" and p["copy"] == 2)
        self.assertIsNone(p["y"])
        self.assertIsNotNone(p["x"])

    def test_the_wait_plot_has_each_copys_vcpu_wait_and_leaves_out_copies_without_one(self):
        r1 = fx.find(self.recs, kind="restore", arm="beside", step="cpu-8", copy=1)
        r2 = fx.find(self.recs, kind="restore", arm="beside", step="cpu-8", copy=2)
        vcpu(r1)["runqueue_wait_ms"] = 42.0
        self.recs.append(fx.unanswered(r2))
        pts = [p for p in points(self.recs, "wait") if p["step"] == "cpu-8"]
        self.assertEqual([(p["copy"], p["y"]) for p in pts], [(1, 42.0)])
        del r1["probe"]["threads_at_first_answer"]
        self.assertEqual([p for p in points(self.recs, "wait") if p["step"] == "cpu-8"], [])


class Medians(unittest.TestCase):
    def test_a_steps_median_is_over_its_answered_copies_and_steps_go_in_order_of_achieved_load(self):
        pts = [{"step": "cpu-2", "x": 2.1, "y": 30}, {"step": "cpu-2", "x": 1.9, "y": 10},
               {"step": "cpu-2", "x": 2.0, "y": None}, {"step": "cpu-1", "x": 1.0, "y": 5}]
        self.assertEqual(plot.medians(pts), [(1.0, 5, "cpu-1", 1), (2.0, 20.0, "cpu-2", 2)])

    def test_a_step_with_no_answer_has_no_median(self):
        self.assertEqual(plot.medians([{"step": "cpu-4", "x": 4.0, "y": None}]), [])


class Svg(unittest.TestCase):
    def setUp(self):
        self.recs = fx.run()

    def render(self):
        return ET.fromstring(plot.svg(points(self.recs), "test"))

    def test_a_copy_that_did_not_answer_is_drawn_as_a_cross(self):
        r = fx.find(self.recs, kind="restore", arm="beside", step="cpu-8", copy=2)
        self.recs.append(fx.unanswered(r))
        crosses = [g for g in self.render().iter(f"{NS}g") if g.get("class") == "none"]
        self.assertEqual([g.get("data-copy") for g in crosses], ["cpu-8/1/2"])
        self.assertIn("no answer", crosses[0].find(f"{NS}title").text)

    def test_every_copy_and_median_is_drawn_with_a_tooltip(self):
        root = self.render()
        copies = [c for c in root.iter(f"{NS}circle") if c.get("class") == "copy" and c.get("data-copy")]
        meds = [m for m in root.iter(f"{NS}path") if m.get("class") == "median" and m.get("data-step")]
        self.assertEqual(len(copies), 7 * 2 + 2)  # every planned copy, and the baseline again on the memory panel
        self.assertEqual(len(meds), 7 + 1)
        self.assertTrue(all(m.find(f"{NS}title") is not None for m in copies + meds))

    def test_the_y_axis_is_logarithmic_and_covers_the_slow_line(self):
        ticks = {}
        for t in self.render().iter(f"{NS}text"):
            if t.get("class") == "tick" and t.get("text-anchor") == "end":
                ticks.setdefault(t.text, float(t.get("y")))
        self.assertIn("1k", ticks)
        y10, y100, y1k = ticks["10"], ticks["100"], ticks["1k"]
        self.assertAlmostEqual(y10 - y100, y100 - y1k, places=0)

    def test_the_y_range_reaches_past_the_slowest_answer(self):
        self.assertEqual(plot.y_range([20, 40]), (10.0, 3000.0))
        self.assertEqual(plot.y_range([4, 2500]), (1.0, 3000.0))
        self.assertEqual(plot.y_range([20, 2900]), (10.0, 10000.0))

    def test_the_wait_plot_has_no_slow_line_and_draws_a_zero_wait_at_its_floor(self):
        r = fx.find(self.recs, kind="restore", arm="invm", step="cpu-4", copy=1)
        vcpu(r)["runqueue_wait_ms"] = 0.0
        root = ET.fromstring(plot.svg(points(self.recs, "wait"), "test", "wait"))
        self.assertEqual([x for x in root.iter(f"{NS}line") if x.get("class") == "slow"], [])
        ticks = {t.text: float(t.get("y")) for t in root.iter(f"{NS}text")
                 if t.get("class") == "tick" and t.get("text-anchor") == "end"}
        dot = next(c for c in root.iter(f"{NS}circle") if c.get("data-copy") == "cpu-4/1/1")
        self.assertAlmostEqual(float(dot.get("cy")), ticks["0.01"] - 4, places=0)  # a tick label sits 4 below its line
        self.assertEqual(plot.y_range([0.0, 0.5], None, 0.01), (0.01, 1.0))

    def test_a_run_with_one_panel_draws_only_that_panel(self):
        pts = [p for p in points(self.recs) if p["panel"] == "beside-cpu"]
        out = plot.svg(pts)
        self.assertEqual(re.findall(r'class="title"[^>]*>([^<]*)<', out), ["Load in VMs beside it: CPU"])


if __name__ == "__main__":
    unittest.main()
