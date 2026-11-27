"""Offline tests of vm/bench.py's units, and of vm/check.py's checks and summary on the rows they record. run_main runs
bench.main() on a simulation that can be set to go wrong in one unit, so that each check is shown against its bad
case: the golden copy, each source's preparation, the harness and the actions that need the VM's servers and
filesystems (the clusters' start and stop, the copies, the fork, the drop, the readings, the exclusive bytes) are
simulated, the readings from canned xfs_info, freesp, statfs, zpool/zfs and btrfs filesystem df output through
vm/figures.py; the settings, the write test, the verification and the recordsize check run as bench.py has them, with
stand-ins for the commands, queries and clock they use. The simulated actions are run as bench.py has them here with
recording stand-ins for their commands (Actions, Reading), and the whole of main, with only the operating system
stood in for, in vm/test_main.py.

    python3 -I vm/test_bench.py
"""
import collections
import contextlib
import io
import json
import os
import re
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


def zfs_reading(alloc, meta=0, other=0):
    """The source's dataset holds alloc less 4 MiB; the pool's own metadata 1 MiB + meta, charged to the root; the
    blocks charged to no dataset 3 MiB + other."""
    ds = alloc - 4 * MIB
    used = ds + 1 * MIB + meta
    return F.zfs_reading(f"allocated\t{used + 3 * MIB + other}\n", f"mfff\t{used}\nmfff/src\t{ds}\n", "mfff")


def btrfs_reading(alloc):
    """3 MiB of metadata and system chunks; the rest is data."""
    return F.btrfs_reading(TF.btrfs_df(alloc - 3 * MIB, 3 * MIB - 16384))


READINGS = {"xfs": None, "zfs": zfs_reading, "btrfs": btrfs_reading}
RECORDSIZE_CHECKS = []     # the configurations check_recordsize was called for, in a run_main
SIM = []                   # the simulated bench of the current run_main
CLOCK = [0]                # bench.mono_ns in a run_main, in ns


def ns(stdout=""):
    return types.SimpleNamespace(returncode=0, stdout=stdout, stderr="")


def vm_run(args, check=True, **k):
    """bench.run in a run_main: only versions() runs commands outside the simulated actions."""
    return ns()


def vm_sudo(*args, check=True, timeout=None):
    """bench.sudo in a run_main: zfs get recordsize answers the configuration's (and counts the clone's check), zfs
    list lists the clone and snapshot when the unit's plan leaves them (left), and any other command fails the test."""
    sim = SIM[0]
    if args[:2] == ("zfs", "get") and "recordsize" in args:
        if args[-1] == f"{B.FS.POOL}/fork":
            RECORDSIZE_CHECKS.append(sim.cfg.name)
        return ns(f"recordsize\t{sim.cfg.recordsize}\n")
    if args[:2] == ("zfs", "list"):
        return ns("".join(f"{n}\n" for n in [f"{B.FS.POOL}/fork", f"{B.FS.POOL}/src@fork"][:sim.unit_plan.get("left", 0)]))
    raise AssertionError(f"a command as root the simulation does not expect: {args}")


def vm_pgbench(t, args, logfile, timeout=None):
    """common.pgbench in a run_main: every transaction asked for done in 20 s, 90 MiB of WAL written unless the unit's
    plan says another amount (wal)."""
    n = int(args[args.index("-t") + 1]) * B.CLIENTS
    CLOCK[0] += 20 * 10**9
    SIM[0].lsn += SIM[0].unit_plan.get("wal", 90 * MIB)
    return "900.5", f"number of transactions actually processed: {n}/{n}\ntps = 900.5 (without initial connection time)\n"


def vm_rowcount_hash(t):
    """The fork's row counts differ from the source's when the unit's plan says complete 0."""
    sim = SIM[0]
    fork = sim.forkobj is not None and t is sim.forkobj.target
    return "other" if fork and sim.unit_plan.get("complete", 1) == 0 else "h"


def vm_independent(fork, parent, tag):
    return "ok" if SIM[0].unit_plan.get("independent", 1) else "marker pattern 0111, expected 0011"


class Server:
    def __init__(self, sim):
        self.sim = sim

    def lsn(self):
        return self.sim.lsn

    def q(self, *a, **k):
        return None


class SimBench(B.Bench):
    """bench.Bench with every action in the VM simulated. plan: the allocated bytes of the configuration's
    filesystem at each reading (on ZFS, of the datasets: the pool's metadata and the blocks charged to no dataset
    move by the unit plan's "meta" and "other", {reading: bytes}); change() alters a unit's simulation, by
    configuration and rep."""
    base = 1100 * MIB
    plan = {"u0": 0, "u0b": 0, "at_fork": 8192, "u1": 300 * MIB, "u2": 4096}
    source_plan = {"u0": 0, "u0b": 0, "u1": 250 * MIB}
    change = staticmethod(lambda sim, cfg, rep: None)

    def __init__(self, *a, **k):
        super().__init__(*a, **k)
        self.src = Server(self)
        self.srcT.server = self.src
        self.lsn = 1000
        self.df_offset = {}
        SIM[:] = [self]

    def kill_all(self):
        pass

    def build_golden(self):
        self.rec("-", "setup", "-", "db_bytes", 1000 * MIB, "bytes", "")
        for k, v in (("max_wal_size_bytes", 2 * 1024**3), ("checkpoint_completion_target", "0.9"),
                     ("wal_segment_size_bytes", 16 * MIB)):
            self.rec("-", "setup", "-", k, v, "", "")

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
        if cfg.kind == "xfs":
            r = xfs_reading(alloc, self.df_offset.get(at, 65536))
        elif cfg.kind == "zfs":
            p = self.unit_plan
            r = zfs_reading(alloc, p.get("meta", {}).get(at, 0), p.get("other", {}).get(at, 0))
        else:
            r = READINGS[cfg.kind](alloc)
        return {**r, **{f"walfs_{k}": v for k, v in xfs_reading(200 * MIB).items()}}, 0

    def fork(self, cfg):
        f = B.Fork(cfg, None, "fork.log")
        f.target.server = Server(self)
        self.forkobj = f
        return f, 150 * 10**6, None

    def exclusive(self, cfg, f):
        ex = {"excl": self.unit_plan.get("excl", 8192)}
        return ex if cfg.kind in ("xfs", "btrfs") else {**ex, "clone_written": 8192, "snap_used": 0}

    def drop(self, cfg):
        self.forkobj = None

    def baseline(self, cfg, rep):
        self.rep, self.who = rep, "source"
        super().baseline(cfg, rep)

    def idle_unit(self, cfg, rep, rec=True):
        self.rep, self.who = rep, "fork"
        super().idle_unit(cfg, rep, rec)


