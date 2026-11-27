"""Offline tests of vm/fs.py: how each filesystem is settled and read, and when a reading is accepted, against
stand-ins for the commands and system calls.

    python3 -I vm/test_fs.py
"""
import os
import sys
import tempfile
import unittest
from types import SimpleNamespace

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fs  # noqa: E402
import test_figures as TF  # noqa: E402


def ok(out=""):
    return SimpleNamespace(returncode=0, stdout=out, stderr="")


class FakeXfs:
    """An XFS filesystem whose free blocks the test sets; `prealloc -s` gives back `prealloc` blocks once."""

    def __init__(self, free=6000000, prealloc=0):
        self.free, self.prealloc, self.calls, self.syncs = free, prealloc, [], 0

    def sh(self, args):
        self.calls.append(args)
        if args[0] == "xfs_info":
            return ok(TF.XFS_INFO)
        if args[2] == "freesp -s":
            return ok(TF.freesp(self.free))
        if args[2] == "prealloc -s":
            self.free, self.prealloc = self.free + self.prealloc, 0
            return ok()
        raise AssertionError(args)

    def statvfs(self, mnt):
        return TF.statvfs(6275072, self.free - 16384)

    def sync(self):
        self.syncs += 1

    def make(self):
        return fs.Xfs("/mnt/ff-xfs", sh=self.sh, statvfs=self.statvfs, sync=self.sync)


class Xfs(unittest.TestCase):
    def test_reading_counts_allocated_blocks_by_the_btrees_and_by_statfs(self):
        r = FakeXfs(free=6000000).make().read()
        self.assertEqual(r, {"alloc": (6291456 - 6000000) * 4096, "df": (6275072 - 6000000 + 16384) * 4096})

    def test_settle_syncs_drops_preallocations_and_returns_what_they_held(self):
        f = FakeXfs(prealloc=25)
        x = f.make()
        self.assertEqual(x.settle(), 25 * 4096)
        self.assertEqual(x.read()["alloc"], (6291456 - 6000025) * 4096)
        self.assertGreaterEqual(f.syncs, 2)
        self.assertIn(["xfs_spaceman", "-c", "prealloc -s", "/mnt/ff-xfs"], f.calls)

    def test_a_failing_command_is_unsettled_not_zero(self):
        x = fs.Xfs("/m", sh=lambda a: SimpleNamespace(returncode=1, stdout="", stderr="xfs_spaceman: permission denied"),
                   statvfs=lambda m: None, sync=lambda: None)
        with self.assertRaisesRegex(fs.Unsettled, "permission denied"):
            x.read()

    def test_exclusive_walks_files_and_directories_and_skips_links(self):
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(f"{d}/base/5")
            for p in ("PG_VERSION", "base/5/16384", "base/5/16385"):
                open(f"{d}/{p}", "w").close()
            os.symlink("/elsewhere", f"{d}/pg_wal")
            asked = []

            def run(args):
                asked.extend(args[2:])
                return ok(TF.filefrag(*[(p, 4096, [(2, None, "shared"), (1, None, "last,eof")]) for p in args[2:]]))
            paths = [os.path.join(d, e) for e in os.listdir(d)]
            got = fs.Xfs("/m").exclusive(paths, run=run)
        self.assertEqual(sorted(os.path.relpath(p, d) for p in asked), ["PG_VERSION", "base/5/16384", "base/5/16385"])
        self.assertEqual(got, {"shared": 3 * 2 * 4096, "exclusive": 3 * 4096, "files": 3, "extents": 6})

    def test_exclusive_refuses_filefrag_output_missing_a_file(self):
        with tempfile.TemporaryDirectory() as d:
            for p in ("a", "b"):
                open(f"{d}/{p}", "w").close()
            run = lambda args: ok(TF.filefrag((args[2], 4096, [(1, None, "last,eof")])))
            with self.assertRaisesRegex(fs.Unsettled, "1 files of 2"):
                fs.Xfs("/m").exclusive([f"{d}/a", f"{d}/b"], run=run)


