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
TCK = fx.TCK


def read_of(recs, arm, step, at, vm):
    return fx.find(recs, kind="load_read", arm=arm, step=step, at=at, vm=vm)["out"]


def with_step(recs, arm, step, during):
    """recs with one step's load.jsonl records remade: each worker achieved
    `during` vCPUs while the series ran."""
    plan = fx.find(recs, kind="plan")
    kinds = ("machines", "load_start", "load_read", "load_stop", "cache", "host_cpu")
    keep = [r for r in recs if not (r.get("kind") in kinds and r.get("arm") == arm and r.get("step") == step)]
    return keep + fx.step_records(plan, arm, step, 1, during=during)


def add_busy(recs, arm, step, vm, vcpus):
    """Adds vcpus of busy work to vm from the start reading on: the settled
    reading 10 s later and the end reading 40 s later."""
    for at, s in (("settled", 10), ("end", 40)):
        read_of(recs, arm, step, at, vm)["stat"]["user"] += int(vcpus * s * TCK)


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

    def assertMissing(self, text, recs=None):
        rep = self.assertNotFailed(recs)
        self.assertTrue(any(text in m for m in rep.missing), f"no missing reading with {text!r} in {rep.missing}")
        return rep

    def figs(self, arm, step, recs=None):
        _, rows = self.analyse(recs)
        return rows["steps"][(arm, step, 1)]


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


class Order(Base):
    def test_a_repeat_without_its_step_order_fails(self):
        r = fx.find(self.recs, kind="order", arm="beside", rep=1)
        self.assertFails("no step order recorded for arm=beside rep=1", [x for x in self.recs if x is not r])

    def test_an_order_that_is_not_the_plans_steps_once_each_fails(self):
        fx.find(self.recs, kind="order", arm="invm")["steps"] = ["none", "cpu-1", "cpu-1", "mem-40"]
        self.assertFails("arm=invm rep=1 ran ['none', 'cpu-1', 'cpu-1', 'mem-40']")

    def test_an_order_without_its_seed_fails(self):
        fx.find(self.recs, kind="order", arm="invm")["seed"] = None
        self.assertFails("(seed None)")


class Calibration(Base):
    """Each load VM calibrates 3 times (the plan's calibrate_samples) at each
    end of the beside arm."""

    def cal(self, vm, at, sample=1):
        return fx.find(self.recs, kind="calibration", vm=vm, at=at, sample=sample)["out"]

    def set_rate(self, vm, at, rate):
        for k in (1, 2, 3):
            self.cal(vm, at, k)["rate"] = rate

    def test_a_load_vm_without_its_start_calibrations_fails(self):
        recs = [x for x in self.recs if not (x.get("kind") == "calibration" and x.get("vm") == L2
                                             and x.get("at") == "start")]
        self.assertFails(f"0 of 3 work rates of one worker alone read in {L2} at the start", recs)

    def test_a_load_vm_short_of_one_calibration_sample_fails(self):
        r = fx.find(self.recs, kind="calibration", vm=L1, at="end", sample=2)
        self.assertFails(f"2 of 3 work rates of one worker alone read in {L1} at the end of the beside arm "
                         f"(2 recorded)", [x for x in self.recs if x is not r])

    def test_a_calibration_sample_without_a_rate_fails(self):
        self.cal(L1, "end", 3)["rate"] = None
        self.assertFails(f"2 of 3 work rates of one worker alone read in {L1} at the end of the beside arm "
                         f"(3 recorded)")

    def test_a_plan_without_its_calibration_count_fails(self):
        del fx.find(self.recs, kind="plan")["calibrate_samples"]
        self.assertFails("calibrate_samples is None, not a count")

    def test_one_outlying_sample_moves_neither_the_rate_nor_the_drift(self):
        # A third of the end's samples is at half the rate (the host busy for
        # that one): the medians still agree, where the means would be 17% apart.
        self.cal(L1, "end", 2)["rate"] = fx.RATE * 0.5
        self.assertNotFailed()
        _, rows = self.analyse()
        self.assertEqual((rows["calibration_drift"][L1], rows["calibration_rate"][L1]), (0.0, fx.RATE))

    def test_a_calibration_that_drifted_beyond_the_bound_fails(self):
        self.set_rate(L1, "end", fx.RATE * 0.88)
        self.assertFails(f"{L1}'s work rate alone moved 12.0% from the start of the beside arm to its end")

    def test_a_calibration_within_the_bound_passes_and_its_drift_is_reported(self):
        self.set_rate(L1, "end", fx.RATE * 0.92)
        self.assertNotFailed()
        _, rows = self.analyse()
        self.assertAlmostEqual(rows["calibration_drift"][L1], 0.08)
        self.assertAlmostEqual(rows["calibration_drift"][L2], 0.0)

    def test_work_cores_uses_each_load_vms_own_mean_rate(self):
        # L2's worker does twice the work alone (the mean of 1.95 and 2.05
        # times), so its 4 workers' work is 2 cores' worth on its scale:
        # 4 (L1) + 2 (L2).
        self.set_rate(L2, "start", fx.RATE * 1.95)
        self.set_rate(L2, "end", fx.RATE * 2.05)
        self.assertAlmostEqual(self.figs("beside", "cpu-8")[0]["work_cores"], 6.0)

    def test_an_in_vm_only_run_needs_no_calibration(self):
        fx.find(self.recs, kind="plan")["steps"]["beside"] = []
        self.assertNotFailed([r for r in self.recs if r.get("kind") != "calibration" and r.get("arm") != "beside"])


