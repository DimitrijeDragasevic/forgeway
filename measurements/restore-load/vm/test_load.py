"""load.py's readers and its start and stop, on a made-up /proc tree with
injected spawn, kill, sleep and clock: no process is started or signalled."""
import contextlib
import io
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import load  # noqa: E402

STAT = """cpu  100 2 30 900 5 1 4 7 0 0
cpu0 50 1 15 450 2 0 2 3 0 0
cpu1 50 1 15 450 3 1 2 4 0 0
intr 12345
"""
MEMINFO = "MemTotal:        4000000 kB\nMemFree:  1000000 kB\nMemAvailable:    3000000 kB\nCached: 5 kB\nSwapTotal: 0 kB\n"
PSI = "some avg10=0.00 avg60=0.00 avg300=0.00 total=1234\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=56\n"


def pid_stat(pid, state="R", utime=300, stime=20, name="python3"):
    rest = [state] + ["0"] * 10 + [str(utime), str(stime)] + ["0"] * 30
    return f"{pid} ({name}) " + " ".join(rest)


class Proc:
    """A /proc tree in a temporary directory."""

    def __init__(self, root):
        self.root = Path(root)
        (self.root / "pressure").mkdir(parents=True)
        (self.root / "stat").write_text(STAT)
        (self.root / "meminfo").write_text(MEMINFO)
        for r in ("cpu", "memory", "io"):
            (self.root / "pressure" / r).write_text(PSI)

    def add(self, pid, state="R", utime=300, cmd="python3\0-I\0/tmp/x/load.py\0worker\0", rss_kb=None):
        p = self.root / str(pid)
        p.mkdir(exist_ok=True)
        (p / "stat").write_text(pid_stat(pid, state, utime))
        (p / "cmdline").write_bytes(cmd.encode())
        (p / "status").write_text(f"Name: python3\nVmRSS:\t{rss_kb or 0} kB\n")

    def zombie(self, pid):
        (self.root / str(pid) / "stat").write_text(pid_stat(pid, "Z"))

    def gone(self, pid):
        for f in (self.root / str(pid)).iterdir():
            f.unlink()
        (self.root / str(pid)).rmdir()


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.proc = Proc(os.path.join(self.tmp.name, "proc"))
        self.d = os.path.join(self.tmp.name, "load")
        self.p = str(self.proc.root)

    def tearDown(self):
        self.tmp.cleanup()

    def put_load(self, workers, hog=None, counts=()):
        os.makedirs(self.d, exist_ok=True)
        rec = {"cpu": len(workers), "mem_pct": 40 if hog else 0, "mem_available_before_kb": 3_000_000,
               "mem_target_mib": 1172 if hog else 0, "workers": workers, "hog": hog}
        Path(self.d, "load.json").write_text(json.dumps(rec))
        for i, c in enumerate(counts):
            Path(self.d, f"worker-{i}.count").write_text(f"{c}\n")


class Parsers(unittest.TestCase):
    def test_the_aggregate_cpu_line_and_the_cpu_count_are_read(self):
        cpu, n = load.parse_stat(STAT)
        self.assertEqual((cpu["user"], cpu["idle"], cpu["steal"], n), (100, 900, 7, 2))

    def test_a_cpu_line_without_steal_is_refused(self):
        with self.assertRaises(ValueError):
            load.parse_stat("cpu 1 2 3 4 5 6 7\n")

    def test_a_process_name_with_spaces_and_parentheses_does_not_shift_the_fields(self):
        self.assertEqual(load.parse_pid_stat(pid_stat(7, "S", 40, 2, name="a) (b c")), ("S", 42))

    def test_pressure_totals_are_read_for_some_and_full(self):
        self.assertEqual(load.parse_psi(PSI), {"some": 1234, "full": 56})

    def test_meminfo_and_rss_are_read_in_kb(self):
        self.assertEqual(load.parse_meminfo(MEMINFO)["MemAvailable"], 3_000_000)
        self.assertEqual(load.parse_rss_kb("Name: x\nVmRSS:\t  2048 kB\n"), 2048)
        self.assertIsNone(load.parse_rss_kb("Name: x\n"))

    def test_the_hog_is_sized_from_memavailable_before_the_load(self):
        self.assertEqual(load.mem_target_mib(40, 3_000_000), 1172)
        self.assertEqual(load.mem_target_mib(80, 1024 * 1000), 800)