class FakeBtrfs:
    """A Btrfs filesystem whose df and du answers the test sets; every command and sync is logged in order."""

    def __init__(self, df=None, du=None):
        self.df, self.du, self.calls = TF.btrfs_df(500000, 120000) if df is None else df, du, []

    def sh(self, args):
        self.calls.append(args)
        if args[:3] == ["btrfs", "filesystem", "df"]:
            return ok(self.df)
        if args[:3] == ["btrfs", "filesystem", "du"]:
            return ok(self.du)
        if args[:3] in (["btrfs", "filesystem", "sync"], ["btrfs", "subvolume", "sync"]):
            return ok()
        raise AssertionError(args)

    def make(self):
        return fs.Btrfs("/mnt/ff-btrfs", sh=self.sh, sync=lambda: self.calls.append(["sync"]))


class Btrfs(unittest.TestCase):
    def test_reading_is_database_forks_data_and_metadata_figure(self):
        self.assertEqual(FakeBtrfs().make().read(), {"alloc": 500000 + 120000 + 16384, "data": 500000,
                                                     "meta": 120000 + 16384})

    def test_settle_commits_waits_for_deleted_subvolumes_then_commits_again_and_frees_nothing(self):
        f = FakeBtrfs()
        self.assertEqual(f.make().settle(), 0)
        fsync, wait = ["btrfs", "filesystem", "sync", "/mnt/ff-btrfs"], ["btrfs", "subvolume", "sync", "/mnt/ff-btrfs"]
        self.assertEqual(f.calls, [["sync"], fsync, wait, ["sync"], fsync])

    def test_an_unreadable_df_is_unsettled(self):
        with self.assertRaisesRegex(fs.Unsettled, "/mnt/ff-btrfs: btrfs filesystem df: no Data line"):
            FakeBtrfs(df="").make().read()

    def test_exclusive_reads_du_of_the_paths_but_not_links(self):
        with tempfile.TemporaryDirectory() as d:
            os.mkdir(f"{d}/base")
            open(f"{d}/PG_VERSION", "w").close()
            os.symlink("/elsewhere", f"{d}/pg_wal")
            f = FakeBtrfs(du=TF.btrfs_du(4096, 8192))
            got = f.make().exclusive([f"{d}/PG_VERSION", f"{d}/base", f"{d}/pg_wal"])
        self.assertEqual(got, {"exclusive": 12288})
        self.assertEqual(f.calls, [["btrfs", "filesystem", "du", "-s", "--raw", f"{d}/PG_VERSION", f"{d}/base"]])

    def test_exclusive_refuses_du_output_of_another_number_of_paths(self):
        with tempfile.TemporaryDirectory() as d:
            with self.assertRaisesRegex(fs.Unsettled, "line"):
                FakeBtrfs(du=TF.btrfs_du(4096)).make().exclusive([d, d + "/."])
            with self.assertRaisesRegex(fs.Unsettled, "no paths"):
                FakeBtrfs().make().exclusive([])


class FakePool:
    def __init__(self, freeing=(0,)):
        self.freeing, self.syncs, self.t = list(freeing), 0, 0.0

    def sh(self, args):
        if args[:2] == ["zpool", "sync"]:
            self.syncs += 1
            return ok()
        if args[:2] == ["zpool", "get"] and "freeing" in args:
            return ok(f"freeing\t{self.freeing.pop(0) if len(self.freeing) > 1 else self.freeing[0]}\n")
        if args[:2] == ["zpool", "get"]:
            return ok("allocated\t1200000000\n")
        if args == ["zfs", "list", "-Hp", "-o", "name,used", "-d", "1", "-t", "filesystem", "mfff"]:
            return ok("mfff\t1150000000\nmfff/src\t1100000000\nmfff/fork\t40000000\n")
        if args[:2] == ["zfs", "get"]:
            return ok("used\t5\nwritten\t7\n")
        raise AssertionError(args)

    def sleep(self, s):
        self.t += s

    def make(self):
        return fs.Zfs("mfff", sh=self.sh, sleep=self.sleep, clock=lambda: self.t)