class NoFs:
    """In place of fs.Xfs, fs.Zfs and fs.Btrfs: the simulation reads no filesystem, and nothing runs a command on the
    host."""

    def __init__(self, *a, **k):
        pass

    def settle(self):
        return 0


def run_main(quick=True, change=None, fail_at=None):
    """bench.main() on the simulation; returns (exit status, rows, summary.json or None, files in OUT). Besides the
    simulated actions, only what touches the VM is replaced: the commands (run, sudo), pgbench, the verification's
    queries, the clock and filesystems.verify (each filesystem's checks, tested in test_filesystems.py)."""
    RECORDSIZE_CHECKS.clear()
    CLOCK[0] = 0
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
        with mock.patch.object(B, "WORK", f"{d}/work"), mock.patch.object(B.C, "SOCK", f"{d}/sock"), \
                mock.patch.object(B, "Bench", cls), \
                mock.patch.object(B.fs, "Xfs", NoFs), mock.patch.object(B.fs, "Zfs", NoFs), \
                mock.patch.object(B.fs, "Btrfs", NoFs), mock.patch.object(B, "run", vm_run), \
                mock.patch.object(B, "sudo", vm_sudo), mock.patch.object(B, "mono_ns", lambda: CLOCK[0]), \
                mock.patch.object(B.C, "pgbench", vm_pgbench), mock.patch.object(B.C, "rowcount_hash", vm_rowcount_hash), \
                mock.patch.object(B.C, "independent", vm_independent), \
                mock.patch.object(B.FS, "verify", lambda run: ["filesystems checked (stand-in)"]), \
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
    def test_every_zfs_fork_has_its_recordsize_checked_and_no_other(self):
        """The clone takes the pool root's recordsize unless it is set on it; each ZFS fork, warm-ups included, is
        checked before its first reading."""
        run_main(quick=True)
        self.assertEqual(collections.Counter(RECORDSIZE_CHECKS), {"zfs8k": 1 + B.QUICK["reps"],
                                                                  "zfs128k": 1 + B.QUICK["reps"]})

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
        self.assertEqual(get("zfs8k_fork", "ds_after_writes_bytes"), {300 * MIB})
        self.assertEqual(get("zfs8k_fork", "pool_meta_after_writes_bytes"), {0})
        self.assertEqual(get("zfs8k_fork", "ds_left_after_drop_bytes"), {4096})
        self.assertEqual(get("xfs_fork", "ds_after_writes_bytes"), set())
        self.assertEqual(get("zfs8k_fork", "walfs_alloc_after_writes_bytes"), {0})
        for c in ("btrfs_snap", "btrfs_reflink"):     # the writes are data; the metadata does not move here
            self.assertEqual(get(f"{c}_fork", "data_after_writes_bytes"), {300 * MIB})
            self.assertEqual(get(f"{c}_fork", "meta_after_writes_bytes"), {0})
            self.assertEqual(get(f"{c}_fork", "excl_after_writes_bytes"), {8192})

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
        # on ZFS the datasets' part has XFS's bound
        self.assertCaught(self.only("zfs128k")(lambda s: s.unit_plan.update(u0b=20480)),
                          "a zfs_ds control difference of 20480")

    def test_zfs_control_bounds_are_its_parts_and_their_sums(self):
        """The datasets and the blocks charged to no dataset 16 KiB, the pool's own metadata 2 MiB; the root's used
        (datasets and metadata) and the headline (all three) the sums of their parts."""
        rows = run_main()[1]
        for metric, q, bound in (("ds_control_bytes", "zfs_ds", 16384),
                                 ("pool_other_control_bytes", "zfs_other", 16384),
                                 ("pool_meta_control_bytes", "zfs_meta", 2097152),
                                 ("zfsused_control_bytes", "zfs_used", 16384 + 2097152),
                                 ("alloc_control_bytes", "zfs", 16384 + 2097152 + 16384)):
            row = next(r for r in rows if r["method"] == "zfs8k_fork" and r["metric"] == metric)
            for v, caught in ((-bound, False), (-bound - 1, True)):
                with self.subTest(q=q, v=v):
                    row["value"] = str(v)
                    bad = check.check(rows, B.QUICK["min_n"])
                    self.assertEqual(any(f"a {q} control difference of {-v} bytes" in b for b in bad), caught, bad)
            row["value"] = "0"

    def test_rejected_run_a_pool_metadata_free_between_control_readings_is_within_the_bounds(self):
        """rejected/20261127-065642: zfs128k_source rep 2 failed on an alloc and root-used control of -589,824 bytes,
        48 of the pool's 12 KiB metadata steps, attributed to the pool's metadata: that run did not record the split,
        and in the probe's and the quick run's 108 control pairs the datasets moved by at most 8,192. The same move read
        by its parts: in the pool's metadata it passes, in the datasets it fails."""
        def at(change):
            return lambda sim, cfg, rep: change(sim) if (cfg.name, sim.who, rep) == ("zfs128k", "source", 2) else None
        rows = run_main(change=at(lambda s: s.unit_plan.update(meta={"u0b": -589824})))[1]
        self.assertEqual({r["metric"]: int(r["value"]) for r in rows if r["method"] == "zfs128k_source"
                          and r["experiment"] == "control" and r["rep"] == "2"},
                         {"alloc_control_bytes": -589824, "zfsused_control_bytes": -589824, "ds_control_bytes": 0,
                          "pool_meta_control_bytes": -589824, "pool_other_control_bytes": 0,
                          "walfs_alloc_control_bytes": 0, "walfs_df_control_bytes": 0})
        self.assertEqual(check.check(rows, B.QUICK["min_n"]), [])
        self.assertCaught(at(lambda s: s.unit_plan.update(u0b=-589824)), "a zfs_ds control difference of 589824")

    def test_rejected_run_a_pool_metadata_free_inside_a_forks_figures_leaves_the_datasets_figures_steady(self):
        """rejected/20261127-065642: zfs8k_fork rep 1 read 208,896 allocated and 77,824 root-used at the fork (the
        other reps 774,144 to 815,104) and -1,007,616 left after the drop (the others +110,592 to +233,472), with
        nothing flagged, attributed to the pool's metadata shrinking between the readings (that run did not record
        the split). Simulated so: the datasets' figures are the same in every rep, the run passes, and the summary's
        datasets' row reads them."""
        def change(sim, cfg, rep):
            if (cfg.name, sim.who) == ("zfs8k", "fork"):
                sim.unit_plan.update(at_fork=794624, u2=110592)
                if rep == 1:
                    sim.unit_plan.update(meta={"at_fork": 77824 - 794624, "u2": -1007616 - 110592},
                                         other={"at_fork": 131072})
        rows = run_main(change=change)[1]
        get = lambda k: {r["rep"]: int(r["value"]) for r in rows if r["method"] == "zfs8k_fork" and r["metric"] == k}
        self.assertEqual(get("alloc_at_fork_bytes"), {"1": 208896, "2": 794624})
        self.assertEqual(get("zfsused_at_fork_bytes"), {"1": 77824, "2": 794624})
        self.assertEqual(get("left_after_drop_bytes"), {"1": -1007616, "2": 110592})
        self.assertEqual(get("ds_at_fork_bytes"), {"1": 794624, "2": 794624})
        self.assertEqual(get("ds_left_after_drop_bytes"), {"1": 110592, "2": 110592})
        self.assertEqual(check.check(rows, B.QUICK["min_n"]), [])
        self.assertIn("| ZFS fork: datasets' used at the fork (KiB) | - | 776 (776-776, n=2) | 8 (8-8, n=2) | - | - |",
                      check.summary(rows, []))

    def test_btrfs_control_bounds_are_database_forks(self):
        """Data 16 KiB and metadata 64 KiB: database-fork's CONTROL_BOUND for Btrfs."""
        self.assertCaught(self.only("btrfs_snap")(lambda s: s.unit_plan.update(u0b=20480)),
                          "a btrfs_data control difference of 20480")
        rows = run_main()[1]
        for metric, q, bound in (("meta_control_bytes", "btrfs_meta", 65536), ("control_excl_bytes", "btrfs_excl", 16384),
                                 ("alloc_control_bytes", "btrfs", 16384 + 65536)):
            row = next(r for r in rows if r["method"] == "btrfs_reflink_fork" and r["metric"] == metric)
            for v, caught in ((bound, False), (bound + 1, True)):
                with self.subTest(q=q, v=v):
                    row["value"] = str(v)
                    bad = check.check(rows, B.QUICK["min_n"])
                    self.assertEqual(any(f"a {q} control difference of {v}" in b for b in bad), caught, bad)
            row["value"] = "0"

    def test_a_fork_with_wrong_rows_or_not_independent(self):
        for k in ("complete", "independent"):
            with self.subTest(k=k):
                self.assertCaught(self.only("btrfs_reflink")(lambda s: s.unit_plan.update({k: 0})),
                                  f"btrfs_reflink_fork idle_ckpt rep 1: {k} = 0")

    def test_disk_figure_below_minus_the_noise_floor(self):
        self.assertCaught(self.only("xfs")(lambda s: s.unit_plan.update(at_fork=-1 * MIB)),
                          "alloc_at_fork_bytes = -1048576, below minus the noise floor")
        self.assertCaught(self.only("zfs8k")(lambda s: s.unit_plan.update(at_fork=-1 * MIB)),
                          "ds_at_fork_bytes = -1048576, below minus the noise floor")

    def test_figures_holding_the_wal_or_the_pools_metadata_are_not_floor_gated(self):
        """The WAL filesystem's, the pool's metadata, the blocks charged to no dataset, and ZFS's headline and root
        used, which hold the metadata: any of them far below zero passes. The datasets' figures and the other
        filesystems' headline are gated."""
        def waived(r):
            k = r["metric"]
            return r["experiment"] != "control" and k.endswith("_bytes") and (
                k.startswith(("walfs_alloc_", "pool_other_", "pool_meta_"))
                or (r["method"].startswith("zfs") and k.startswith(("alloc_", "zfsused_"))))
        rows = run_main()[1]
        hit = [r for r in rows if waived(r)]
        self.assertTrue({"pool_meta_at_fork_bytes", "alloc_at_fork_bytes", "zfsused_after_writes_bytes",
                         "walfs_alloc_after_writes_bytes"} <= {r["metric"] for r in hit})
        for r in hit:
            r["value"] = str(-50 * MIB)
        self.assertEqual(check.check(rows, B.QUICK["min_n"]), [])
        for method, metric in (("zfs8k_fork", "ds_after_writes_bytes"), ("btrfs_snap_fork", "alloc_at_fork_bytes")):
            with self.subTest(metric=metric):
                row = next(r for r in rows if r["method"] == method and r["metric"] == metric)
                row["value"] = str(-50 * MIB)
                self.assertIn(f"{method} idle_ckpt rep {row['rep']}: {metric} = {-50 * MIB}, below minus the noise "
                              "floor 0", check.check(rows, B.QUICK["min_n"]))

    def test_what_the_drop_leaves_is_recorded_without_gating(self):
        """README.md "Comparing the filesystems": left_after_drop_bytes and ds_left_after_drop_bytes are recorded,
        not gated. A fork unit whose source ends 16 KiB below where it started, beyond every floor of this run,
        passes."""
        rows = run_main(change=lambda sim, cfg, rep: sim.unit_plan.update(u2=-16384)
                        if (cfg.name, sim.who, rep) in (("zfs8k", "fork", 1), ("xfs", "fork", 1)) else None)[1]
        get = lambda m, k: {int(r["value"]) for r in rows if r["method"] == m and r["rep"] == "1" and r["metric"] == k}
        self.assertEqual(get("zfs8k_fork", "ds_left_after_drop_bytes"), {-16384})
        self.assertEqual(get("xfs_fork", "left_after_drop_bytes"), {-16384})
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

    def test_a_write_test_at_or_above_the_checkpoint_trigger(self):
        """The comparison assumes no checkpoint during a write test (README.md "Method"): a fork's or a source's write
        test whose WAL reaches the trigger, 1040 MiB with the golden copy's settings, fails the run; one byte less
        passes."""
        trigger = 1040 * MIB
        for name, who in (("zfs8k", "fork"), ("btrfs_snap", "source")):
            for wal, caught in ((trigger, True), (trigger - 1, False)):
                with self.subTest(name=name, who=who, wal=wal):
                    bad = failures(lambda sim, cfg, rep: sim.unit_plan.update(wal=wal)
                                   if (cfg.name, sim.who, rep) == (name, who, 1) else None)
                    self.assertEqual(bad, [f"{name}_{who} idle_ckpt rep 1: the write test wrote {wal} bytes of WAL, at "
                                           f"or above the checkpoint trigger {trigger}: a checkpoint may have run during "
                                           "it"] if caught else [])

    def test_the_checkpoint_trigger_is_postgresqls_from_the_settings(self):
        """CheckPointSegments (xlog.c) is max_wal_size in segments over 1 + checkpoint_completion_target, rounded down;
        the trigger is two segments less."""
        def rows(max_wal, cct, seg=16 * MIB):
            return [{"experiment": "setup", "metric": k, "value": str(v)} for k, v in
                    (("max_wal_size_bytes", max_wal), ("checkpoint_completion_target", cct),
                     ("wal_segment_size_bytes", seg))]
        for max_wal, cct, seg, want in ((2 * 1024**3, 0.9, 16 * MIB, 1040 * MIB),    # 128 / 1.9: 67 segments
                                        (1024**3, 0.9, 16 * MIB, 496 * MIB),         # 64 / 1.9: 33
                                        (2 * 1024**3, 0.5, 16 * MIB, 1328 * MIB),    # 128 / 1.5: 85
                                        (2 * 1024**3, 0.9, 64 * MIB, 896 * MIB)):    # 32 / 1.9: 16
            with self.subTest(max_wal=max_wal, cct=cct, seg=seg):
                self.assertEqual(check.checkpoint_trigger(rows(max_wal, cct, seg)), want)
        self.assertIsNone(check.checkpoint_trigger(rows(2 * 1024**3, 0.9)[1:]))

    def test_the_checkpoint_triggers_settings_not_recorded(self):
        for k in check.CHECKPOINT_SETTINGS:
            with self.subTest(k=k):
                rows = [r for r in run_main()[1] if r["metric"] != k]
                self.assertIn("the settings of the checkpoint trigger were not recorded: max_wal_size_bytes, "
                              "checkpoint_completion_target, wal_segment_size_bytes", check.check(rows, 2))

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
        ungated_ok = ("settle_freed_", "left_after_drop_bytes", "ds_left_after_drop_bytes", "wal_at_fork_bytes",
                      "wal_writes_bytes")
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
            with mock.patch.object(B.C, "wait_released", waited.append), \
                    mock.patch.object(B.C, "check_maintenance", lambda s, when: checked.append(when)), \
                    mock.patch.object(B.fs, "stable_reading", stable_reading):
                self.assertEqual(b.reading(B.Config(name), "u0"), ({"alloc": 1}, 0))
        self.assertEqual(waited, [B.FS.XFS_MNT, B.FS.ZFS_MNT, B.FS.ZFS_MNT, B.FS.BTRFS_MNT, B.FS.BTRFS_MNT])
        self.assertEqual(len(checked), 5)

    def test_every_live_server_is_checkpointed_before_the_reading(self):
        """A checkpoint writes the dirty pages, so a reading without one would miss what is still in shared_buffers."""
        events = []

        class Srv:
            def __init__(self, name):
                self.name = name

            def checkpoint(self):
                events.append(f"checkpoint {self.name}")
        b = B.Bench.__new__(B.Bench)
        b.src, b.wal = Srv("source"), object()
        b.forkobj = types.SimpleNamespace(running=True, target=types.SimpleNamespace(server=Srv("fork")))

        def stable_reading(data, wal, before_try, **k):
            events.append("reading")
            return {"alloc": 1}, 0
        with mock.patch.object(B.fs, "stable_reading", stable_reading):
            b.reading(B.Config("btrfs_snap"), "u1")
        self.assertEqual(events, ["checkpoint source", "checkpoint fork", "reading"])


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


