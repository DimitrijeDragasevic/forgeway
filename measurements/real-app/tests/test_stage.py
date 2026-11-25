"""Offline tests of guest/mf.py's install records and of how stage A ends.

  python3 -I tests/test_stage.py

The machine's commands (btrfs, tar, chown, the application's commands, net.sh) are
replaced by stand-ins over a scratch folder; what is proved is mf.py's own logic: when
an install counts as current, what a profile may state, that a failure late in the
stage still ends with its checks and summary written, and that every sentence the
summary can hold and every fixed string mf.py writes is in the vocabulary.
"""
import ast
import dis
import json
import os
import shutil
import subprocess
import sys
import tempfile
import types
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
SLICE = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(SLICE, "guest"))
import mf  # noqa: E402


def make_profile(root, **extra):
    """A profile in root/profile whose run folders and install tree are under root."""
    pdir = os.path.join(root, "profile")
    os.makedirs(os.path.join(pdir, "source"))
    with open(os.path.join(pdir, "source", "f"), "w") as f:
        f.write("x\n")
    p = {"name": "t", "build": {"command": "b"}, "install": {"command": "i"},
         "prepared_tables_differing_all_columns": 0, **extra}
    with open(os.path.join(pdir, "profile.json"), "w") as f:
        json.dump(p, f)
    prof = mf.Profile(pdir)
    prof.app_root = os.path.join(root, "app")
    prof.run_dirs = lambda name: (os.path.join(root, "out", name), os.path.join(root, "private", name))
    return prof


def fake_run(cmd, check=True, capture=False, **_):
    """btrfs subvolumes as plain folders; every other command does nothing."""
    if cmd[:3] == ["btrfs", "subvolume", "create"]:
        os.makedirs(cmd[3])
    elif cmd[:2] == ["cp", "-a"]:
        shutil.copytree(cmd[2].rstrip("."), cmd[3], dirs_exist_ok=True)
    return types.SimpleNamespace(returncode=0, stdout="", stderr="")


def fake_delete(path):
    if os.path.isdir(path):
        shutil.rmtree(path)


def fake_snapshot(src, dst, readonly=False):
    fake_delete(dst)
    shutil.copytree(src, dst)


REAL_POPEN = subprocess.Popen
REAL_INSTALL_KEY = mf.install_key


def fake_popen(cmd, *a, **k):
    """The stage's packet capture is not started; every other process is."""
    return mock.Mock() if cmd[0] == "tcpdump" else REAL_POPEN(cmd, *a, **k)


class Machine(unittest.TestCase):
    """A scratch folder with the machine's commands replaced."""

    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="mf-stage-test.")
        self.addCleanup(shutil.rmtree, self.root)
        self.exit = {"install": 0, "build": 0}
        for name, value in (("run", fake_run), ("btrfs_delete", fake_delete), ("btrfs_snapshot", fake_snapshot),
                            ("route_state", lambda: "open"), ("install_key", lambda prof: ("key-1", "v22")),
                            ("du_bytes", lambda path: 1), ("say", lambda msg: None),
                            ("timed_app_command", lambda prof, section, cwd, log: (self.exit[section], 1.0))):
            p = mock.patch.object(mf, name, value)
            p.start()
            self.addCleanup(p.stop)