class Read(Base):
    def test_a_reading_without_a_load(self):
        r = load.read(None, self.p, now=lambda: 5)
        self.assertEqual((r["mono_ns"], r["ncpu"], r["load"], r["workers"], r["hog"]), (5, 2, None, [], None))
        self.assertEqual(r["psi"]["memory"], {"some": 1234, "full": 56})
        self.assertEqual(r["meminfo"]["SwapTotal"], 0)

    def test_a_missing_pressure_file_reads_as_none(self):
        (self.proc.root / "pressure" / "io").unlink()
        self.assertIsNone(load.read(None, self.p)["psi"]["io"])

    def test_a_directory_without_a_load_reads_as_no_load(self):
        os.makedirs(self.d)
        self.assertIsNone(load.read(self.d, self.p)["load"])

    def test_live_workers_and_the_hog_are_read(self):
        self.proc.add(100, utime=300)
        self.proc.add(200, rss_kb=1_200_000)
        self.put_load([100], hog=200, counts=[42])
        Path(self.d, "hog.passes").write_text("3\n")
        r = load.read(self.d, self.p)
        self.assertEqual(r["workers"], [{"index": 0, "pid": 100, "alive": True, "cpu_ticks": 320, "count": 42}])
        # The hog's CPU time is read too: the restore VM's busy figure less its
        # load's processes is what else ran there.
        self.assertEqual(r["hog"], {"pid": 200, "alive": True, "cpu_ticks": 320, "rss_kb": 1_200_000, "passes": 3})

    def test_a_zombie_worker_is_dead(self):
        self.proc.add(100)
        self.proc.zombie(100)
        self.put_load([100], counts=[1])
        self.assertEqual(load.read(self.d, self.p)["workers"][0]["alive"], False)

    def test_a_reused_pid_is_not_the_load(self):
        self.proc.add(100, cmd="sshd\0")
        self.put_load([100], counts=[1])
        w = load.read(self.d, self.p)["workers"][0]
        self.assertEqual((w["alive"], w["cpu_ticks"]), (False, None))

    def test_a_vanished_worker_is_dead_and_its_last_count_is_kept(self):
        self.put_load([100], counts=[9])
        w = load.read(self.d, self.p)["workers"][0]
        self.assertEqual((w["alive"], w["count"]), (False, 9))


class Stop(Base):
    def test_stop_kills_only_the_loads_live_processes_and_clears_the_directory(self):
        self.proc.add(100)
        self.proc.add(101, cmd="sshd\0")  # a reused pid
        self.put_load([100, 101, 102])
        killed = []
        out = load.stop(self.d, self.p, kill=lambda p, s: (killed.append(p), self.proc.zombie(p)), sleep=lambda s: None)
        self.assertEqual(killed, [100])
        self.assertEqual(out, {"stopped": [100], "still_alive": []})
        self.assertFalse(os.path.exists(self.d))

    def test_a_process_that_outlives_the_kill_is_reported(self):
        self.proc.add(100)
        self.put_load([100])
        out = load.stop(self.d, self.p, kill=lambda p, s: None, sleep=lambda s: None)
        self.assertEqual(out["still_alive"], [100])

    def test_stop_without_a_load_does_nothing(self):
        self.assertEqual(load.stop(self.d, self.p, kill=self.fail), {"stopped": [], "still_alive": []})