class Settings(unittest.TestCase):
    def test_settings_name_every_configurations_method_and_the_write_test_of_each_run(self):
        """settings.txt is written on every real run before the first unit; a configuration it cannot name stops the
        run."""
        texts = {"xfs": "XFS, block size 4096, a copy by cp -a --reflink=always",
                 "zfs8k": "ZFS, recordsize 8192 on the source's dataset and on the clone",
                 "zfs128k": "ZFS, recordsize 131072 on the source's dataset and on the clone",
                 "btrfs_snap": "Btrfs, a snapshot of the source's subvolume",
                 "btrfs_reflink": "Btrfs, a copy by cp -a --reflink=always of the source's subvolume"}
        for p, n, limit in ((B.QUICK, 9000, 30), (B.FULL, 30000, 180)):
            with self.subTest(n=n), tempfile.TemporaryDirectory() as d, \
                    mock.patch.object(B.FS, "verify", lambda run: ["/mnt/ff-xfs: checked"]):
                B.settings(d, p)
                with open(f"{d}/settings.txt") as f:
                    lines = f.read().splitlines()
            self.assertEqual(lines, ["/mnt/ff-xfs: checked"] + [f"configuration {c}: {texts[c]}" for c in B.CONFIGS] + [
                f"write test: pgbench -n -c 4 -j 4 -t {n} ({n} transactions per client, {4 * n} in all), the same in "
                f"every unit; stopped and the unit failed at {limit} s"])


