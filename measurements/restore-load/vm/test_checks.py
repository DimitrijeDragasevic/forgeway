"""Each check in checks.py, shown catching its bad case. A valid run (fixtures)
passes everything; each test spoils one field and asserts that the check
which must catch it does, and that what is a finding (a slow copy, a load
pushed off target by the series) is counted, not failed."""
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import checks  # noqa: E402
import fixtures as fx  # noqa: E402

VM, L1, L2 = fx.RESTORE_VM, fx.LOAD_VMS[0], fx.LOAD_VMS[1]


def read_of(recs, arm, step, at, vm):
    return fx.find(recs, kind="load_read", arm=arm, step=step, at=at, vm=vm)["out"]


def with_step(recs, arm, step, during):
    """recs with one step's load.jsonl records remade: each worker achieved
    `during` vCPUs while the series ran."""
    plan = fx.find(recs, kind="plan")
    kinds = ("machines", "load_start", "load_read", "load_stop")
    keep = [r for r in recs if not (r.get("kind") in kinds and r.get("arm") == arm and r.get("step") == step)]
    return keep + fx.step_records(plan, arm, step, 1, during=during)


class Base(unittest.TestCase):
    def setUp(self):
        self.recs = fx.run()

    def analyse(self, recs=None):
        return checks.analyse(self.recs if recs is None else recs)

    def assertFails(self, text, recs=None):
        rep, _ = self.analyse(recs)
        self.assertTrue(any(text in f for f in rep.failed), f"no failed check with {text!r} in {rep.failed}")

    def assertNotFailed(self, recs=None):
        rep, _ = self.analyse(recs)
        self.assertEqual(rep.failed, [])
        return rep

    def assertMissing(self, text):
        rep = self.assertNotFailed()
        self.assertTrue(any(text in m for m in rep.missing), f"no missing reading with {text!r} in {rep.missing}")


class ValidRun(Base):
    def test_a_complete_valid_run_passes_every_check(self):
        rep = self.assertNotFailed()
        self.assertEqual((rep.missing, rep.failed_copies, rep.slow_copies, rep.off_target, rep.lost_pins),
                         ([], [], [], [], []))


class RunRecords(Base):
    def test_no_plan_record_fails(self):
        self.assertFails("no plan record", [r for r in self.recs if r.get("kind") != "plan"])

    def test_no_end_record_fails(self):
        self.assertFails("no end record", [r for r in self.recs if r.get("kind") != "end"])

    def test_no_snapshot_record_fails(self):
        self.assertFails("no snapshot record", [r for r in self.recs if r.get("kind") != "snapshot"])

    def test_measure_sh_making_other_series_sizes_than_the_plan_fails(self):
        fx.find(self.recs, kind="config")["copies"] = 3
        self.assertFails("copies per series")

    def test_a_planned_step_the_arm_cannot_make_fails(self):
        fx.find(self.recs, kind="plan")["steps"]["beside"].append("cpu-12")  # 2 load VMs make at most 8
        self.assertFails("step cpu-12 cannot be made in the beside arm")

    def test_a_beside_arm_without_a_calibrated_work_rate_fails(self):
        self.assertFails("no work rate", [r for r in self.recs if r.get("kind") != "calibration"])

    def test_a_missing_series_record_fails(self):
        recs = [r for r in self.recs if not (r.get("kind") == "series" and r.get("step") == "cpu-1")]
        self.assertFails("step arm=invm step=cpu-1 rep=1: no series record", recs)

    def test_a_series_short_of_copies_fails(self):
        r = fx.find(self.recs, kind="restore", arm="beside", step="cpu-4", copy=2)
        self.assertFails("step arm=beside step=cpu-4 rep=1: 1 copies, 2 expected",
                         [x for x in self.recs if x is not r])

    def test_a_copy_of_a_step_the_plan_does_not_make_fails(self):
        self.recs.append(fx.restore("invm", "cpu-3", 1, 1))
        self.assertFails("a copy of a step the plan does not make")

    def test_a_series_record_without_readings_fails(self):
        fx.find(self.recs, kind="series", step="cpu-1")["after"] = None
        self.assertFails("the series record's /proc/stat readings are missing")

    def test_a_series_without_the_restore_vms_pressure_is_a_missing_reading(self):
        fx.find(self.recs, kind="series", step="cpu-1")["after"]["psi"]["memory"] = None
        self.assertMissing("the restore VM's memory pressure was not read")