class Start(Base):
    def spawner(self, write_count=True, hog_passes=1):
        pids = iter(range(100, 200))

        def spawn(kind, _dir, d, flag, val):
            pid = next(pids)
            self.proc.add(pid, cmd=f"python3\0/x/load.py\0{kind}\0")
            if kind == "worker" and write_count:
                Path(d, f"worker-{val}.count").write_text("0\n")
            if kind == "hog" and hog_passes:
                Path(d, "hog.passes").write_text(f"{hog_passes}\n")
            self.spawned.append((kind, flag, val))
            return pid
        self.spawned = []
        return spawn

    def clock(self):
        t = [0.0]

        def sleep(s):
            t[0] += s
        return sleep, lambda: t[0]

    def test_a_cpu_and_memory_load_starts_and_is_recorded(self):
        sleep, now = self.clock()
        rec = load.start(self.d, 2, 40, self.p, spawn=self.spawner(), kill=self.fail, sleep=sleep, now=now)
        self.assertEqual(self.spawned, [("worker", "--index", "0"), ("worker", "--index", "1"), ("hog", "--mib", "1172")])
        self.assertEqual((rec["workers"], rec["hog"], rec["mem_target_mib"]), ([100, 101], 102, 1172))
        self.assertEqual(json.loads(Path(self.d, "load.json").read_text()), rec)

    def test_mem_pct_zero_starts_no_hog(self):
        sleep, now = self.clock()
        rec = load.start(self.d, 1, 0, self.p, spawn=self.spawner(), kill=self.fail, sleep=sleep, now=now)
        self.assertEqual((rec["hog"], rec["mem_target_mib"], len(self.spawned)), (None, 0, 1))

    def test_a_load_whose_process_exits_is_stopped_and_refused_even_after_its_first_count(self):
        sleep, now = self.clock()
        spawn = self.spawner()

        def dying(*a):
            pid = spawn(*a)
            self.proc.zombie(pid)
            return pid
        with self.assertRaisesRegex(SystemExit, r"processes \[100\] exited"):
            load.start(self.d, 1, 0, self.p, spawn=dying, kill=lambda p, s: None, sleep=sleep, now=now)
        self.assertFalse(os.path.exists(self.d))

    def test_a_hog_that_never_finishes_its_first_pass_times_out_and_is_killed(self):
        sleep, now = self.clock()
        killed = []
        with self.assertRaisesRegex(SystemExit, "not running after 120 s"):
            load.start(self.d, 1, 60, self.p, spawn=self.spawner(hog_passes=0),
                       kill=lambda p, s: (killed.append(p), self.proc.zombie(p)), sleep=sleep, now=now)
        self.assertEqual(killed, [100, 101])
        self.assertGreaterEqual(now(), load.START_TIMEOUT_S)

    def test_a_second_start_beside_a_running_load_is_refused(self):
        self.proc.add(100)
        self.put_load([100])
        with self.assertRaisesRegex(SystemExit, "already running"):
            load.start(self.d, 1, 0, self.p, spawn=self.fail, kill=self.fail)

    def test_a_dead_loads_hog_pass_does_not_make_a_new_hog_look_ready(self):
        self.put_load([100], hog=101, counts=[5])
        Path(self.d, "hog.passes").write_text("3\n")
        sleep, now = self.clock()
        with self.assertRaisesRegex(SystemExit, "not running after 120 s"):
            load.start(self.d, 1, 40, self.p, spawn=self.spawner(hog_passes=0),
                       kill=lambda p, s: self.proc.zombie(p), sleep=sleep, now=now)