class Budget(unittest.TestCase):
    """run.sh stops the bench past LIMIT_S (exit 4). A run whose write tests each run to their own limit, and so fail
    as such, must still end before it, so that the run fails its checks rather than being cut off. The overheads are
    estimates, not measured: per unit, the warm-ups (which write nothing) included, the source's copy, the row-count
    pass, the readings and settles, the fork and the drop; and once the golden copy and the harness's overhead."""
    UNIT_OVERHEAD_S = {"full": 120, "quick": 40}
    SETUP_S = {"full": 300, "quick": 60}

    def test_every_write_test_at_its_limit_still_fits_the_run_limit(self):
        with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "run.sh")) as f:
            text = f.read()
        limits = {"full": int(re.search(r"^LIMIT_S=(\d+)", text, re.M).group(1)),
                  "quick": int(re.search(r"--quick\).* LIMIT_S=(\d+)", text).group(1))}
        for run, p in (("full", B.FULL), ("quick", B.QUICK)):
            units = len(B.UNITS) * p["reps"]     # every recorded unit, fork or baseline, runs one write test
            warmups = len(B.CONFIGS)
            worst = units * p["write_timeout_s"] + (units + warmups) * self.UNIT_OVERHEAD_S[run] + self.SETUP_S[run]
            with self.subTest(run=run):
                self.assertLessEqual(worst, limits[run])


