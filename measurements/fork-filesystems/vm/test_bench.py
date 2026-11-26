"""Offline tests of vm/bench.py's units and main, and of vm/check.py on the rows they record. The bench runs with its
VM-side actions (servers, copies, filesystem commands) replaced by a simulation whose readings come from canned
xfs_info, freesp, statfs and zpool/zfs output through vm/figures.py; check.py then judges what it recorded.

    python3 -I vm/test_bench.py
"""
import contextlib
import io
import json
import os
import sys
import tempfile
import types
import unittest
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
# The host has no psycopg; bench.py needs only its name on the host (the simulation opens no connection).
sys.modules.setdefault("psycopg", types.SimpleNamespace(Error=Exception, connect=None))
import bench as B  # noqa: E402
import check  # noqa: E402
import figures as F  # noqa: E402
import test_figures as TF  # noqa: E402

MIB = 1048576
BLOCKS = 6291456


def xfs_reading(alloc, df_offset=65536):
    """A reading through figures.py from canned xfs_info, freesp -s and statfs output; statfs counts df_offset bytes
    fewer (the per-AG reservations it leaves out), as a real XFS does."""
    free = BLOCKS - alloc // 4096
    return F.xfs_reading(TF.XFS_INFO, TF.freesp(free), TF.statvfs(BLOCKS, free + df_offset // 4096))


def zfs_reading(alloc):
    return F.zfs_reading(f"allocated\t{alloc}\n", f"used\t{alloc - 3 * MIB}\n")


class Server:
    def __init__(self, sim):
        self.sim = sim

    def lsn(self):
        return self.sim.lsn

    def q(self, *a, **k):
        return None


class SimBench(B.Bench):
    """bench.Bench with every action in the VM simulated. plan: the allocated bytes of the configuration's
    filesystem at each reading; change() alters a unit's simulation, by configuration and rep."""
    base = 1100 * MIB
    plan = {"u0": 0, "u0b": 0, "at_fork": 8192, "u1": 300 * MIB, "u2": 4096}
    source_plan = {"u0": 0, "u0b": 0, "u1": 250 * MIB}
    change = staticmethod(lambda sim, cfg, rep: None)

    def __init__(self, *a, **k):
        super().__init__(*a, **k)
        self.src = Server(self)
        self.lsn = 1000
        self.df_offset = {}

    def kill_all(self):
        pass

    def build_golden(self):
        self.rec("-", "setup", "-", "db_bytes", 1000 * MIB, "bytes", "")

    def prep(self, cfg):
        self.cfg, self.unit_plan, self.lsn, self.df_offset = cfg, None, 1000, {}

    def harness(self):
        for r in range(1, self.p["harness_reps"] + 1):
            self.rec("harness", "harness", r, "time_to_answer_ms", "1.000", "ms", "")

    def reading(self, cfg, at):
        if self.unit_plan is None:
            self.unit_plan = dict(self.plan if self.who == "fork" else self.source_plan)
            self.change(self, cfg, self.rep)
        alloc = self.base + self.unit_plan[at]
        r = xfs_reading(alloc, self.df_offset.get(at, 65536)) if cfg.kind == "xfs" else zfs_reading(alloc)
        return {**r, **{f"walfs_{k}": v for k, v in xfs_reading(200 * MIB).items()}}, 0

    def fork(self, cfg):
        f = B.Fork(cfg, None, "fork.log")
        f.target.server = Server(self)
        self.forkobj = f
        return f, 150 * 10**6, None

    def exclusive(self, cfg, f):
        ex = {"excl": self.unit_plan.get("excl", 8192)}
        return ex if cfg.kind == "xfs" else {**ex, "clone_written": 8192, "snap_used": 0}

    def check_recordsize(self, cfg):
        pass

    def verify(self, f, method, exp, rep):
        self.rec(method, exp, rep, "complete", 1, "flag", "")
        self.rec(method, exp, rep, "independent", 1, "flag", "")

    def write_test(self, t, method, exp, rep):
        self.rec(method, exp, rep, "write_tps", "900.5", "tps", "")
        self.rec(method, exp, rep, "wal_writes_bytes", 90 * MIB, "bytes", "")

    def drop(self, cfg):
        self.forkobj = None

    def left_after_drop(self, cfg, f):
        return self.unit_plan.get("left", 0)

    def baseline(self, cfg, rep):
        self.rep, self.who = rep, "source"
        super().baseline(cfg, rep)

    def idle_unit(self, cfg, rep, rec=True):
        self.rep, self.who = rep, "fork"
        super().idle_unit(cfg, rep, rec)


class NoFs:
    """In place of fs.Xfs and fs.Zfs: the simulation reads no filesystem, and nothing runs a command on the host."""

    def __init__(self, *a, **k):
        pass

    def settle(self):
        return 0


def run_main(quick=True, change=None, fail_at=None):
    """bench.main() on the simulation; returns (exit status, rows, summary.json or None, files in OUT)."""
    with tempfile.TemporaryDirectory() as d:
        cls = type("Sim", (SimBench,), {"change": staticmethod(change or (lambda sim, cfg, rep: None))})
        if fail_at:
            orig = cls.reading

            def reading(self, cfg, at, orig=orig):
                if at == fail_at:
                    raise B.C.Stop(f"{cfg.name} reading {at}: no try of a disk reading was accepted")
                return orig(self, cfg, at)
            cls.reading = reading
        argv = ["bench.py", f"{d}/out"] + (["--quick"] if quick else [])
        with mock.patch.object(B, "WORK", f"{d}/work"), mock.patch.object(B, "Bench", cls), \
                mock.patch.object(B.fs, "Xfs", NoFs), mock.patch.object(B.fs, "Zfs", NoFs), \
                mock.patch.object(B.C, "rowcount_hash", lambda t: "h"), \
                mock.patch.object(B, "versions", lambda out: None), mock.patch.object(B, "settings", lambda out: None), \
                mock.patch.object(sys, "argv", argv), contextlib.redirect_stderr(io.StringIO()):
            with self_exit() as ex:
                B.main()
        rows = check.read(f"{d}/out/raw.csv")
        js = None
        if os.path.exists(f"{d}/out/summary.json"):
            with open(f"{d}/out/summary.json") as f:
                js = json.load(f)
        return ex.code, rows, js, sorted(os.listdir(f"{d}/out"))


@contextlib.contextmanager
def self_exit():
    box = types.SimpleNamespace(code=None)
    try:
        yield box
    except SystemExit as e:
        box.code = e.code


def failures(change):
    _, rows, _, _ = run_main(change=change)
    return check.check(rows, B.QUICK["min_n"])


class Main(unittest.TestCase):
    def test_quick_run_records_every_unit_and_passes_its_checks(self):
        code, rows, js, files = run_main(quick=True)
        self.assertEqual(check.check(rows, B.QUICK["min_n"]), [])
        self.assertEqual(code, 0)
        self.assertEqual(files, ["checks.txt", "raw.csv", "summary.json", "summary.md"])
        self.assertEqual(js["subject"], "pgbench-q1")
        self.assertTrue(js["finished"])
        units = {(r["method"], r["rep"]) for r in rows if r["metric"] == "alloc_after_writes_bytes"}
        self.assertEqual(units, {(u, str(r)) for u in B.UNITS for r in range(1, B.QUICK["reps"] + 1)})
        self.assertFalse([r for r in rows if r["rep"] == "0"], "the warm-up is recorded")

    def test_full_run_uses_database_forks_subject_and_repetitions(self):
        code, rows, js, _ = run_main(quick=False)
        self.assertEqual((code, js["subject"]), (0, "pgbench-1gb"))
        self.assertEqual(check.check(rows, B.FULL["min_n"]), [])
        reps = {r["rep"] for r in rows if r["method"] == "zfs8k_fork" and r["metric"] == "time_to_answer_ms"}
        self.assertEqual(reps, {str(r) for r in range(1, 6)})

    def test_the_figures_are_differences_of_the_readings(self):
        _, rows, js, _ = run_main()
        get = lambda m, k: {int(r["value"]) for r in rows if r["method"] == m and r["metric"] == k}
        for c in B.CONFIGS:
            self.assertEqual(get(f"{c}_fork", "alloc_after_writes_bytes"), {300 * MIB})
            self.assertEqual(get(f"{c}_fork", "alloc_at_fork_bytes"), {8192})
            self.assertEqual(get(f"{c}_fork", "alloc_freed_on_drop_bytes"), {300 * MIB - 4096})
            self.assertEqual(get(f"{c}_fork", "left_after_drop_bytes"), {4096})
            self.assertEqual(get(f"{c}_source", "alloc_after_writes_bytes"), {250 * MIB})
            self.assertEqual(js["medians"][f"{c}_fork alloc_after_writes_bytes"], 300 * MIB)
        self.assertEqual(get("xfs_fork", "df_after_writes_bytes"), {300 * MIB})
        self.assertEqual(get("zfs8k_fork", "zfsused_after_writes_bytes"), {300 * MIB})
        self.assertEqual(get("zfs8k_fork", "walfs_alloc_after_writes_bytes"), {0})

    def test_a_stop_is_recorded_and_the_run_fails_with_its_summary(self):
        code, rows, js, files = run_main(fail_at="u1")
        self.assertEqual(code, 1)
        self.assertIn("summary.json", files)
        self.assertFalse(js["finished"])
        stop = [r for r in rows if r["metric"] == "failed"]
        self.assertEqual(len(stop), 1)
        self.assertIn("Stop: xfs reading u1: no try", stop[0]["note"])

    def test_a_failed_check_fails_the_run(self):
        code, _, js, _ = run_main(change=lambda sim, cfg, rep: sim.unit_plan.update(u0b=1 * MIB)
                                  if cfg.name == "zfs8k" and rep == 1 else None)
        self.assertEqual(code, 1)
        self.assertTrue(js["finished"])
        self.assertGreater(js["checks_failed"], 0)


class Checks(unittest.TestCase):
    """Each case changes one unit of a good simulated run; the check that catches it names it."""

    def assertCaught(self, change, says):
        bad = failures(change)
        self.assertTrue(any(says in b for b in bad), bad)

    def only(self, name, rep=1):
        return lambda f: (lambda sim, cfg, r: f(sim) if cfg.name == name and r == rep else None)

    def test_control_above_its_bound(self):
        self.assertCaught(self.only("xfs")(lambda s: s.unit_plan.update(u0b=20480)), "a xfs control difference of 20480")
        # ZFS's bound is one 128 KiB record: 20 KiB passes there
        self.assertEqual(failures(self.only("zfs128k")(lambda s: s.unit_plan.update(u0b=20480))), [])

    def test_disk_figure_below_minus_the_noise_floor(self):
        self.assertCaught(self.only("zfs8k")(lambda s: s.unit_plan.update(at_fork=-1 * MIB)),
                          "alloc_at_fork_bytes = -1048576, below minus the noise floor")

    def test_wal_filesystem_and_pool_metadata_are_not_floor_gated(self):
        rows = run_main()[1]
        for r in rows:
            if r["metric"].startswith(("walfs_alloc_after", "pool_other_after")):
                r["value"] = str(-50 * MIB)
        self.assertEqual(check.check(rows, B.QUICK["min_n"]), [])

    def test_statfs_far_from_the_btrees(self):
        # 300 MiB written: the bound is 1 MiB + 2% = 7 MiB; statfs here counts 12 MiB fewer
        self.assertCaught(self.only("xfs")(lambda s: s.df_offset.update(u1=65536 + 12 * MIB)),
                          "alloc_after_writes_bytes = 314572800 but by statfs")

    def test_statfs_within_the_bound_passes(self):
        self.assertEqual(failures(self.only("xfs")(lambda s: s.df_offset.update(u1=65536 + 512 * 1024))), [])

    def test_fork_files_left(self):
        self.assertCaught(self.only("zfs128k")(lambda s: s.unit_plan.update(left=1)), "1 of the fork's files")

    def test_source_wrote_wal_during_the_fork(self):
        orig = SimBench.fork

        def fork(self, cfg):
            r = orig(self, cfg)
            if cfg.name == "xfs":
                self.lsn += 8192
            return r
        with mock.patch.object(SimBench, "fork", fork):
            bad = failures(None)
        self.assertTrue(any("xfs_fork idle_ckpt rep 1: consistent = 0" in b for b in bad), bad)

    def test_too_few_values(self):
        rows = [r for r in run_main()[1] if not (r["method"] == "zfs8k_source" and r["rep"] == "2")]
        bad = check.check(rows, B.QUICK["min_n"])
        self.assertTrue(any("zfs8k_source idle_ckpt: write_tps has 1 values" in b for b in bad), bad)

    def test_a_figure_missing_from_every_unit(self):
        for method, metric in (("zfs8k_fork", "alloc_after_writes_bytes"), ("xfs_fork", "time_to_answer_ms"),
                               ("zfs128k_source", "alloc_after_writes_bytes")):
            with self.subTest(method=method, metric=metric):
                rows = [r for r in run_main()[1] if not (r["method"] == method and r["metric"] == metric)]
                bad = check.check(rows, B.QUICK["min_n"])
                self.assertIn(f"{method} idle_ckpt: {metric} has 0 values, fewer than 2", bad)

    def test_a_failed_row(self):
        rows = run_main()[1]
        rows.append({**rows[-1], "metric": "failed", "value": "1", "note": "write test: no tps"})
        self.assertTrue(any("failed: write test: no tps" in b for b in check.check(rows, 2)))

    def test_no_rows(self):
        self.assertEqual(check.check([], 2), ["no results were recorded"])

    def test_every_disk_figure_the_bench_records_has_a_noise_floor(self):
        rows = run_main()[1]
        ungated_ok = ("settle_freed_", "left_after_drop_bytes", "wal_at_fork_bytes", "wal_writes_bytes")
        for r in rows:
            k = r["metric"]
            if k.endswith("_bytes") and r["method"] not in ("-",) and not k.startswith(ungated_ok):
                self.assertIsNotNone(check.quantity(r["method"], k), k)


class Reading(unittest.TestCase):
    def test_a_try_waits_for_removed_files_on_the_measured_filesystem_only(self):
        """A removed WAL segment the background writer holds open on the WAL filesystem must not stop the run, so
        each try waits for removed files held open on the measured filesystem alone."""
        class Src:
            def checkpoint(self):
                pass
        b = B.Bench.__new__(B.Bench)
        b.src, b.forkobj, b.wal = Src(), None, object()
        waited, checked = [], []

        def stable_reading(data, wal, before_try, **k):
            before_try(1)
            return {"alloc": 1}, 0
        for name in B.CONFIGS:
            cfg = types.SimpleNamespace(name=name, mnt=B.FS.XFS_MNT if name == "xfs" else B.FS.ZFS_MNT, fsobj=None)
            with mock.patch.object(B.C, "wait_released", waited.append), \
                    mock.patch.object(B.C, "check_maintenance", lambda s, when: checked.append(when)), \
                    mock.patch.object(B.fs, "stable_reading", stable_reading):
                self.assertEqual(b.reading(cfg, "u0"), ({"alloc": 1}, 0))
        self.assertEqual(waited, [B.FS.XFS_MNT, B.FS.ZFS_MNT, B.FS.ZFS_MNT])
        self.assertEqual(len(checked), 3)


class Recordsize(unittest.TestCase):
    def check(self, sizes):
        """check_recordsize of zfs8k with zfs get answering sizes[dataset]."""
        cfg = types.SimpleNamespace(recordsize=8192)

        def sudo(*args, **k):
            return types.SimpleNamespace(stdout=f"recordsize\t{sizes[args[-1]]}\n")
        with mock.patch.object(B, "sudo", sudo):
            B.Bench.check_recordsize(B.Bench.__new__(B.Bench), cfg)

    def test_a_clone_with_its_parents_recordsize_stops_the_run(self):
        """A clone takes the pool root's recordsize, not its origin's; one that kept it measures another configuration."""
        with self.assertRaisesRegex(B.C.Stop, "mfff/fork has recordsize 131072, not 8192"):
            self.check({"mfff/src": 8192, "mfff/fork": 131072})

    def test_the_source_and_the_clone_with_the_configurations_recordsize_pass(self):
        self.check({"mfff/src": 8192, "mfff/fork": 8192})


class Summary(unittest.TestCase):
    def test_summary_has_a_column_per_configuration_and_the_forks_cost_beyond_the_source(self):
        rows = run_main()[1]
        s = check.summary(rows, [])
        self.assertIn("| figure | xfs | zfs8k | zfs128k |", s)
        self.assertIn("| fork: allocated after the writes (MiB) | 300.0 (300.0-300.0, n=2) |", s)
        self.assertIn("difference of the medians (MiB) | 50.0 | 50.0 | 50.0 |", s)
        self.assertIn("Checks: all passed", s)


if __name__ == "__main__":
    unittest.main(verbosity=1)