class Orphans(Base):
    """A load process exits by itself once load.json does not list it, so a
    start that died between spawning and writing load.json leaves nothing
    spinning that stop cannot find."""

    def clock(self, step=0.5, limit=100000):
        """A clock STEP s on per reading; a process still running after LIMIT
        readings fails the test instead of spinning on."""
        t = [0.0]

        def now():
            t[0] += step
            if t[0] > step * limit:
                raise AssertionError(f"still running after {limit} clock readings")
            return t[0]
        return now

    def test_an_unlisted_process_exits_after_the_grace_and_not_before(self):
        check = load.orphan_check(self.d, pid=4242, now=self.clock(1.0))
        for _ in range(int(load.ORPHAN_GRACE_S) - 2):
            check()  # within the grace: start may not have written load.json yet
        with self.assertRaisesRegex(SystemExit, "not in"):
            for _ in range(5):
                check()

    def test_a_listed_process_keeps_running(self):
        self.put_load([4242])
        check = load.orphan_check(self.d, pid=4242, now=self.clock(1.0))
        for _ in range(int(load.ORPHAN_GRACE_S) * 3):
            check()

    def test_a_worker_whose_pid_is_not_in_load_json_stops_working(self):
        self.put_load([999])
        with self.assertRaises(SystemExit):
            load.worker(self.d, 0, now=self.clock(0.3), pid=4242)
        self.assertTrue(Path(self.d, "worker-0.count").exists())


class Resident(unittest.TestCase):
    def test_a_file_just_written_and_read_is_counted_in_the_page_cache(self):
        # The real mmap and mincore path (macOS and Linux both have them).
        page = os.sysconf("SC_PAGE_SIZE")
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "f")
            Path(p).write_bytes(os.urandom(3 * page + 1))
            Path(p).read_bytes()
            (r,) = load.resident([p])
        self.assertEqual(r["pages"], 4)
        self.assertGreater(r["resident_pages"], 0)
        self.assertLessEqual(r["resident_pages"], 4)
        self.assertEqual(r["resident_frac"], r["resident_pages"] / 4)

    def test_the_share_is_the_resident_pages_over_the_files_pages(self):
        (r,) = load.resident(["/snap.mem"], count=lambda p: (4, 1))
        self.assertEqual(r, {"path": "/snap.mem", "pages": 4, "resident_pages": 1, "resident_frac": 0.25})

    def test_an_unreadable_file_reports_its_error_and_an_empty_one_no_share(self):
        with tempfile.TemporaryDirectory() as d:
            empty = os.path.join(d, "empty")
            Path(empty).write_bytes(b"")
            got = load.resident([os.path.join(d, "missing"), empty])
        self.assertIn("error", got[0])
        self.assertEqual(got[1], {"path": empty, "pages": 0, "resident_pages": 0, "resident_frac": None})