class Summary(unittest.TestCase):
    def test_summary_has_a_column_per_configuration_and_the_forks_cost_beyond_the_source(self):
        rows = run_main()[1]
        s = check.summary(rows, [])
        self.assertIn("| figure | xfs | zfs8k | zfs128k | btrfs_snap | btrfs_reflink |", s)
        self.assertIn("| fork: allocated after the writes (MiB) | 300.0 (300.0-300.0, n=2) |", s)
        self.assertIn("difference of the medians (MiB) | 50.0 | 50.0 | 50.0 | 50.0 | 50.0 |", s)
        self.assertIn("Checks: all passed", s)

    def test_zfs_parts_add_up_to_each_allocated_row_and_the_cost_is_also_given_by_parts(self):
        """The quick run of the split, zfs8k fork: +108 KiB of pool metadata and +128 KiB charged to no dataset at the
        fork, +336 and +12 after the writes, 128 KiB of the latter freed by the drop, so 116 KiB fewer left after it
        than before the fork, which is what takes the allocated figure left after the drop below zero. The pool's
        parts left after the drop are after the writes less freed by the drop."""
        def change(sim, cfg, rep):
            if cfg.name == "zfs8k" and sim.who == "fork":
                sim.unit_plan.update(meta={"at_fork": 110592, "u1": 344064, "u2": 53248},
                                     other={"at_fork": 131072, "u1": 12288, "u2": -118784})
            elif cfg.name == "zfs8k":
                sim.unit_plan.update(meta={"u1": 12288})
        s = check.summary(run_main(change=change)[1], [])
        z = lambda v8, v128: f" | - | {v8} | {v128} | - | - |"
        n2 = lambda v: f"{v} ({v}-{v}, n=2)"
        for row in ("| fork: allocated at the fork (MiB) | " + " | ".join(n2(v) for v in ("0.0", "0.2", "0.0")) + " |",
                    "| ZFS fork: datasets' used at the fork (KiB)" + z(n2(8), n2(8)),
                    "| ZFS fork: pool's own metadata at the fork (KiB)" + z(n2(108), n2(0)),
                    "| ZFS fork: blocks charged to no dataset at the fork (KiB)" + z(n2(128), n2(0)),
                    "| ZFS fork: datasets' used after the writes (MiB)" + z(n2("300.0"), n2("300.0")),
                    "| ZFS fork: pool's own metadata after the writes (KiB)" + z(n2(336), n2(0)),
                    "| ZFS fork: blocks charged to no dataset after the writes (KiB)" + z(n2(12), n2(0)),
                    "| ZFS source never forked: datasets' used after the same writes (MiB)"
                    + z(n2("250.0"), n2("250.0")),
                    "| ZFS source never forked: pool's own metadata after the same writes (KiB)" + z(n2(12), n2(0)),
                    "| ZFS source never forked: blocks charged to no dataset after the same writes (KiB)"
                    + z(n2(0), n2(0)),
                    "| ZFS fork: datasets' used freed by its drop (MiB)" + z(n2("300.0"), n2("300.0")),
                    "| ZFS fork: pool's own metadata freed by its drop (KiB)" + z(n2(284), n2(0)),
                    "| ZFS fork: blocks charged to no dataset freed by its drop (KiB)" + z(n2(128), n2(0)),
                    "| fork: allocated after the drop less before the fork (KiB) | 4 (4-4, n=2) | -60 (-60--60, n=2) |",
                    "| ZFS fork: datasets' used after the drop less before the fork (KiB)" + z(n2(4), n2(4)),
                    "| ZFS fork: pool's own metadata after the drop less before the fork (KiB)" + z(n2(52), n2(0)),
                    "| ZFS fork: blocks charged to no dataset after the drop less before the fork (KiB)"
                    + z("-116 (-116--116, n=2)", n2(0)),
                    "| ZFS fork: at the fork, by parts: the medians of its three parts' rows, summed (KiB)" + z(244, 8),
                    "| ZFS fork: after the writes, by parts: the medians of its three parts' rows, summed (MiB)"
                    + z("300.3", "300.0"),
                    "| ZFS source never forked: after the same writes, by parts: the medians of its three parts' rows, "
                    "summed (MiB)" + z("250.0", "250.0"),
                    "| ZFS fork's cost beyond the same writes on a source never forked, by parts: difference of the "
                    "sums (MiB)" + z("50.3", "50.0")):
            self.assertIn(row, s)

    def test_summary_shows_the_write_tests_equal_work_with_its_transactions_and_time(self):
        s = check.summary(run_main()[1], [])
        self.assertIn("pgbench -t 9000 for each of 4 clients, 36000 transactions in all.", s)
        self.assertIn("| fork: write test, transactions (count) | 36000 (36000-36000, n=2) |", s)
        self.assertIn("| source: write test, elapsed (s) | 20.0 (20.0-20.0, n=2) |", s)
        self.assertIn("| fork: write test (tps) | 900.5 (900.5-900.5, n=2) |", s)

    def test_summary_shows_the_checkpoint_trigger_and_each_units_write_tests_at_or_above_it(self):
        rows = run_main(change=lambda sim, cfg, rep: sim.unit_plan.update(wal=1040 * MIB)
                        if (cfg.name, sim.who, rep) == ("xfs", "source", 2) else None)[1]
        s = check.summary(rows, [])
        self.assertIn("Checkpoint trigger: 1040 MiB of WAL in a write test, from max_wal_size 2048 MiB and "
                      "checkpoint_completion_target 0.9; a write test at or above it fails the run", s)
        self.assertIn("| fork: write tests with WAL at or above the checkpoint trigger | 0 of 2 | 0 of 2 | 0 of 2 | "
                      "0 of 2 | 0 of 2 |", s)
        self.assertIn("| source: write tests with WAL at or above the checkpoint trigger | 1 of 2 | 0 of 2 | 0 of 2 | "
                      "0 of 2 | 0 of 2 |", s)
        self.assertIn("| source: WAL written by the write test (MiB) | 565.0 (90.0-1040.0, n=2) | 90.0 (90.0-90.0, n=2) |",
                      s)