class Host(Base):
    def host(self, **cores):
        """Sets the host's cores, in the plan and in every step's host record."""
        for r in self.recs:
            if r.get("kind") == "plan":
                r["host"] |= cores
            elif r.get("kind") == "host_cpu":
                r["cores"] |= cores

    def notes(self, recs=None, **cores):
        self.host(**cores)
        rep, _ = self.analyse(recs)
        return " | ".join(rep.notes)

    def test_the_measured_demand_within_the_hosts_cores_is_reported_without_claiming_no_wait(self):
        n = self.notes()
        self.assertIn("largest measured demand was 9.00 busy vCPUs (the load VMs' 8.00 plus the restore VM's 1.00, "
                      "step cpu-8 rep 1) on a host with 14 cores (10 performance and 4 efficiency)", n)
        self.assertIn("30% busy, about 4.2 of its cores", n)
        self.assertIn("stayed within the host's cores; that alone does not show that no vCPU waited", n)

    def test_the_demand_is_the_achieved_one_not_the_steps(self):
        # cpu-8 reaching half its workers' vCPUs (4.00) falls below cpu-4's
        # 4.00 plus the idle second load VM's 0.02, so cpu-4 is the largest.
        recs = with_step(self.recs, "beside", "cpu-8", during=0.5)
        self.assertIn("demand was 5.02 busy vCPUs (the load VMs' 4.02 plus the restore VM's 1.00, step cpu-4",
                      self.notes(recs))

    def test_a_demand_beyond_the_hosts_cores_is_reported(self):
        n = self.notes(ncpu=8, perflevel0_logicalcpu=4)
        self.assertIn("counted more busy vCPUs than the host has cores", n)
        self.assertNotIn("stayed within", n)

    def test_a_demand_beyond_the_performance_cores_is_reported(self):
        self.assertIn("exceeds the 8 performance cores", self.notes(perflevel0_logicalcpu=8))
        self.assertNotIn("performance cores, so", self.notes(perflevel0_logicalcpu=9))

    def test_an_unread_host_core_count_is_a_missing_reading(self):
        self.host(ncpu=None)
        self.assertMissing("hw.ncpu")

    def test_an_unread_core_kind_is_a_missing_reading(self):
        self.host(perflevel1_logicalcpu=None)
        self.assertMissing("hw.perflevel0/1.logicalcpu")

    def test_host_cores_that_change_during_the_run_fail(self):
        fx.find(self.recs, kind="host_cpu", arm="beside", step="cpu-4")["cores"]["perflevel0_logicalcpu"] = 8
        self.assertFails("step arm=beside step=cpu-4 rep=1: the host's cores read")

    def test_a_step_without_its_host_record_fails(self):
        r = fx.find(self.recs, kind="host_cpu", arm="invm", step="cpu-4")
        self.assertFails("step arm=invm step=cpu-4 rep=1: no host_cpu record", [x for x in self.recs if x is not r])

    def test_an_unread_host_busy_share_is_a_missing_reading(self):
        fx.find(self.recs, kind="host_cpu", step="cpu-1")["busy_pct"] = []
        self.assertMissing("the host's CPU busy share was not read during the series")
        fx.find(self.recs, kind="host_cpu", step="cpu-1")["busy_pct"] = None
        self.assertMissing("the host's CPU busy share was not read during the series")

    def test_an_unread_load_average_is_a_missing_reading(self):
        fx.find(self.recs, kind="host_cpu", step="cpu-1")["loadavg_after"] = None
        self.assertMissing("the host's load average was not read after the series")

    def test_the_host_figures_of_each_series_are_kept(self):
        h = self.figs("beside", "cpu-4")[2]
        self.assertEqual((h["host_busy_pct"], h["host_busy_pct_max"], h["loadavg_1m_before"], h["loadavg_1m_after"]),
                         (30.0, 40.0, 2.0, 3.0))
        self.assertAlmostEqual(h["host_busy_cores"], 4.2)


