"""lib.sh against what checks.py and the guest expect of it, run with bash."""
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import checks  # noqa: E402

VM = Path(__file__).resolve().parent


def bash(script, state="/nonexistent", env=""):
    p = subprocess.run(["bash", "-c", f'source "{VM}/config.sh"; STATE="{state}"; source "{VM}/lib.sh"; {env} {script}'],
                       capture_output=True, text=True)
    if p.returncode:
        raise AssertionError(p.stderr)
    return p.stdout


class Lib(unittest.TestCase):
    def test_the_setup_steps_are_the_ones_checks_require_in_order(self):
        names = tuple(line.split()[0] for line in bash("net_steps 7").splitlines())
        self.assertEqual(names, checks.REQUIRED_STEPS)

    def test_a_copys_setup_touches_only_its_own_network(self):
        # Copies run side by side in a series: a step naming another copy's
        # namespace or addresses would break that copy.
        for line in bash("net_steps 7").splitlines():
            words = line.split()
            self.assertGreater(len(words), 1, line)
            own = [w for w in words if w in ("mf7", "mfh7") or w.startswith("10.210.7.")]
            other = [w for w in words if (w.startswith("mf") and w not in ("mf7", "mfh7"))
                     or (w.startswith("10.210.") and not w.startswith("10.210.7."))]
            self.assertTrue(own, f"{line!r} names no copy")
            self.assertEqual(other, [], line)

    def test_the_firecracker_config_is_json_with_the_sizes_checks_record(self):
        with tempfile.TemporaryDirectory() as d:
            path = bash("fc_config", state=d).strip()
            cfg = json.loads(Path(path).read_text())
        self.assertIn("init=/opt/mf/init", cfg["boot-source"]["boot_args"])
        self.assertEqual(cfg["machine-config"], {"vcpu_count": 1, "mem_size_mib": 256})
        self.assertEqual(cfg["network-interfaces"][0]["host_dev_name"], "tap0")

    def test_a_pool_claim_names_the_entry_and_where_it_moves(self):
        self.assertEqual(bash("RUN=/r; pool_claim 4").strip(), "/r/pool/free-4:/r/pool/used-4")

    def test_the_pin_holds_only_as_the_permanent_entry_for_the_guests_mac(self):
        # ip stands in as a shell function printing what ip neigh show prints.
        cases = {"172.16.0.2 lladdr 06:00:ac:10:00:02 PERMANENT": "true",
                 "172.16.0.2 lladdr 06:00:ac:10:00:02 REACHABLE": "false",  # learned, not the pin
                 "172.16.0.2 lladdr 06:00:ac:10:00:09 PERMANENT": "false",
                 "": "false"}
        for out, want in cases.items():
            got = bash(f"ip() {{ [[ $* == '-n mf3 neigh show to 172.16.0.2 dev tap0' ]] && echo '{out}'; }}; "
                       "pin_held 3").strip()
            self.assertEqual(got, want, out)

    def test_an_unreadable_pin_is_null(self):
        self.assertEqual(bash("ip() { return 1; }; pin_held 3").strip(), "null")


class Threads(unittest.TestCase):
    """fc_threads on a made-up /proc: the vCPU thread's run-queue wait is
    what checks.py reads as the copy's vCPU wait."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        (self.root / "run").mkdir()
        (self.root / "run" / "fc2.pid").write_text("4321\n")
        for tid, sched, comm in (("4321", "5000000 1000000 7", "firecracker"),
                                 ("4325", "12000000 2500000 30", checks.VCPU_THREAD)):
            t = self.root / "proc" / "4321" / "task" / tid
            t.mkdir(parents=True)
            (t / "schedstat").write_text(sched + "\n")
            (t / "comm").write_text(comm + "\n")

    def tearDown(self):
        self.tmp.cleanup()

    def threads(self, k=2):
        return json.loads(bash(f"fc_threads {k}", env=f'RUN="{self.root}/run" PROC="{self.root}/proc"'))

    def test_each_thread_is_read_in_ms_with_a_name_that_holds_a_space(self):
        got = {t["thread"]: t for t in self.threads()}
        self.assertEqual(got[checks.VCPU_THREAD], {"thread": checks.VCPU_THREAD, "on_cpu_ms": 12.0,
                                                   "runqueue_wait_ms": 2.5, "timeslices": 30})
        self.assertEqual(got["firecracker"]["runqueue_wait_ms"], 1.0)

    def test_a_copy_without_a_pid_file_reads_null(self):
        self.assertIsNone(self.threads(k=3))

    def test_a_process_that_has_gone_reads_null(self):
        (self.root / "run" / "fc2.pid").write_text("9999\n")
        self.assertIsNone(self.threads())


if __name__ == "__main__":
    unittest.main()