class Recorder:
    """A raw.csv in memory: rows of (method, metric, value, note)."""

    err_note = staticmethod(B.C.Rec.err_note)

    def __init__(self):
        self.rows = []

    def __call__(self, method, exp, rep, metric, value, unit, note="", k=""):
        self.rows.append((method, metric, str(value), note))

    def metrics(self):
        return {m: (v, n) for _, m, v, n in self.rows}


def lsn_server():
    box = types.SimpleNamespace(n=1000)

    def lsn():
        box.n += 4096
        return box.n
    return types.SimpleNamespace(lsn=lsn)


class WriteTest(unittest.TestCase):
    """Bench.write_test as bench.py has it, pgbench replaced."""

    def run_test(self, answer, p=B.QUICK):
        b = B.Bench.__new__(B.Bench)
        b.p, b.logs, b.rec = p, "/nonexistent", Recorder()
        asked = []

        def pgbench(t, args, logfile, timeout=None):
            asked.append((args, timeout))
            if isinstance(answer, Exception):
                raise answer
            return answer
        with mock.patch.object(B.C, "pgbench", pgbench):
            b.write_test(types.SimpleNamespace(server=lsn_server()), "btrfs_snap_fork", "idle_ckpt", 1)
        return asked, b.rec.metrics()

    @staticmethod
    def out(done):
        return f"number of clients: 4\nnumber of transactions actually processed: {done}/{done}\ntps = 812.4 (without initial connection time)\n"

    def test_every_unit_runs_the_same_transactions_and_records_them_with_tps_and_elapsed_time(self):
        for p, n in ((B.QUICK, 9000), (B.FULL, 30000)):
            with self.subTest(n=n):
                asked, m = self.run_test(("812.4", self.out(4 * n)), p)
                self.assertEqual(asked, [(["-n", "-c", "4", "-j", "4", "-t", str(n)], p["write_timeout_s"])])
                self.assertEqual(m["write_tps"][0], "812.4")
                self.assertEqual(m["write_xacts"][0], str(4 * n))
                self.assertRegex(m["write_elapsed_s"][0], r"^\d+\.\d$")
                self.assertEqual(m["wal_writes_bytes"][0], "4096")
                self.assertNotIn("failed", m)

    def test_a_write_test_past_its_time_fails_the_unit(self):
        _, m = self.run_test(B.subprocess.TimeoutExpired("pgbench", 50))
        self.assertEqual(m["failed"], ("1", "write test: pgbench -n -c 4 -j 4 -t 9000 did not finish within 30 s"))
        self.assertNotIn("write_tps", m)

    def test_another_number_of_transactions_fails_the_unit(self):
        for out, says in ((self.out(35999), "processed 35999 transactions, not 36000"),
                          ("tps = 812.4\n", "processed an unknown number of transactions, not 36000")):
            with self.subTest(says=says):
                _, m = self.run_test(("812.4", out))
                self.assertIn(says, m["failed"][1])
                self.assertNotIn("write_tps", m)

    def test_a_write_test_without_a_result_fails_the_unit(self):
        _, m = self.run_test((None, "pgbench: error: connection to server failed"))
        self.assertIn("write test: pgbench: error: connection", m["failed"][1])