class InstallRecord(Machine):
    def needed(self, prof):
        return mf.cmd_install(prof, "", check_only=True)

    def test_the_install_needed_command_answers_10_and_11_never_0_1_or_2(self):
        # run.sh reads these two codes as the process's exit (sys.exit(main(argv))); a
        # crash (1) or a usage error (2) is neither.
        prof = make_profile(self.root)
        with mock.patch.object(mf, "Profile", lambda pdir: prof):
            self.assertEqual(mf.main(["mf.py", "install-needed", prof.dir]), 10)
            self.assertEqual(mf.cmd_install(prof, "r1", fresh=True), 0)
            self.assertEqual(mf.main(["mf.py", "install-needed", prof.dir]), 11)

    def test_an_install_that_fails_after_a_good_one_leaves_it_needed(self):
        # The defect: the record of the good install outlived the failed one, which had
        # rebuilt the installed tree, so the next quick run reused a broken install.
        prof = make_profile(self.root)
        self.assertEqual(mf.cmd_install(prof, "r1", fresh=True), 0)
        self.exit["install"] = 1
        self.assertEqual(mf.cmd_install(prof, "r2", fresh=True), 1)
        self.assertEqual(self.needed(prof), mf.INSTALL_NEEDED)

    def test_a_failed_network_build_after_a_good_one_leaves_the_install_needed(self):
        prof = make_profile(self.root, build={"command": "b", "network": True})
        self.assertEqual(mf.cmd_install(prof, "r1", fresh=True), 0)
        self.exit["build"] = 1
        self.assertEqual(mf.cmd_install(prof, "r2", fresh=True), 1)
        self.assertEqual(self.needed(prof), mf.INSTALL_NEEDED)

    def test_an_install_cut_off_while_writing_its_record_leaves_no_record(self):
        # A record written in place and cut off half-way is a file the check cannot read.
        prof = make_profile(self.root)

        def cut_off(obj, f):
            f.write('{"key": ')
            raise OSError("cut off")
        with mock.patch.object(mf.json, "dump", cut_off), self.assertRaises(OSError):
            mf.cmd_install(prof, "r1", fresh=True)
        self.assertEqual(self.needed(prof), mf.INSTALL_NEEDED)

    def test_a_new_install_removes_the_window_file_of_the_one_before(self):
        # run.sh writes the window file after an install; one that fails or whose run
        # stops before that must not be reported with the earlier install's window.
        prof = make_profile(self.root)
        self.assertEqual(mf.cmd_install(prof, "r1", fresh=True), 0)
        window = os.path.join(prof.app_root, "install-window.txt")
        with open(window, "w") as f:
            f.write("install: window destinations 2\n")
        self.exit["install"] = 1
        mf.cmd_install(prof, "r2", fresh=True)
        self.assertFalse(os.path.exists(window))

    def test_an_install_starts_from_an_empty_home(self):
        # The home holds the package manager's cache; what an earlier install fetched
        # must not shorten this one's time or window.
        prof = make_profile(self.root)
        self.assertEqual(mf.cmd_install(prof, "r1", fresh=True), 0)
        cache = os.path.join(prof.app_root, "home", "cache")
        os.makedirs(cache)
        self.assertEqual(mf.cmd_install(prof, "r2", fresh=True), 0)
        self.assertEqual(os.listdir(os.path.join(prof.app_root, "home")), [])

    def test_a_refused_install_keeps_the_record_of_the_one_before(self):
        # With the route closed nothing is installed, so the earlier install still holds.
        prof = make_profile(self.root)
        self.assertEqual(mf.cmd_install(prof, "r1", fresh=True), 0)
        with mock.patch.object(mf, "route_state", lambda: "closed"):
            self.assertEqual(mf.cmd_install(prof, "r2", fresh=True), 1)
        self.assertEqual(self.needed(prof), mf.INSTALL_CURRENT)

    def test_the_install_key_decides_current(self):
        # The source, the node version and the install command each make a kept install
        # stale; setting each back makes it current again.
        node = ["v22.1.0"]

        def run(cmd, check=True, capture=False, **k):
            if cmd == ["node", "-v"]:
                return types.SimpleNamespace(returncode=0, stdout=node[0] + "\n", stderr="")
            return fake_run(cmd, check, capture, **k)
        prof = make_profile(self.root)
        tar = os.path.join(prof.dir, "source.tar.gz")

        def source(data):
            with open(tar, "wb") as f:
                f.write(data)
        source(b"one")
        with mock.patch.object(mf, "install_key", REAL_INSTALL_KEY), mock.patch.object(mf, "run", run):
            self.assertEqual(mf.cmd_install(prof, "r1", fresh=True), 0)
            self.assertEqual(self.needed(prof), mf.INSTALL_CURRENT)
            source(b"two")
            self.assertEqual(self.needed(prof), mf.INSTALL_NEEDED)
            source(b"one")
            node[0] = "v24.0.0"
            self.assertEqual(self.needed(prof), mf.INSTALL_NEEDED)
            node[0] = "v22.1.0"
            prof.p["install"] = {"command": "i2"}
            self.assertEqual(self.needed(prof), mf.INSTALL_NEEDED)
            prof.p["install"] = {"command": "i"}
            self.assertEqual(self.needed(prof), mf.INSTALL_CURRENT)