class Cache(Base):
    def files(self, step, arm="invm"):
        return fx.find(self.recs, kind="cache", arm=arm, step=step)["files"]

    def test_a_series_without_its_cache_record_fails(self):
        r = fx.find(self.recs, kind="cache", arm="beside", step="none")
        self.assertFails("step arm=beside step=none rep=1: no cache record", [x for x in self.recs if x is not r])

    def test_a_cold_snapshot_file_before_a_series_fails(self):
        self.files("cpu-4")[1]["resident_frac"] = 0.95
        self.assertFails("/state/snap.mem was 95.0% in the page cache before the series, under 99%")

    def test_a_file_at_the_threshold_passes_and_its_share_is_kept(self):
        self.files("cpu-4")[2]["resident_frac"] = checks.RESIDENT_MIN_FRAC
        self.assertNotFailed()
        self.assertEqual(self.figs("invm", "cpu-4")[2]["cache_min_frac"], checks.RESIDENT_MIN_FRAC)

    def test_a_cold_file_in_a_memory_step_is_noted_not_failed(self):
        self.files("mem-40")[1]["resident_frac"] = 0.5
        rep = self.assertNotFailed()
        self.assertTrue(any("snap.mem was 50.0%" in n and "memory load evicts it" in n for n in rep.notes), rep.notes)

    def test_an_unread_residency_is_a_missing_reading(self):
        self.files("cpu-1")[0] = {"path": "/state/snap.vmstate", "error": "No such file"}
        self.assertMissing("the page-cache residency of the snapshot files was not read")
        fx.find(self.recs, kind="cache", arm="invm", step="cpu-1")["files"] = None
        self.assertMissing("the page-cache residency of the snapshot files was not read")