class Verify(unittest.TestCase):
    """Bench.verify as bench.py has it, the queries replaced."""

    def verify(self, fork_rows, independent):
        b = B.Bench.__new__(B.Bench)
        b.rec, b.srcT = Recorder(), "source"
        f = types.SimpleNamespace(target="fork")
        with mock.patch.object(B.C, "rowcount_hash", lambda t: "8:abc" if t == "source" else fork_rows), \
                mock.patch.object(B.C, "independent", lambda fork, parent, tag: independent):
            b.verify(f, "xfs_fork", "idle_ckpt", 1)
        return b.rec.metrics()

    def test_a_fork_with_the_parents_rows_and_its_own_markers_is_complete_and_independent(self):
        m = self.verify("8:abc", "ok")
        self.assertEqual((m["complete"][0], m["independent"][0]), ("1", "1"))

    def test_a_fork_with_other_row_counts_is_not_complete(self):
        self.assertEqual(self.verify("8:abd", "ok")["complete"], ("0", "row counts differ from the parent's"))

    def test_a_fork_that_sees_the_parents_marker_is_not_independent(self):
        self.assertEqual(self.verify("8:abc", "marker pattern 0111, expected 0011")["independent"],
                         ("0", "marker pattern 0111, expected 0011"))


class Commands:
    """Recording stand-ins for bench.py's run and sudo. A command that makes a dataset, subvolume or snapshot makes
    its directory, as the real one would."""

    def __init__(self, cfg):
        self.cfg, self.runs, self.sudos = cfg, [], []

    def made(self, args):
        if "create" in args:
            os.makedirs(self.cfg.src, exist_ok=True)
        if "clone" in args or args[:3] == ["btrfs", "subvolume", "snapshot"]:
            os.makedirs(self.cfg.fork, exist_ok=True)

    def run(self, args, check=True, **k):
        self.runs.append(list(args))
        self.made(list(args))
        return types.SimpleNamespace(returncode=0, stdout="", stderr="")

    def sudo(self, *args, check=True, timeout=None):
        self.sudos.append(list(args))
        self.made(list(args))
        return types.SimpleNamespace(returncode=0, stdout="", stderr="")