class ProfileShape(unittest.TestCase):
    def test_outbound_expected_must_hold_two_counts(self):
        root = tempfile.mkdtemp(prefix="mf-stage-test.")
        self.addCleanup(shutil.rmtree, root)
        for i, bad in enumerate(({"packets": 0}, {"packets": 0, "lookups": 0, "other": 0}, {"packets": -1, "lookups": 0},
                                 {"packets": True, "lookups": 0}, {"packets": "0", "lookups": 0}, [0, 0], 0)):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                make_profile(os.path.join(root, f"bad-{i}"), outbound_expected=bad)
        make_profile(os.path.join(root, "good"), outbound_expected={"packets": 0, "lookups": 3})
        make_profile(os.path.join(root, "none"))


class Stage(Machine):
    def stage(self, mode="quick", run_name="r1", prof=None, **extra):
        st = mf.StageA(prof or make_profile(self.root, **extra), mode, run_name)
        os.makedirs(st.out, exist_ok=True)
        os.makedirs(st.private, exist_ok=True)
        return st


class StageEnd(Stage):
    """Every phase replaced by nothing: the start and the end of the stage are left."""

    def setUp(self):
        super().setUp()
        for p in (mock.patch.object(mf, "load_secrets", lambda prof: {}),
                  mock.patch.object(mf.subprocess, "Popen", fake_popen),
                  mock.patch.object(mf.time, "sleep", lambda s: None)):
            p.start()
            self.addCleanup(p.stop)
        self.route = {}

        def route_check(st, cid, fname):
            if self.route.get(cid) == "raise":
                raise RuntimeError("probe failed to run")
            return st.check(cid, True)
        for name, value in [("route_check", route_check), ("write_versions", lambda st: None)] + [
                (f"phase_{ph}", lambda st: None) for ph in mf.PHASES if ph not in ("start", "end")]:
            p = mock.patch.object(mf.StageA, name, value)
            p.start()
            self.addCleanup(p.stop)
        self.st = self.stage(outbound_expected={"packets": 0, "lookups": 0})
        self.st.pg = mock.Mock()

    def counters_from(self, *outputs):
        """net.sh counters answers each output in turn; an exception is raised."""
        answers = list(outputs)

        def run(cmd, check=True, capture=False, **_):
            if cmd[-1] == "counters":
                a = answers.pop(0)
                if isinstance(a, Exception):
                    raise a
                return types.SimpleNamespace(returncode=0, stdout=a, stderr="")
            return types.SimpleNamespace(returncode=0, stdout="", stderr="")
        p = mock.patch.object(mf, "run", run)
        p.start()
        self.addCleanup(p.stop)

    def outputs(self):
        with open(os.path.join(self.st.out, "checks.txt")) as f:
            checks = f.read().splitlines()
        self.assertTrue(os.path.getsize(os.path.join(self.st.out, "summary.md")) > 0)
        vocab = subprocess.run([os.path.join(SLICE, "vocab-check.sh"), "files", self.st.out],
                               capture_output=True, text=True)
        self.assertEqual(vocab.returncode, 0, vocab.stdout)
        return checks

    ZERO = "app_out 0\napp_dns 0\npostgres_out 0\nother_out 0\n"

    def test_counters_read_twice_pass(self):
        self.counters_from(self.ZERO, self.ZERO)
        self.assertEqual(self.st.run(), 0)
        checks = self.outputs()
        self.assertIn("PASS outbound_as_expected packets=0 lookups=0 expected_packets=0 expected_lookups=0", checks)
        self.assertTrue(checks[-1].startswith("PASS run_completed"))

    def test_a_failed_first_reading_fails_the_run_with_its_outputs_written(self):
        self.counters_from(RuntimeError("nft failed"))
        self.assertEqual(self.st.run(), 1)
        checks = self.outputs()
        self.assertTrue(checks[-1].startswith("FAIL run_completed"))
        self.assertTrue(any(c.startswith("PASS route_closed_end") for c in checks))

    def test_a_failed_second_reading_fails_the_run_with_its_outputs_written(self):
        self.counters_from(self.ZERO, RuntimeError("nft failed"))
        self.assertEqual(self.st.run(), 1)
        checks = self.outputs()
        self.assertTrue(checks[-1].startswith("FAIL run_completed"))
        self.assertTrue(any(c.startswith("PASS route_closed_end") for c in checks))

    def test_a_counter_without_a_number_is_a_failed_reading_not_zero(self):
        # net.sh prints a counter's name with no number when nft cannot read it.
        self.counters_from(self.ZERO, "app_out\napp_dns 0\npostgres_out 0\nother_out 0\n")
        self.assertEqual(self.st.run(), 1)
        self.assertTrue(self.outputs()[-1].startswith("FAIL run_completed"))

    def test_a_missing_counter_is_a_failed_reading(self):
        self.counters_from(self.ZERO, "app_out 0\napp_dns 0\npostgres_out 0\n")
        self.assertEqual(self.st.run(), 1)
        self.assertTrue(self.outputs()[-1].startswith("FAIL run_completed"))

    def test_an_end_check_that_cannot_run_fails_with_the_outputs_written(self):
        self.counters_from(self.ZERO, self.ZERO)
        self.route["route_closed_end"] = "raise"
        self.assertEqual(self.st.run(), 1)
        self.assertTrue(any(c.startswith("FAIL route_closed_end") for c in self.outputs()))


