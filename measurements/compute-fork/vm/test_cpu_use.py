"""Tests for cpu_use.py: python3 -I test_cpu_use.py (run from vm/).

The readings are built in a temporary directory laid out like /proc (stat,
PID/comm, PID/stat, PID/task/TID/comm, PID/task/TID/stat and
PID/task/TID/schedstat) beside a run
directory holding the Firecracker pid files."""
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import cpu_use  # noqa: E402

MS = 1_000_000  # ns


class Machine:
    def __init__(self, root):
        self.proc, self.run = Path(root, "proc"), Path(root, "run")
        self.proc.mkdir()
        self.run.mkdir()

    def stat(self, user, system, idle, steal=0):
        # user nice system idle iowait irq softirq steal guest guest_nice, in ticks of 10 ms
        Path(self.proc, "stat").write_text(f"cpu  {user} 0 {system} {idle} 0 0 0 {steal} 0 0\ncpu0 0 0 0 0\n")

    @staticmethod
    def task_stat(directory, tid, name, start):
        # pid (comm) state, then fields 4 to 21, then field 22: the start time in clock ticks since boot
        Path(directory, "stat").write_text(f"{tid} ({name}) S " + "0 " * 18 + f"{start} 0 0\n")

    def process(self, pid, name, threads, copy=None, start=1):
        for f in Path(self.proc).glob(f"{pid}/task/*/*"):
            f.unlink()
        for tid, (tname, run_ms) in threads.items():
            t = Path(self.proc, str(pid), "task", str(tid))
            t.mkdir(parents=True, exist_ok=True)
            Path(t, "comm").write_text(tname + "\n")
            Path(t, "schedstat").write_text(f"{int(run_ms * MS)} 0 0\n")
            self.task_stat(t, tid, tname, start)
        Path(self.proc, str(pid), "comm").write_text(name + "\n")
        self.task_stat(Path(self.proc, str(pid)), pid, name, start)
        if copy is not None:
            Path(self.run, f"fc{copy}.pid").write_text(f"{pid}\n")

    def gone(self, pid):
        for f in sorted(Path(self.proc, str(pid)).rglob("*"), reverse=True):
            f.unlink() if f.is_file() else f.rmdir()
        Path(self.proc, str(pid)).rmdir()

    def snap(self):
        return cpu_use.snap(str(self.run), str(self.proc))


class Diff(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.m = Machine(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def test_copies_are_split_by_thread_role_and_the_rest_grouped_by_name(self):
        m = self.m
        m.stat(user=100, system=50, idle=1000)
        m.process(201, "firecracker", {201: ("firecracker", 10), 202: ("fc_api", 1), 203: ("fc_vcpu 0", 100)}, copy=40)
        m.process(301, "firecracker", {301: ("firecracker", 5), 303: ("fc_vcpu 0", 5)}, copy=44)
        m.process(9, "kworker/1:2", {9: ("kworker/1:2", 0)})
        m.process(10, "kworker/0:0", {10: ("kworker/0:0", 0)})
        a = m.snap()
        # 1,200 ms busy (60 + 60 ticks), 3,000 ms idle, 200 ms steal
        m.stat(user=160, system=110, idle=1300, steal=20)
        m.process(201, "firecracker", {201: ("firecracker", 60), 202: ("fc_api", 1), 203: ("fc_vcpu 0", 950)}, copy=40)
        m.process(301, "firecracker", {301: ("firecracker", 5), 303: ("fc_vcpu 0", 5.5)}, copy=44)
        m.process(9, "kworker/1:2", {9: ("kworker/1:2", 30)})
        m.process(10, "kworker/0:0", {10: ("kworker/0:0", 20)})
        # this copy started in between: all its time counts
        m.process(401, "firecracker", {401: ("firecracker", 40), 403: ("fc_vcpu 0", 70)}, copy=45)
        d = cpu_use.diff(a, m.snap(), 45)
        self.assertEqual((d["cpus"] > 0, d["machine_busy_ms"], d["machine_ms"]["idle"], d["machine_ms"]["steal"]),
                         (True, 1200.0, 3000.0, 200.0))
        self.assertEqual(d["this_copy_ms"], {"copy": 45, "ms": 110.0, "vmm": 40.0, "vcpu": 70.0})
        self.assertEqual(d["other_copies_top"][0], {"copy": 40, "ms": 900.0, "vmm": 50.0, "api": 0.0, "vcpu": 850.0})
        self.assertEqual((d["other_copies"], d["other_copies_busy"], d["other_copies_ms"]), (2, 1, 900.5))
        self.assertEqual(d["other_processes_top_ms"], {"kworker": 50.0})
        self.assertEqual(d["not_in_a_process_alive_at_the_end_ms"], 1200.0 - 110.0 - 900.5 - 50.0)

    def test_a_process_that_ended_in_between_is_left_to_the_residual(self):
        m = self.m
        m.stat(user=0, system=0, idle=0)
        m.process(501, "mftool", {501: ("mftool", 0)})
        a = m.snap()
        m.stat(user=10, system=0, idle=0)  # 100 ms busy, all of it the probe's, which then exited
        m.gone(501)
        d = cpu_use.diff(a, m.snap(), 1)
        self.assertIsNone(d["this_copy_ms"])
        self.assertEqual((d["other_processes_ms"], d["not_in_a_process_alive_at_the_end_ms"]), (0, 100.0))

    def test_a_reused_pid_counts_whole_even_under_the_same_name(self):
        m = self.m
        m.stat(user=0, system=0, idle=0)
        m.process(601, "sh", {601: ("sh", 500)}, start=100)
        a = m.snap()
        m.gone(601)
        m.stat(user=1, system=0, idle=0)
        m.process(601, "sh", {601: ("sh", 8)}, start=150)
        d = cpu_use.diff(a, m.snap(), 1)
        self.assertEqual(d["other_processes_top_ms"], {"sh": 8.0})

    def test_a_kworker_that_changes_its_work_queue_name_counts_only_its_time_in_between(self):
        # Seen in a hunt: matching by name counted such kworkers' whole lifetime
        # and left the machine's busy time up to 1 s short of the processes' sum.
        m = self.m
        m.stat(user=0, system=0, idle=0)
        m.process(12, "kworker/u16:1-events_power_efficient", {12: ("kworker/u16:1-events_power_efficient", 900)})
        a = m.snap()
        m.stat(user=2, system=0, idle=0)  # 20 ms busy
        m.process(12, "kworker/u16:1-flush-253:0", {12: ("kworker/u16:1-flush-253:0", 920)})
        d = cpu_use.diff(a, m.snap(), 1)
        self.assertEqual(d["other_processes_top_ms"], {"kworker": 20.0})
        self.assertEqual(d["not_in_a_process_alive_at_the_end_ms"], 0.0)


if __name__ == "__main__":
    unittest.main()