class Host(Base):
    def notes(self, **host):
        fx.find(self.recs, kind="plan")["host"] |= host
        rep, _ = self.analyse()
        return " | ".join(rep.notes)

    def test_a_top_step_within_the_hosts_cores_is_reported_as_not_oversubscribing(self):
        # 8 load vCPUs + the restore VM's 4 = 12 on 14 cores.
        self.assertIn("12 in all, on a host with 14 cores", self.notes(ncpu=14))
        self.assertIn("cannot oversubscribe the host", self.notes(ncpu=14))

    def test_a_top_step_beyond_the_hosts_cores_is_reported_as_oversubscribing(self):
        self.assertIn("oversubscribes the host by 4", self.notes(ncpu=8, perflevel0_logicalcpu=4))

    def test_a_top_step_beyond_the_performance_cores_is_reported(self):
        self.assertIn("exceed the 10 performance cores", self.notes(perflevel0_logicalcpu=10))
        self.assertNotIn("performance cores;", self.notes(perflevel0_logicalcpu=12))

    def test_an_unread_host_core_count_is_a_missing_reading(self):
        fx.find(self.recs, kind="plan")["host"]["ncpu"] = None
        self.assertMissing("hw.ncpu")


class Machines(Base):
    def lines(self, arm="invm", step="cpu-1", at="before"):
        return fx.find(self.recs, kind="machines", arm=arm, step=step, at=at)

    def test_another_mf_machine_running_in_a_step_fails_a_full_run(self):
        self.lines()["lines"].insert(0, "mf-compute-fork Running vz aarch64 cpus=4 memory=4GiB")
        self.assertFails("other Lima machines were running: ['mf-compute-fork']")

    def test_a_machine_not_named_mf_running_in_a_step_fails_a_full_run(self):
        self.lines(at="after")["lines"][-1] = "other Lima machines (not named mf-*): 2, of which 1 Running"
        self.assertFails("other Lima machines were running: ['1 not named mf-*']")

    def test_other_machines_that_are_stopped_pass(self):
        self.lines()["lines"][-1] = "other Lima machines (not named mf-*): 2, of which 0 Running"
        self.lines()["lines"].insert(0, "mf-compute-fork Stopped vz aarch64 cpus=4 memory=4GiB")
        self.assertNotFailed()

    def test_another_machine_in_a_quick_run_is_a_note_not_a_failure(self):
        fx.find(self.recs, kind="plan")["quick"] = True
        self.lines()["lines"].insert(0, "mf-compute-fork Running vz aarch64 cpus=4 memory=4GiB")
        rep = self.assertNotFailed()
        self.assertTrue(any("mf-compute-fork" in n for n in rep.notes), rep.notes)

    def test_a_load_vm_running_during_the_in_vm_arm_fails(self):
        self.lines()["lines"].insert(0, f"{L1} Running vz aarch64 cpus=4 memory=1GiB")
        self.assertFails(f"load VMs ['{L1}'] were running during the in-VM arm")

    def test_a_steps_load_vm_not_running_in_the_beside_arm_fails(self):
        rec = self.lines("beside", "cpu-8")
        rec["lines"] = [x for x in rec["lines"] if not x.startswith(L2)]
        self.assertFails(f"the step's load VMs ['{L2}'] were not running")

    def test_an_unreadable_machine_list_fails_a_full_run(self):
        self.lines()["lines"] = None
        self.assertFails("Lima's machine list could not be read")

    def test_a_step_without_its_machine_list_fails(self):
        r = self.lines(at="after")
        self.assertFails("0 machine lists after the step", [x for x in self.recs if x is not r])