class BuildMeasuredInRun(Stage):
    def stage_with_install(self, mode, run_name):
        st = self.stage(mode, run_name, build={"command": "b", "network": True})
        os.makedirs(os.path.join(st.prof.app_root, "built"))
        with open(os.path.join(st.prof.app_root, "install.json"), "w") as f:
            json.dump({"run": "r1", "seconds": 1.0, "size_bytes": 1,
                       "build": {"seconds": 1.0, "size_total_bytes": 1, "size_output_bytes": 1}}, f)
        return st

    def measured_checks(self, st):
        return [c for c in st.checks if c["check"] == "build_measured_in_run"]

    def test_a_full_run_stops_on_an_install_made_by_another_run(self):
        st = self.stage_with_install("full", "r2")
        with self.assertRaises(mf.Abort):
            st.phase_build()
        self.assertEqual(self.measured_checks(st), [{"check": "build_measured_in_run", "ok": False, "measured": 0}])

    def test_a_full_run_passes_on_its_own_install(self):
        st = self.stage_with_install("full", "r1")
        st.phase_build()
        self.assertEqual(self.measured_checks(st), [{"check": "build_measured_in_run", "ok": True, "measured": 1}])

    def test_a_quick_run_reuses_an_earlier_install_and_says_so(self):
        st = self.stage_with_install("quick", "r2")
        st.phase_build()
        self.assertEqual(self.measured_checks(st), [])
        self.assertEqual([s["measured_in_run"] for s in st.samples if s["kind"] in ("install", "build")], [0, 0])

    def test_a_full_run_builds_on_the_record_its_own_install_wrote(self):
        # A build that needs no network, on the record cmd_install wrote (not one written
        # by the test): the stage reads the fields the install writes.
        prof = make_profile(self.root)
        self.assertEqual(mf.cmd_install(prof, "r1", fresh=True), 0)
        st = self.stage("full", "r1", prof=prof)
        with mock.patch.object(mf, "settle", lambda: None), mock.patch.object(mf, "drop_caches", lambda: None):
            st.phase_build()
        self.assertEqual(self.measured_checks(st), [{"check": "build_measured_in_run", "ok": True, "measured": 1}])
        builds = [s for s in st.samples if s["kind"] == "build"]
        self.assertEqual(len(builds), st.n["builds"])
        self.assertEqual({(s["network"], s["measured_in_run"]) for s in builds}, {(0, 1)})