class Machines(Base):
    def lines(self, arm="invm", step="cpu-1", at="before"):
        return fx.find(self.recs, kind="machines", arm=arm, step=step, at=at)

    def test_another_mf_machine_running_in_a_step_fails_a_full_run(self):
        self.lines()["lines"].insert(0, "mf-compute-fork Running vz aarch64 cpus=4 memory=4GiB")
        self.assertFails("other machines were running: ['mf-compute-fork']")

    def test_a_machine_not_named_mf_running_in_a_step_fails_a_full_run(self):
        self.lines(at="after")["lines"][-2] = "other Lima machines (not named mf-*): 2, of which 1 Running"
        self.assertFails("other machines were running: ['1 Lima machines not named mf-*']")

    def test_a_vm_process_lima_does_not_list_fails_a_full_run(self):
        self.lines("beside", "cpu-4")["lines"][-1] = "VM processes on the host that Lima does not list: 1, of 4 in all"
        self.assertFails("other machines were running: ['1 VM processes Lima does not list']")

    def test_a_list_without_the_hosts_vm_process_count_fails_a_full_run(self):
        self.lines()["lines"].pop()
        self.assertFails("the host's VM processes were not counted")

    def test_other_machines_that_are_stopped_pass(self):
        self.lines()["lines"][-2] = "other Lima machines (not named mf-*): 2, of which 0 Running"
        self.lines()["lines"].insert(0, "mf-compute-fork Stopped vz aarch64 cpus=4 memory=4GiB")
        self.assertNotFailed()

    def test_another_machine_in_a_quick_run_is_a_note_not_a_failure(self):
        fx.find(self.recs, kind="plan")["quick"] = True
        self.lines()["lines"].insert(0, "mf-compute-fork Running vz aarch64 cpus=4 memory=4GiB")
        self.lines(at="after")["lines"][-1] = "VM processes on the host that Lima does not list: 2, of 3 in all"
        rep = self.assertNotFailed()
        self.assertTrue(any("mf-compute-fork" in n for n in rep.notes), rep.notes)
        self.assertTrue(any("2 VM processes Lima does not list" in n for n in rep.notes), rep.notes)

    def test_a_load_vm_running_during_the_in_vm_arm_fails(self):
        self.lines()["lines"].insert(0, f"{L1} Running vz aarch64 cpus=4 memory=1GiB")
        self.assertFails(f"load VMs ['{L1}'] were running during the in-VM arm")

    def test_a_steps_load_vm_not_running_in_the_beside_arm_fails(self):
        rec = self.lines("beside", "cpu-8")
        rec["lines"] = [x for x in rec["lines"] if not x.startswith(L2)]
        self.assertFails(f"the step's load VMs ['{L2}'] were not running")

    def test_an_unreadable_machine_list_fails_a_full_run(self):
        self.lines()["lines"] = None
        self.assertFails("the machine list (Lima's list and the host's VM processes) could not be read")

    def test_a_step_without_its_machine_list_fails(self):
        r = self.lines(at="after")
        self.assertFails("0 machine lists after the step", [x for x in self.recs if x is not r])


class Load(Base):
    def test_a_missing_load_reading_fails(self):
        r = fx.find(self.recs, kind="load_read", arm="beside", step="cpu-4", at="settled", vm=L2)
        self.assertFails(f"no settled reading of {L2}", [x for x in self.recs if x is not r])

    def test_a_missing_reading_of_the_restore_vm_in_the_beside_arm_fails(self):
        r = fx.find(self.recs, kind="load_read", arm="beside", step="none", at="start", vm=VM)
        self.assertFails(f"no start reading of {VM}", [x for x in self.recs if x is not r])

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
        add_busy(self.recs, "beside", "cpu-4", L2, 1)
        self.assertFails(f"{L2} holds no load but kept 1.02 vCPUs busy")

    def test_background_work_in_the_restore_vm_without_a_load_fails_and_is_its_figure(self):
        # E1: two vCPUs of other work in the restore VM in the none step.
        add_busy(self.recs, "invm", "none", VM, 2)
        self.assertFails(f"{VM} holds no load but kept 2.02 vCPUs busy while the load ran alone")
        figs = self.figs("invm", "none")[0]
        self.assertAlmostEqual(figs["x"], 2.02)
        self.assertAlmostEqual(figs["restore_other_vcpus"], 2.02)

    def test_background_work_beside_a_cpu_load_in_the_restore_vm_fails(self):
        add_busy(self.recs, "invm", "cpu-1", VM, 1)
        self.assertFails(f"{VM} besides its load, kept 1.00 vCPUs busy")

    def test_background_work_in_the_restore_vm_in_the_beside_arm_fails(self):
        add_busy(self.recs, "beside", "cpu-8", VM, 0.5)
        self.assertFails(f"{VM} holds no load but kept 0.52 vCPUs busy")

    def test_other_work_at_the_bound_passes(self):
        add_busy(self.recs, "invm", "none", VM, checks.IDLE_MAX_VCPUS - fx.IDLE)
        self.assertNotFailed()

    def test_the_hogs_own_cpu_time_is_its_load_not_other_work(self):
        for at, s in (("settled", 10), ("end", 40)):
            r = read_of(self.recs, "invm", "mem-40", at, VM)
            r["stat"]["user"] += s * TCK
            r["hog"]["cpu_ticks"] += s * TCK
        self.assertNotFailed()

    def test_an_unread_hog_cpu_time_is_a_missing_reading(self):
        read_of(self.recs, "invm", "mem-40", "settled", VM)["hog"]["cpu_ticks"] = None
        self.assertMissing(f"{VM}'s load processes' CPU time was not read")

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
        s["stat"]["user"] = a["stat"]["user"] + 4 * 910
        self.assertNotFailed()

    def test_a_load_vms_cpu_load_off_target_while_alone_fails(self):
        a = read_of(self.recs, "beside", "cpu-4", "start", L1)
        s = read_of(self.recs, "beside", "cpu-4", "settled", L1)
        s["stat"]["user"] = a["stat"]["user"] + 100 * 10 * 3
        for x, y in zip(a["workers"], s["workers"]):
            y["cpu_ticks"] = x["cpu_ticks"] + 750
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

    def test_a_missing_work_count_is_a_missing_reading(self):
        # E3: the count file of one worker could not be read at the end.
        read_of(self.recs, "beside", "cpu-8", "end", L2)["workers"][1]["count"] = None
        self.assertMissing(f"{L2}'s workers' work count was not read")
        self.assertIsNone(self.figs("beside", "cpu-8")[0]["work_cores"])