class Actions(unittest.TestCase):
    """fresh_source, fork and drop as bench.py has them, each configuration, in a temporary directory in place of the
    filesystems, with the commands recorded."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        d = self.tmp.name
        for x in ("logs", "wal", "golden/base", "golden/pg_wal"):
            os.makedirs(f"{d}/{x}")
        open(f"{d}/golden/PG_VERSION", "w").close()
        self.src_wal, self.fork_wal = f"{d}/wal/src", f"{d}/wal/fork"
        for p in (mock.patch.object(B, "SRC_WAL", self.src_wal), mock.patch.object(B, "FORK_WAL", self.fork_wal)):
            p.start()
            self.addCleanup(p.stop)

    def setup(self, name):
        d = self.tmp.name
        cfg = B.Config(name)
        cfg.src, cfg.fork = f"{d}/{name}-src", f"{d}/{name}-fork"
        cmd = Commands(cfg)
        b = B.Bench.__new__(B.Bench)
        b.logs, b.golden, b.forkobj, b.started = f"{d}/logs", f"{d}/golden", None, []
        b.kill_all = lambda: None
        b.start_cluster = lambda datadir, logfile: b.started.append(datadir)
        for p in (mock.patch.object(B, "run", cmd.run), mock.patch.object(B, "sudo", cmd.sudo)):
            p.start()
            self.addCleanup(p.stop)
        return cfg, cmd, b

    def test_the_source_is_a_real_copy_of_the_golden_cluster_with_its_wal_on_the_wal_filesystem(self):
        """--reflink=never: a source sharing blocks with the golden copy would make a fork's cost look smaller."""
        made = {"xfs": None, "zfs8k": ["zfs", "create", "-o", "recordsize=8192", "mfff/src"],
                "zfs128k": ["zfs", "create", "-o", "recordsize=131072", "mfff/src"]}
        for name in B.CONFIGS:
            with self.subTest(name=name):
                cfg, cmd, b = self.setup(name)
                b.fresh_source(cfg)
                g = b.golden
                self.assertEqual([c for c in cmd.runs if c[0] == "cp"],
                                 [["cp", "-a", "--reflink=never", f"{g}/PG_VERSION", f"{cfg.src}/"],
                                  ["cp", "-a", "--reflink=never", f"{g}/base", f"{cfg.src}/"],
                                  ["cp", "-a", "--reflink=never", f"{g}/pg_wal", self.src_wal]])
                self.assertEqual(os.readlink(f"{cfg.src}/pg_wal"), self.src_wal)
                creates = [c for c in cmd.sudos if "create" in c]
                want = made.get(name, ["btrfs", "subvolume", "create", cfg.src])
                self.assertEqual(creates, [want] if want else [])
                self.assertIn(["sh", "-c", "echo 3 > /proc/sys/vm/drop_caches"], cmd.sudos)
                self.assertEqual(b.started, [cfg.src])
                os.unlink(self.src_wal) if os.path.islink(self.src_wal) else None

    def fork(self, name):
        cfg, cmd, b = self.setup(name)
        os.makedirs(cfg.src)
        proc = types.SimpleNamespace(poll=lambda: None)
        with mock.patch.object(B.subprocess, "Popen", lambda *a, **k: proc), \
                mock.patch.object(B.C, "first_answer", lambda t, deadline, alive=None: B.mono_ns() + 5):
            f, el, err = b.fork(cfg)
        self.assertIsNone(err)
        self.assertEqual(os.readlink(f"{cfg.fork}/pg_wal"), self.fork_wal)
        return cfg, cmd

    def test_the_fork_shares_its_blocks_with_the_source_by_each_configurations_method(self):
        wal = ["cp", "-a", "--reflink=always", None, None]
        for name in B.CONFIGS:
            with self.subTest(name=name):
                cfg, cmd = self.fork(name)
                wal[3:] = self.src_wal, self.fork_wal
                share = {"xfs": [["cp", "-a", "--reflink=always", f"{cfg.src}/.", f"{cfg.fork}/"]],
                         "btrfs_reflink": [["cp", "-a", "--reflink=always", f"{cfg.src}/.", f"{cfg.fork}/"]],
                         # as the user, as database-fork took it
                         "btrfs_snap": [["btrfs", "subvolume", "snapshot", cfg.src, cfg.fork]],
                         "zfs8k": [["sudo", "-n", "zfs", "snapshot", "mfff/src@fork"],
                                   ["sudo", "-n", "zfs", "clone", "-o", "recordsize=8192", "mfff/src@fork", "mfff/fork"]],
                         "zfs128k": [["sudo", "-n", "zfs", "snapshot", "mfff/src@fork"],
                                     ["sudo", "-n", "zfs", "clone", "-o", "recordsize=131072", "mfff/src@fork",
                                      "mfff/fork"]]}[name]
                self.assertEqual(cmd.runs, share + [wal])
                self.assertEqual(cmd.sudos, [])
                os.rmdir(self.fork_wal) if os.path.isdir(self.fork_wal) else None

    def test_the_drop_removes_the_fork_by_its_method_and_its_wal(self):
        for name in B.CONFIGS:
            with self.subTest(name=name):
                cfg, cmd, b = self.setup(name)
                os.makedirs(cfg.fork)
                os.makedirs(self.fork_wal)
                b.drop(cfg)
                want = {"btrfs_snap": [["btrfs", "subvolume", "delete", cfg.fork]],
                        "zfs8k": [["zfs", "destroy", "mfff/fork"], ["zfs", "destroy", "mfff/src@fork"]],
                        "zfs128k": [["zfs", "destroy", "mfff/fork"], ["zfs", "destroy", "mfff/src@fork"]]}.get(name, [])
                self.assertEqual(cmd.sudos, want)
                self.assertFalse(os.path.lexists(self.fork_wal))
                if name in ("xfs", "btrfs_reflink"):
                    self.assertFalse(os.path.lexists(cfg.fork))

    def test_what_is_left_after_the_drop_is_the_forks_directory_or_its_datasets_and_its_wal(self):
        """On XFS and Btrfs the fork is a directory; on ZFS a clone and a snapshot, whose mount point is not counted."""
        listed = ns("mfff/src\nmfff/fork\nmfff/src@fork\n")
        for name, want in (("xfs", 2), ("btrfs_snap", 2), ("btrfs_reflink", 2), ("zfs8k", 3), ("zfs128k", 3)):
            with self.subTest(name=name):
                cfg, cmd, b = self.setup(name)
                os.makedirs(cfg.fork)
                os.makedirs(self.fork_wal, exist_ok=True)
                with mock.patch.object(B, "sudo", lambda *a, **k: listed):
                    self.assertEqual(b.left_after_drop(cfg, types.SimpleNamespace(files=[])), want)
                    # each of the fork's files still there counts too, and one that is gone does not
                    kept, gone = f"{cfg.fork}/base", f"{cfg.fork}/PG_VERSION"
                    os.makedirs(kept)
                    self.assertEqual(b.left_after_drop(cfg, types.SimpleNamespace(files=[kept, gone])), want + 1)

    def test_kill_all_removes_the_btrfs_source_and_fork_and_every_other_leftover(self):
        d = self.tmp.name
        b = self.setup("btrfs_snap")[2]
        mnts = {k: f"{d}/{k}" for k in ("XFS_MNT", "ZFS_MNT", "BTRFS_MNT")}
        left = [f"{mnts[m]}/{x}" for m in ("XFS_MNT", "BTRFS_MNT") for x in ("src", "fork")] + [self.src_wal, self.fork_wal]
        for x in left:
            os.makedirs(x)
        removed, real = [], B.remove_dir
        with mock.patch.multiple(B.FS, **mnts), mock.patch.object(B.time, "sleep", lambda s: None), \
                mock.patch.object(B, "remove_dir", lambda p: (removed.append(p), real(p, ino=lambda q: 257))):
            B.Bench.kill_all(b)
        self.assertEqual(removed, [f"{mnts['BTRFS_MNT']}/fork", f"{mnts['BTRFS_MNT']}/src"])
        self.assertEqual([x for x in left if os.path.lexists(x)], [])

    def test_the_forks_own_bytes_are_read_by_each_filesystems_tool(self):
        """XFS: filefrag, Btrfs: btrfs filesystem du (each fs.exclusive over the fork's files); ZFS: the clone's and
        the snapshot's properties."""
        for name in B.CONFIGS:
            with self.subTest(name=name):
                cfg, calls = B.Config(name), []
                cfg.fsobj = types.SimpleNamespace(
                    exclusive=lambda files: calls.append(("exclusive", files)) or {"exclusive": 12288, "files": 2},
                    props=lambda ds, keys: calls.append(("props", ds)) or {"used": 5, "written": 7})
                got = B.Bench.exclusive(B.Bench.__new__(B.Bench), cfg, types.SimpleNamespace(files=["a", "b"]))
                if cfg.kind == "zfs":
                    self.assertEqual(got, {"excl": 5, "clone_written": 7, "snap_used": 5})
                    self.assertEqual(calls, [("props", "mfff/fork"), ("props", "mfff/src@fork")])
                else:
                    self.assertEqual(got, {"excl": 12288})
                    self.assertEqual(calls, [("exclusive", ["a", "b"])])

    def test_a_leftover_subvolume_is_deleted_as_one_and_a_directory_removed(self):
        cfg, cmd, _ = self.setup("btrfs_snap")
        os.makedirs(cfg.fork)
        os.makedirs(cfg.src)
        B.remove_dir(cfg.fork, ino=lambda p: 256)     # the inode number of every Btrfs subvolume's root
        B.remove_dir(cfg.src, ino=lambda p: 257)
        B.remove_dir(f"{self.tmp.name}/absent")
        self.assertEqual(cmd.sudos, [["btrfs", "subvolume", "delete", cfg.fork]])
        self.assertFalse(os.path.lexists(cfg.src))


if __name__ == "__main__":
    unittest.main(verbosity=1)