MF_SRC = os.path.join(SLICE, "guest", "mf.py")


def mf_source():
    with open(MF_SRC) as f:
        return f.read()


def vocab_files(path):
    """vocab-check.sh files PATH: (exit code, its stdout and the offending places)."""
    r = subprocess.run([os.path.join(SLICE, "vocab-check.sh"), "files", path], capture_output=True, text=True)
    return r.returncode, r.stdout + r.stderr


def calls(tree, *names):
    for n in ast.walk(tree):
        if isinstance(n, ast.Call):
            f = n.func
            if (f.attr if isinstance(f, ast.Attribute) else getattr(f, "id", "")) in names:
                yield n


def strings(node):
    return [n.value for n in ast.walk(node) if isinstance(n, ast.Constant) and isinstance(n.value, str)]


def text_of(node):
    """The fixed text an expression can evaluate to: a string, the fixed parts of an
    f-string, both arms of a choice and both sides of a sum (not the strings an
    expression only uses, such as a query it runs)."""
    if isinstance(node, ast.Constant):
        return [node.value] if isinstance(node.value, str) else []
    if isinstance(node, ast.JoinedStr):
        return [s for v in node.values for s in text_of(v)]
    if isinstance(node, ast.FormattedValue):
        return text_of(node.value)
    if isinstance(node, ast.IfExp):
        return text_of(node.body) + text_of(node.orelse)
    if isinstance(node, ast.BinOp):
        return text_of(node.left) + text_of(node.right)
    if isinstance(node, ast.Dict):
        return [s for x in node.keys + node.values if x is not None for s in text_of(x)]
    return []


def output_literals(src):
    """The fixed text mf.py can write into a run's output or onto the terminal: every
    string in summary_md, the text of say()'s arguments, and the kinds, ids, keyword
    names and text values of its check() and sample() calls and of the run
    descriptions that session_ok() and serve() pass on to them."""
    tree = ast.parse(src)
    out = [s for n in ast.walk(tree) if isinstance(n, ast.FunctionDef) and n.name == "summary_md" for s in strings(n)]
    out += [s for c in calls(tree, "say") for a in c.args for s in text_of(a)]
    for c in calls(tree, "check", "sample"):
        out += [s for a in c.args for s in text_of(a)]
        out += [k.arg for k in c.keywords if k.arg] + [s for k in c.keywords for s in text_of(k.value)]
    out += [s for c in calls(tree, "session_ok", "serve") if c.args for s in text_of(c.args[0])]
    return out


def code_lines(code):
    """The lines of a function, and of the functions defined in it, that run code
    (dis.findlinestarts, which Python 3.9, the system Python of macOS, has too)."""
    lines = {ln for _, ln in dis.findlinestarts(code) if ln is not None and ln != code.co_firstlineno}
    for c in code.co_consts:
        if isinstance(c, types.CodeType):
            lines |= code_lines(c)
    return lines


def code_objects(code):
    yield code
    for c in code.co_consts:
        if isinstance(c, types.CodeType):
            yield from code_objects(c)