class Zfs(unittest.TestCase):
    def test_settle_commits_three_txgs_and_returns_when_nothing_is_left_to_free(self):
        p = FakePool(freeing=(0,))
        self.assertEqual(p.make().settle(), 0)
        self.assertEqual(p.syncs, fs.ZPOOL_SYNCS)

    def test_settle_waits_for_a_destroyed_datasets_background_free(self):
        p = FakePool(freeing=(4096, 4096, 0))
        p.make().settle()
        self.assertEqual(p.syncs, 3 * fs.ZPOOL_SYNCS)

    def test_settle_gives_up_past_its_limit(self):
        p = FakePool(freeing=(4096,))
        with self.assertRaisesRegex(fs.Unsettled, "still had 4096 bytes to free"):
            p.make().settle()
        self.assertGreater(p.t, fs.FREEING_LIMIT_S)

    def test_reading_is_pool_allocated_and_the_roots_and_its_childrens_used(self):
        self.assertEqual(FakePool().make().read(), {"alloc": 1200000000, "zfsused": 1150000000, "ds": 1140000000,
                                                    "pool_meta": 10000000, "pool_other": 50000000})

    def test_props_reads_numbers(self):
        self.assertEqual(FakePool().make().props("mfff/fork", ["used", "written"]), {"used": 5, "written": 7})


class Seq:
    """A filesystem whose readings follow a list; settle frees nothing."""

    def __init__(self, *values):
        self.values, self.settles = list(values), 0

    def settle(self):
        self.settles += 1
        return 0

    def read(self):
        return {"alloc": self.values.pop(0) if len(self.values) > 1 else self.values[0]}


class StableReading(unittest.TestCase):
    def test_accepted_when_two_reads_with_a_settle_between_are_equal(self):
        tries = []
        r, freed = fs.stable_reading(Seq(5, 5), Seq(9, 9), tries.append, sleep=lambda s: None, log=lambda m: None)
        self.assertEqual(r, {"alloc": 5, "walfs_alloc": 9})
        self.assertEqual(tries, [1])

    def test_taken_again_when_either_filesystem_moved(self):
        for data, wal in (((5, 6, 6, 6), (9,)), ((5,), (9, 10, 10, 10))):
            with self.subTest(data=data, wal=wal):
                tries, logs = [], []
                r, _ = fs.stable_reading(Seq(*data), Seq(*wal), tries.append, sleep=lambda s: None, log=logs.append)
                self.assertEqual(tries, [1, 2])
                self.assertEqual(r, {"alloc": data[-1], "walfs_alloc": wal[-1]})
                self.assertTrue(any("+1" in m for m in logs), logs)

    def test_stops_after_its_tries(self):
        tries, slept = [], []
        with self.assertRaisesRegex(fs.Unsettled, "no try of a disk reading was accepted"):
            fs.stable_reading(Seq(*range(100)), Seq(0), tries.append, sleep=slept.append, log=lambda m: None)
        self.assertEqual(tries, list(range(1, fs.READ_TRIES + 1)))
        self.assertEqual(slept, [fs.READ_PAUSE_S] * (fs.READ_TRIES - 1))

    def test_a_check_before_a_try_that_fails_stops_the_reading(self):
        def before(i):
            raise RuntimeError("background maintenance")
        with self.assertRaisesRegex(RuntimeError, "background maintenance"):
            fs.stable_reading(Seq(1), Seq(1), before, sleep=lambda s: None, log=lambda m: None)

    def test_returns_what_the_first_settle_of_the_accepted_try_freed(self):
        class Freeing(Seq):
            def settle(self):
                self.settles += 1
                return 4096 if self.settles == 1 else 0
        _, freed = fs.stable_reading(Freeing(5), Seq(1), lambda i: None, sleep=lambda s: None, log=lambda m: None)
        self.assertEqual(freed, 4096)


if __name__ == "__main__":
    unittest.main(verbosity=1)