class ResidencyCheck(unittest.TestCase):
    """The decision only: count and drop are stand-ins. Whether the VM's
    mincore and posix_fadvise behave is tested by the check itself, in the VM."""

    def check(self, after_read, after_drop, pages=load.RESIDENCY_CHECK_PAGES, files=(), lacking=()):
        dropped = []

        def count(path):
            self.assertTrue(os.path.exists(path))
            return pages, after_drop if dropped else after_read

        def standing(paths):
            self.assertEqual(paths, files)
            return [{"path": p, "why": "x"} for p in paths if p in lacking]

        with tempfile.TemporaryDirectory() as d:
            out = load.residency_check(d, files, count=count, drop=dropped.append, npages=4, standing=standing)
            self.assertEqual(os.listdir(d), [], "the check leaves its file behind")
        self.assertEqual(len(dropped), 1)
        return out

    def test_pages_resident_after_the_read_and_gone_after_the_drop_pass(self):
        n = load.RESIDENCY_CHECK_PAGES
        self.assertEqual(self.check(n, n // 10),
                         {"pages": n, "resident_after_read": n, "resident_after_drop": n // 10, "files": [],
                          "without_standing": [], "ok": True})

    def test_pages_still_resident_after_the_drop_fail(self):
        # Linux's mincore for a caller it does not trust: every page resident.
        n = load.RESIDENCY_CHECK_PAGES
        self.assertFalse(self.check(n, n)["ok"])
        self.assertFalse(self.check(n, n // 10 + 1)["ok"])

    def test_pages_not_resident_right_after_the_read_fail(self):
        n = load.RESIDENCY_CHECK_PAGES
        self.assertFalse(self.check(n - 1, 0)["ok"])
        self.assertFalse(self.check(0, 0, pages=0)["ok"])

    def test_a_file_without_standing_fails_a_check_whose_own_file_passes(self):
        n, files = load.RESIDENCY_CHECK_PAGES, ("/state/snap.mem", "/state/rootfs.ext4")
        self.assertTrue(self.check(n, 0, files=files)["ok"])
        out = self.check(n, 0, files=files, lacking=("/state/snap.mem",))
        self.assertEqual((out["without_standing"], out["ok"]), ([{"path": "/state/snap.mem", "why": "x"}], False))

    def test_the_command_checks_the_files_it_is_given_and_exits_with_the_reason_when_it_fails(self):
        out, calls = io.StringIO(), []
        real = load.residency_check
        try:
            load.residency_check = lambda d, f: calls.append((d, f)) or {"ok": False}
            with contextlib.redirect_stdout(out), self.assertRaises(SystemExit) as e:
                load.main(["residency-check", "--dir", "/state", "/state/snap.mem", "/state/rootfs.ext4"])
            self.assertIn("residency unreadable", str(e.exception.code))
            self.assertFalse(json.loads(out.getvalue())["ok"])
            self.assertEqual(calls, [("/state", ["/state/snap.mem", "/state/rootfs.ext4"])])
            load.residency_check = lambda d, f: {"ok": True}
            with contextlib.redirect_stdout(io.StringIO()):
                load.main(["residency-check", "--dir", "/state"])
        finally:
            load.residency_check = real


class Standing(unittest.TestCase):
    """Who mincore shows a file's true residency to: root, the file's owner,
    or a caller that may open it for writing. The snapshot files belong to
    uid 0 here and the caller is uid 1000 unless a test says otherwise."""

    def lacking(self, euid=1000, owner=0, writable=False, paths=("/state/snap.mem",)):
        stat = lambda p: os.stat_result((0o100444, 0, 0, 1, owner, 0, 0, 0, 0, 0))  # noqa: E731
        return load.without_standing(list(paths), euid=euid, stat=stat, access=lambda p, mode, **k: writable)

    def test_a_caller_that_neither_owns_nor_may_write_the_file_lacks_standing(self):
        self.assertEqual(self.lacking(),
                         [{"path": "/state/snap.mem", "why": "owned by uid 0, not writable by uid 1000"}])

    def test_root_has_standing_on_any_file(self):
        self.assertEqual(self.lacking(euid=0, owner=1000, writable=False), [])

    def test_the_owner_or_a_caller_that_may_write_has_standing(self):
        self.assertEqual((self.lacking(owner=1000), self.lacking(writable=True)), ([], []))

    def test_a_file_that_cannot_be_stated_lacks_standing(self):
        with tempfile.TemporaryDirectory() as d:
            (got,) = load.without_standing([os.path.join(d, "missing")], euid=1000)
        self.assertIn("No such file", got["why"])

    def test_a_file_the_caller_wrote_has_standing(self):
        # The real stat and access path.
        with tempfile.NamedTemporaryFile() as f:
            self.assertEqual(load.without_standing([f.name]), [])


class Spin(unittest.TestCase):
    def test_spin_writes_its_count_every_interval_and_once_at_the_end(self):
        t = [0.0]

        def now():
            t[0] += 0.1
            return t[0]
        writes = []
        n = load.spin(writes.append, stop=lambda c: c >= 10, now=now)
        self.assertEqual(n, 10)
        # 0.1 s per chunk: written after chunks 3, 6 and 9 (0.3 s apart), then 10 at the end.
        self.assertEqual(writes, [3, 6, 9, 10])


if __name__ == "__main__":
    unittest.main()