class Load(Base):
    def test_a_missing_load_reading_fails(self):
        r = fx.find(self.recs, kind="load_read", arm="beside", step="cpu-4", at="settled", vm=L2)
        self.assertFails(f"no settled reading of {L2}", [x for x in self.recs if x is not r])

    def test_a_load_without_its_start_record_fails(self):
        r = fx.find(self.recs, kind="load_start", step="cpu-4", arm="invm")
        self.assertFails(f"no record of the load starting in {VM}", [x for x in self.recs if x is not r])

    def test_a_load_without_its_stop_record_fails(self):
        r = fx.find(self.recs, kind="load_stop", step="cpu-4", arm="beside")
        self.assertFails(f"no record of the load stopping in {L1}", [x for x in self.recs if x is not r])

    def test_load_processes_that_outlive_the_stop_fail(self):
        fx.find(self.recs, kind="load_stop", step="mem-40")["out"]["still_alive"] = [200]
        self.assertFails("outlived load.py stop")

    def test_a_step_without_load_that_shows_one_fails(self):
        read_of(self.recs, "invm", "none", "end", VM)["load"] = fx.load_json(cpu=1)
        self.assertFails(f"{VM} holds a load at end, which this step does not start")

    def test_a_load_vm_the_step_does_not_load_holding_a_load_fails(self):
        read_of(self.recs, "beside", "cpu-4", "settled", L2)["load"] = fx.load_json(cpu=4)
        self.assertFails(f"{L2} holds a load at settled")

    def test_a_target_vm_without_its_load_fails(self):
        read_of(self.recs, "beside", "cpu-8", "settled", L2)["load"] = None
        self.assertFails(f"{L2} holds no load at settled")

    def test_a_load_of_another_size_than_its_step_fails(self):
        read_of(self.recs, "invm", "cpu-4", "end", VM)["load"]["cpu"] = 3
        self.assertFails("load is 3 workers and 0% memory, not step cpu-4")

    def test_a_worker_dead_at_the_settled_reading_fails(self):
        read_of(self.recs, "invm", "cpu-1", "settled", VM)["workers"][0]["alive"] = False
        self.assertFails("load processes [100] in mf-restore-load were dead at settled")

    def test_a_hog_dead_at_the_end_reading_fails(self):
        read_of(self.recs, "invm", "mem-40", "end", VM)["hog"]["alive"] = False
        self.assertFails("load processes [200] in mf-restore-load were dead at end")

    def test_a_busy_load_vm_without_load_fails(self):
        r = read_of(self.recs, "beside", "cpu-4", "settled", L2)
        r["stat"]["user"] += 100 * 10  # one more busy vCPU over the 10 s alone
        self.assertFails(f"{L2} holds no load but kept 1.02 vCPUs busy")

    def test_a_cpu_load_off_target_while_alone_fails(self):
        a = read_of(self.recs, "invm", "cpu-4", "start", VM)
        s = read_of(self.recs, "invm", "cpu-4", "settled", VM)
        for x, y in zip(a["workers"], s["workers"]):
            y["cpu_ticks"] = x["cpu_ticks"] + 890  # 0.89 of a vCPU each: 3.56 of 4
        self.assertFails("achieved 3.56 busy vCPUs alone, not 4")

    def test_a_cpu_load_within_the_tolerance_while_alone_passes(self):
        a = read_of(self.recs, "invm", "cpu-4", "start", VM)
        s = read_of(self.recs, "invm", "cpu-4", "settled", VM)
        for x, y in zip(a["workers"], s["workers"]):
            y["cpu_ticks"] = x["cpu_ticks"] + 910  # 3.64 of 4
        self.assertNotFailed()

    def test_a_load_vms_cpu_load_off_target_while_alone_fails(self):
        a = read_of(self.recs, "beside", "cpu-4", "start", L1)
        read_of(self.recs, "beside", "cpu-4", "settled", L1)["stat"]["user"] = a["stat"]["user"] + 100 * 10 * 3
        self.assertFails(f"{L1} achieved 3.00 busy vCPUs alone, not 4")

    def test_a_cpu_load_off_target_during_the_series_is_counted_not_failed(self):
        rep = self.assertNotFailed(with_step(self.recs, "invm", "cpu-4", during=0.6))
        self.assertEqual(len(rep.off_target), 1, rep.off_target)
        self.assertIn("achieved 2.40 busy vCPUs during the series, not 4", rep.off_target[0])

    def test_a_memory_load_off_target_while_alone_fails(self):
        read_of(self.recs, "invm", "mem-40", "settled", VM)["hog"]["rss_kb"] = 1100 * 1024  # target 1200
        self.assertFails("hog held 1100.00 MiB at settled, not 1200 MiB")

    def test_a_memory_load_within_the_tolerance_passes(self):
        read_of(self.recs, "invm", "mem-40", "settled", VM)["hog"]["rss_kb"] = 1150 * 1024
        self.assertNotFailed()

    def test_a_memory_load_off_target_at_the_end_is_counted_not_failed(self):
        read_of(self.recs, "invm", "mem-40", "end", VM)["hog"]["rss_kb"] = 900 * 1024
        rep = self.assertNotFailed()
        self.assertTrue(any("hog held 900.00 MiB at end" in x for x in rep.off_target), rep.off_target)