class Figures(Base):
    def test_the_plotted_figure_is_the_achieved_load_not_the_step(self):
        recs = with_step(self.recs, "invm", "cpu-4", during=0.75)
        self.assertAlmostEqual(self.figs("invm", "cpu-4", recs)[0]["x"], 3.0, places=2)
        recs = with_step(self.recs, "beside", "cpu-8", during=0.5)
        self.assertAlmostEqual(self.figs("beside", "cpu-8", recs)[0]["x"], 4.0, places=2)

    def test_the_in_vm_none_figure_is_the_vms_measured_work_not_zero(self):
        self.assertAlmostEqual(self.figs("invm", "none")[0]["x"], fx.IDLE)

    def test_the_beside_figure_is_the_load_vms_demand_without_the_restore_vm(self):
        add_busy(self.recs, "beside", "cpu-8", VM, 0.2)
        self.assertAlmostEqual(self.figs("beside", "cpu-8")[0]["x"], 8.0)

    def test_the_in_vm_memory_figure_is_the_mean_over_the_series(self):
        read_of(self.recs, "invm", "mem-40", "settled", VM)["meminfo"]["MemAvailable"] = 1_000_000
        read_of(self.recs, "invm", "mem-40", "end", VM)["hog"]["rss_kb"] = 1180 * 1024
        figs = self.figs("invm", "mem-40")[0]
        self.assertAlmostEqual(figs["x"], (75.0 + 25.0) / 2)
        self.assertAlmostEqual(figs["hog_mib"], (1200 + 1180) / 2)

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

    def row(self):
        _, rows = self.analyse()
        return next(x for x in rows["restore"] if x[0] is self.copy())[1]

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
        fx.answer_at(c, c["probe"]["t0_mono_ns"] + checks.SLOW_MS * fx.MS)
        rep = self.assertNotFailed()
        self.assertEqual(len(rep.slow_copies), 1, rep.slow_copies)
        fx.answer_at(c, c["probe"]["first_response_mono_ns"] - 1)
        self.assertEqual(self.assertNotFailed().slow_copies, [])

    def test_a_slow_warm_up_copy_is_not_counted(self):
        c = fx.find(self.recs, kind="restore", arm="warmup")
        fx.answer_at(c, c["probe"]["t0_mono_ns"] + 5000 * fx.MS)
        self.assertEqual(self.assertNotFailed().slow_copies, [])

    def test_a_lost_pin_is_counted_and_an_unread_one_is_missing(self):
        self.copy()["pin_held"] = False
        self.assertEqual(len(self.assertNotFailed().lost_pins), 1)
        self.copy()["pin_held"] = None
        self.assertMissing("pinned neighbour entry was not read")