def check_records():
    """One record per check id, passing and failing in turn, with every keyword name
    the check() calls in mf.py pass, the keys and values of the run descriptions
    session_ok() and serve() get, and the facts compare_states returns."""
    tree = ast.parse(mf_source())
    numbers = {k.arg: 1 for c in calls(tree, "check") for k in c.keywords if k.arg}
    for c in calls(tree, "session_ok", "serve"):
        if c.args and isinstance(c.args[0], ast.Dict):
            for k, v in zip(c.args[0].keys, c.args[0].values):
                numbers[k.value] = v.value if isinstance(v, ast.Constant) else 1
    numbers.update(mf.compare_states([({"t": 1}, {"t": (1, 2, 3)})] * 2, 0)[1])
    return [{"check": cid, "ok": i % 2 == 0, **numbers} for i, cid in enumerate(mf.CHECK_IDS)]


def full_samples(**over):
    """Every kind of sample summary_md reads, with the fields it reads; over replaces
    a kind's list."""
    restore = {"kind": "restore", "seconds": 2.5, "database_bytes": 9e6, "datadir_bytes": 4e7, "indexes_all": 9,
               "constraints_all": 7, "extensions": 2, **{mf.key_of(t): 3 for t in mf.TOC_TYPES}}
    differing = [({"t": 1}, {"a": (1, 10, 20), "b": (2, 30, 40)}), ({"t": 1}, {"a": (1, 11, 20), "b": (2, 30, 40)})]
    header = {"header_" + h.replace("-", "_"): 1 for h in mf.diffclass.VARYING_HEADERS}
    kinds = {
        "build": [{"kind": "build", "seconds": 30.0, "size_total_bytes": 5e8, "size_output_bytes": 6e7, "measured_in_run": 1}],
        "restore": [restore, restore],
        "prepared_states": [{"kind": "prepared_states", **mf.compare_states(differing, 1)[1]}],
        "prepare": [{"kind": "prepare", "seconds": 0.4, "top_level_statements": 12, "database_bytes": 9e6}],
        "schema_check": [{"kind": "schema_check", "when": w, **{k: 2 for k in mf.HOOK_KEYS}}
                         for w in ("as_restored", "after_prepare")],
        "start": [{"kind": "start", "ready_ms": 900, "workspace_complete_ms": 1500, "between_requests_ms": 20.5,
                   "workspace_warm_ms": 80.0}],
        "step": [{"kind": "step", "step": s, "pass_": p, "ms": 12.0, "bytes": 3000, "items": i}
                 for s, i in (("A", None), ("B", 4)) for p in ("cold", "warm")],
        "statements": [{"kind": "statements", "step": "B", "pass_": "cold", "count": 5}],
        "server": [{"kind": "server", "rss_mib": 300.0, "pss_mib": 250.0, "connections_held": 4,
                    "connections_after_idle": 1, "rows_written": 3, "files_written": 0}],
        "control": [{"kind": "control", "seeded": True, "ready": True}],
        "control_step": [{"kind": "control_step", "step": "A", "status": 200, "items": None, "expect_status": 200,
                          "expect_items": None},
                         {"kind": "control_step", "step": "B", "status": 0, "items": 4, "expect_status": 200,
                          "expect_items": 4}],
        "pair": [{"kind": "pair", "step": "B", "body_identical": 0, "status_differs": 0, "header_other": 1,
                  "declared_parts_differing": 1, "unexplained_segments": 2, **header}],
        "varying_declarations": [{"kind": "varying_declarations", "step": "B", "count": 1}],
        "golden": [{"kind": "golden", "tables": 6}],
        "browser_step": [{"kind": "browser_step", "step": "A", "status": 200, "ms": 40.0, "bytes": 9000, "items": 4}],
        "outbound": [{"kind": "outbound", "app_out": 0, "app_destinations": 0, "app_dns": 3, "postgres_out": 0,
                      "other_out": 2}],
    }
    kinds.update(over)
    return [s for v in kinds.values() for s in v]