class Figures(Base):
    def figs(self, recs, arm, step):
        _, rows = self.analyse(recs)
        return rows["steps"][(arm, step, 1)][0]

    def test_the_plotted_figure_is_the_achieved_load_not_the_step(self):
        recs = with_step(self.recs, "invm", "cpu-4", during=0.75)
        self.assertAlmostEqual(self.figs(recs, "invm", "cpu-4")["x"], 3.0, places=2)
        recs = with_step(self.recs, "beside", "cpu-8", during=0.5)
        self.assertAlmostEqual(self.figs(recs, "beside", "cpu-8")["x"], 4.0, places=2)

    def test_the_in_vm_memory_figure_is_the_memory_in_use_with_the_load_alone(self):
        read_of(self.recs, "invm", "mem-40", "settled", VM)["meminfo"]["MemAvailable"] = 1_000_000
        self.assertAlmostEqual(self.figs(self.recs, "invm", "mem-40")["x"], 75.0)

    def test_work_cores_counts_the_work_done_not_the_guests_cpu_time(self):
        # The guest charged the worker a full vCPU (its clock ran while the
        # host held it off), but it did half the calibrated work.
        a = fx.reading(0, workers=[(0, 0)])
        b = fx.reading(10, workers=[(10, fx.RATE * 5)])
        self.assertAlmostEqual(checks.load_vcpus(a, b), 1.0)
        self.assertAlmostEqual(checks.work_cores(a, b, fx.RATE), 0.5)

    def test_busy_vcpus_leaves_out_stolen_time(self):
        a, b = fx.reading(0), fx.reading(10, busy_s=10)
        b["stat"]["steal"] += 500
        self.assertAlmostEqual(checks.busy_vcpus(a, b), 1.0)
        self.assertAlmostEqual(checks.steal_vcpus(a, b), 0.5)