class VcpuWait(Base):
    """The vCPU thread's wait is read at the first answer (probe -pidfile),
    and only a reading taken then is used. Each series has 10 copies, so one
    missing reading is within a step's allowed share."""

    def setUp(self):
        self.recs = fx.run(copies=10)

    def copy(self, k=2):
        return fx.find(self.recs, kind="restore", arm="beside", step="cpu-4", copy=k)

    def drop_vcpu_thread(self, k):
        t = self.copy(k)["probe"]["threads_at_first_answer"]
        t["threads"] = [x for x in t["threads"] if x["thread"] != "fc_vcpu 0"]

    def test_a_step_missing_its_vcpu_wait_in_one_copy_in_ten_passes_and_in_two_fails(self):
        self.drop_vcpu_thread(2)
        self.assertMissing("'fc_vcpu 0' thread was not read")
        self.drop_vcpu_thread(5)
        self.assertFails("step arm=beside step=cpu-4: the vCPU wait is missing for 2 of its 10 answered copies, "
                         "more than 10%")

    def test_the_warm_up_copy_without_its_vcpu_wait_does_not_fail_the_run(self):
        t = fx.find(self.recs, kind="restore", arm="warmup")["probe"]["threads_at_first_answer"]
        t["threads"] = [x for x in t["threads"] if x["thread"] != "fc_vcpu 0"]
        self.assertNotFailed()

    def test_a_copy_that_did_not_answer_does_not_count_against_the_steps_vcpu_waits(self):
        # 9 answered copies, 1 of them without its wait: 11%, over the share.
        self.drop_vcpu_thread(2)
        r = self.copy(3)
        self.recs.append(fx.unanswered(r, body=dict(fx.STATE)))
        self.assertFails("the vCPU wait is missing for 1 of its 9 answered copies")

    def reading(self):
        return self.copy()["probe"]["threads_at_first_answer"]

    def d(self):
        _, rows = self.analyse()
        return next(x for x in rows["restore"] if x[0] is self.copy())[1]

    def test_the_vcpu_wait_is_the_vcpu_threads_run_queue_wait_at_the_first_answer(self):
        d = self.d()
        self.assertEqual(d["vcpu_wait_ms"], 0.5)
        self.assertAlmostEqual(d["vcpu_read_lag_ms"], 0.2)

    def test_a_reading_without_the_vcpu_thread_is_a_missing_reading(self):
        t = self.reading()
        t["threads"] = [x for x in t["threads"] if x["thread"] != "fc_vcpu 0"]
        self.assertMissing("'fc_vcpu 0' thread was not read at its first answer (no 'fc_vcpu 0' thread)")
        self.assertIsNone(self.d()["vcpu_wait_ms"])

    def test_no_reading_at_the_first_answer_is_a_missing_reading(self):
        del self.copy()["probe"]["threads_at_first_answer"]
        self.assertMissing("'fc_vcpu 0' thread was not read at its first answer")

    def test_a_reading_that_failed_is_a_missing_reading_with_its_reason(self):
        self.reading()["error"] = "pidfile: no such file"
        self.assertMissing("(pidfile: no such file)")

    def test_a_reading_taken_before_the_first_answer_fails(self):
        p = self.copy()["probe"]
        self.reading()["read_start_mono_ns"] = p["first_response_mono_ns"] - 1
        self.assertFails("is not between the first answer")

    def test_a_reading_that_ends_after_the_probe_fails(self):
        p = self.copy()["probe"]
        self.reading()["read_end_mono_ns"] = p["end_mono_ns"] + 1
        self.assertFails("is not between the first answer")

    def test_a_reading_without_times_fails(self):
        self.reading()["read_start_mono_ns"] = None
        self.assertFails("the thread reading at the first answer has no time")

    def test_a_reading_that_began_too_long_after_the_answer_is_missing_and_one_at_the_bound_is_kept(self):
        p, t = self.copy()["probe"], self.reading()
        p["end_mono_ns"] += 100 * fx.MS
        t["read_start_mono_ns"] = p["first_response_mono_ns"] + int(checks.VCPU_READ_LAG_MAX_MS * fx.MS)
        t["read_end_mono_ns"] = t["read_start_mono_ns"] + fx.MS
        self.assertEqual(self.d()["vcpu_wait_ms"], 0.5)
        t["read_start_mono_ns"] += 1
        self.assertMissing("thread was read 2.0 ms after its first answer, more than 2.0 ms")
        self.assertIsNone(self.d()["vcpu_wait_ms"])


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

    def test_every_step_reads_the_restore_vm_and_the_beside_arm_every_load_vm(self):
        plan = fx.plan_record(load_vms=2)
        self.assertEqual(checks.readers(plan, "invm"), [fx.RESTORE_VM])
        self.assertEqual(checks.readers(plan, "beside"), [fx.RESTORE_VM] + fx.LOAD_VMS[:2])


if __name__ == "__main__":
    unittest.main()