class SummaryVocabulary(unittest.TestCase):
    """summary.md is checked against the vocabulary after every run, and a word outside
    it rejects the run. These tests make summary_md write every sentence it can, and
    every string mf.py can write into the output or onto the terminal, and put them
    through vocab-check.sh."""

    @staticmethod
    def variants():
        """(name, samples, checks, mode, network_build): every branch of summary_md."""
        same = [({"t": 1}, {"a": (1, 10, 20)})] * 2
        quiet = {"header_" + h.replace("-", "_"): 0 for h in mf.diffclass.VARYING_HEADERS}
        return [
            ("full run, every kind of sample", full_samples(), check_records(), "full", False),
            ("build that needs the route out", full_samples(), check_records(), "quick", True),
            ("build reused", full_samples(build=[{"kind": "build", "seconds": 1.0, "size_total_bytes": 1,
                                                  "size_output_bytes": 1, "measured_in_run": 0}]), [], "quick", False),
            ("prepared copies identical, control not seeded and not ready, no header differs",
             full_samples(prepared_states=[{"kind": "prepared_states", **mf.compare_states(same, 0)[1]}],
                          control=[{"kind": "control", "seeded": False, "ready": False}], control_step=[],
                          pair=[{"kind": "pair", "step": "B", "body_identical": 1, "status_differs": 0, "header_other": 0,
                                 "declared_parts_differing": 0, "unexplained_segments": 0, **quiet}]),
             check_records()[:1], "quick", False),
            ("no samples and no checks", [], [], "quick", False),
        ]

    def test_every_sentence_of_the_summary_is_in_the_vocabulary(self):
        root = tempfile.mkdtemp(prefix="mf-summary-test.")
        self.addCleanup(shutil.rmtree, root)
        for i, (name, samples, checks, mode, network_build) in enumerate(self.variants()):
            with open(os.path.join(root, f"summary-{i}.md"), "w") as f:
                f.write(mf.summary_md(samples, checks, mode, network_build))
        rc, out = vocab_files(root)
        self.assertEqual(rc, 0, out)

    def test_the_variants_run_every_line_of_the_summary_writer(self):
        # A new sentence on a new line fails here until a variant writes it, and so puts
        # it through the vocabulary check above.
        code = mf.summary_md.__code__
        codes = set(code_objects(code))
        hit = set()

        def tracer(frame, event, arg):
            if frame.f_code not in codes:
                return None
            if event == "line":
                hit.add(frame.f_lineno)
            return tracer
        old = sys.gettrace()
        sys.settrace(tracer)
        try:
            for _, samples, checks, mode, network_build in self.variants():
                mf.summary_md(samples, checks, mode, network_build)
        finally:
            sys.settrace(old)
        self.assertEqual(sorted(code_lines(code) - hit), [], "lines of summary_md no variant runs")

    def test_every_fixed_string_mf_writes_is_in_the_vocabulary(self):
        # The arms of a one-line choice ('yes' or 'no') and the text of checks, samples
        # and terminal lines, whichever way a run goes.
        lits = output_literals(mf_source())
        self.assertGreater(len(lits), 200)
        rc, out = self.check_strings(lits)
        self.assertEqual(rc, 0, out)

    def test_the_fixed_string_check_finds_a_word_outside_the_vocabulary(self):
        src = ("def summary_md(s):\n    return f'{s} zebrafish'\n"
               "def other():\n    say('restore done'); x.check('id_ok', True, quagga=1); x.sample('kind', rep='okapi')\n"
               "    x.session_ok({'pass': 'axolotl'}, [])\n")
        lits = output_literals(src)
        for word in ("zebrafish", "quagga", "okapi", "axolotl"):
            self.assertTrue(any(word in s for s in lits), word)
        self.assertEqual(self.check_strings(lits)[0], 1)
        self.assertEqual(self.check_strings([s for s in lits if s not in (" zebrafish", "quagga", "okapi", "axolotl")])[0], 0)

    def check_strings(self, lits):
        root = tempfile.mkdtemp(prefix="mf-literals-test.")
        self.addCleanup(shutil.rmtree, root)
        path = os.path.join(root, "strings.txt")
        with open(path, "w") as f:
            f.write("\n".join(lits) + "\n")
        return vocab_files(path)


if __name__ == "__main__":
    unittest.main(verbosity=1)