class Copies(Base):
    def copy(self, **match):
        return fx.find(self.recs, kind="restore", **({"arm": "invm", "step": "cpu-1", "copy": 1} | match))

    def test_a_copy_with_the_wrong_state_fails(self):
        self.copy()["probe"]["body"]["counter"] = 4
        self.assertFails("answered with state")

    def test_a_copy_that_did_not_answer_and_was_not_asked_again_fails(self):
        fx.unanswered(self.copy(), asked_again=False)
        self.assertFails("was not asked again")

    def test_a_copy_that_did_not_answer_is_counted_failed_and_slow(self):
        self.recs.append(fx.unanswered(self.copy()))
        rep = self.assertNotFailed()
        self.assertEqual((len(rep.failed_copies), len(rep.slow_copies)), (1, 1))
        self.assertIn("hung", rep.failed_copies[0])

    def test_a_copy_that_answered_wrong_when_asked_again_fails(self):
        self.recs.append(fx.unanswered(self.copy(), body={"counter": 0, "instance": "x"}))
        self.assertFails("asked again, it answered with state")

    def test_a_copy_at_the_slow_line_is_slow_and_one_below_is_not(self):
        c = self.copy()
        p = c["probe"]
        p["first_response_mono_ns"] = p["t0_mono_ns"] + checks.SLOW_MS * fx.MS
        rep = self.assertNotFailed()
        self.assertEqual(len(rep.slow_copies), 1, rep.slow_copies)
        p["first_response_mono_ns"] -= 1
        self.assertEqual(self.assertNotFailed().slow_copies, [])

    def test_a_slow_warm_up_copy_is_not_counted(self):
        p = fx.find(self.recs, kind="restore", arm="warmup")["probe"]
        p["first_response_mono_ns"] = p["t0_mono_ns"] + 5000 * fx.MS
        self.assertEqual(self.assertNotFailed().slow_copies, [])

    def test_a_lost_pin_is_counted_and_an_unread_one_is_missing(self):
        self.copy()["pin_held"] = False
        self.assertEqual(len(self.assertNotFailed().lost_pins), 1)
        self.copy()["pin_held"] = None
        self.assertMissing("pinned neighbour entry was not read")

    def test_a_copy_without_its_vcpu_thread_is_a_missing_reading(self):
        c = self.copy()
        c["threads"] = [t for t in c["threads"] if t["thread"] != "fc_vcpu 0"]
        self.assertMissing("'fc_vcpu 0' thread was not read")

    def test_the_vcpu_wait_is_the_vcpu_threads_run_queue_wait(self):
        _, rows = self.analyse()
        r, d, _ = next(x for x in rows["restore"] if x[0] is self.copy())
        self.assertEqual(d["vcpu_wait_ms"], 0.5)


class Window(Base):
    def copy(self):
        return fx.find(self.recs, kind="restore", arm="beside", step="none", copy=1)

    def test_a_restore_without_a_claim_fails(self):
        del self.copy()["times"]["claim"]
        self.assertFails("a pool restore has no claim")

    def test_setup_steps_in_the_window_fail(self):
        self.copy()["times"]["steps"] = [{"name": "netns_add"}]
        self.assertFails("ran setup steps in its window")

    def test_a_pool_entry_not_fully_set_up_fails(self):
        self.copy()["pool_entry"]["steps"].pop()
        self.assertFails("its pool entry was not fully set up")

    def test_a_settle_that_ends_after_t0_fails(self):
        c = self.copy()
        c["settle"]["end_ns"] = c["probe"]["t0_mono_ns"] + 1
        self.assertFails("t0 (")

    def test_a_pool_entry_finished_at_the_settles_start_fails(self):
        c = self.copy()
        c["settle"]["start_ns"] = c["pool_entry"]["end_ns"]
        self.assertFails("settle start (")

    def test_a_first_request_before_the_claim_fails(self):
        c = self.copy()
        c["probe"]["probe_start_mono_ns"] = c["times"]["claim"]["end_ns"] - 1
        self.assertFails("went out before the copy's network was claimed")

    def test_a_missing_reading_in_the_window_fails(self):
        del self.copy()["times"]["loaded_ns"]
        self.assertFails("no reading for snapshot loaded")


class Steps(unittest.TestCase):
    def test_step_names_parse_and_bad_ones_do_not(self):
        self.assertEqual([checks.parse_step(s) for s in ("none", "cpu-12", "mem-80")],
                         [("none", 0), ("cpu", 12), ("mem", 80)])
        self.assertEqual([checks.parse_step(s) for s in ("cpu-0", "io-4", "cpu-x", "", None)], [None] * 5)

    def test_beside_steps_load_the_first_vms_four_vcpus_each(self):
        plan = fx.plan_record(load_vms=2)
        self.assertEqual(checks.targets(plan, "beside", "cpu-8"), fx.LOAD_VMS[:2])
        self.assertEqual(checks.targets(plan, "beside", "cpu-4"), fx.LOAD_VMS[:1])
        self.assertIsNone(checks.targets(plan, "beside", "cpu-6"))
        self.assertIsNone(checks.targets(plan, "beside", "mem-40"))
        self.assertEqual(checks.targets(plan, "invm", "mem-40"), [fx.RESTORE_VM])


if __name__ == "__main__":
    unittest.main()
