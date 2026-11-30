"""Offline tests of guest/mf.py's install records and of how stage A ends.

  python3 -I tests/test_stage.py

The machine's commands (btrfs, tar, chown, the application's commands, net.sh) are
replaced by stand-ins over a scratch folder; what is proved is mf.py's own logic: when
an install counts as current, what a profile may state, that a failure late in the
stage still ends with its checks and summary written, and that every sentence the
summary can hold and every fixed string mf.py writes is in the vocabulary.
"""
import ast
import contextlib
import dis
import io
import json
import os
import re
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
import appdata  # noqa: E402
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
REAL_INSTALL_UNCHANGED = mf.install_unchanged


def fake_popen(cmd, *a, **k):
    """The stage's packet capture is not started; every other process is."""
    return mock.Mock() if cmd[0] == "tcpdump" else REAL_POPEN(cmd, *a, **k)


def setUpModule():
    # main turns cores off for its whole process (mf.no_cores). The tests here that call
    # it in this process leave cores as they are, so that the processes this module
    # starts begin with cores on and the test of no_cores proves something.
    p = mock.patch.object(mf, "no_cores", lambda: None)
    p.start()
    unittest.addModuleCleanup(p.stop)


class Machine(unittest.TestCase):
    """A scratch folder with the machine's commands replaced."""

    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="mf-stage-test.")
        self.addCleanup(shutil.rmtree, self.root)
        self.exit = {"install": 0, "build": 0}
        self.homes = []   # (section, the home it was given) for each install or build
        self.ran = []     # every command mf.run was given
        for name, value in (("run", lambda cmd, **k: (self.ran.append(cmd), fake_run(cmd, **k))[1]), ("btrfs_delete", fake_delete), ("btrfs_snapshot", fake_snapshot),
                            ("route_state", lambda: "open"), ("window_state", lambda: "open"), ("install_key", lambda prof: ("key-1", "v22")),
                            ("du_bytes", lambda path: 1), ("say", lambda msg: None),
                            # appdata.py's manifest matches (one test reads the real one)
                            ("install_unchanged", lambda prof: True),
                            ("timed_app_command", lambda prof, section, cwd, log, home=None:
                             (self.homes.append((section, home)), (self.exit[section], 1.0))[1])):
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

    def test_only_the_install_window_uses_the_installs_home(self):
        # The install and a network build, in the window, fill the install's home; every
        # other command of the application gets the run-time home, outside the install,
        # so that what it writes never changes the install (appdata.py's manifest).
        prof = make_profile(self.root, build={"command": "b", "network": True}, start={"command": "s"})
        self.assertEqual(mf.cmd_install(prof, "r1", fresh=True), 0)
        own = os.path.join(prof.app_root, "home")
        self.assertEqual(self.homes, [("install", own), ("build", own)])
        for section in ("start", "build", "install"):
            self.assertEqual(mf.app_env(prof, section, {})["HOME"], prof.run_home)
        self.assertEqual(mf.app_env(prof, "install", {}, home=own)["HOME"], own)
        self.assertEqual(mf.Profile(prof.dir).run_home, "/data/run/t/home")

    def test_every_command_of_the_application_gets_the_runs_temporary_folder(self):
        # Its temporary files land under /data/run, which the scrub removes, not in /tmp,
        # which appdata.py refuses; the install window makes the folder before its install.
        prof = make_profile(self.root, build={"command": "b", "network": True}, start={"command": "s"})
        self.assertEqual(mf.cmd_install(prof, "r1", fresh=True), 0)
        self.assertIn(["install", "-d", "-o", "mfapp", "-g", "mfapp", "-m", "0700", prof.run_tmp], self.ran)
        own = os.path.join(prof.app_root, "home")
        for section in ("start", "build", "install"):
            self.assertEqual(mf.app_env(prof, section, {})["TMPDIR"], prof.run_tmp)
        self.assertEqual(mf.app_env(prof, "install", {}, home=own)["TMPDIR"], prof.run_tmp)
        self.assertEqual(mf.Profile(prof.dir).run_tmp, "/data/run/t/tmp")

    def test_the_stage_and_its_children_write_no_core_dump(self):
        # A core would hold the memory of the application, a copy or a database outside
        # /data; main turns cores off before anything starts, for every process after it.
        code = """if 1:
            import contextlib, importlib, io, resource, sys
            sys.path.insert(0, sys.argv[1])
            main = importlib.import_module(sys.argv[2]).main
            hard = resource.getrlimit(resource.RLIMIT_CORE)[1]
            resource.setrlimit(resource.RLIMIT_CORE, (hard, hard))
            print(hard)
            with contextlib.redirect_stderr(io.StringIO()):
                main(["x", "nothing"])
            print(*resource.getrlimit(resource.RLIMIT_CORE))"""
        for module in ("mf", "stage_b"):
            with self.subTest(module):
                r = subprocess.run([sys.executable, "-I", "-B", "-c", code, os.path.join(SLICE, "guest"), module],
                                   capture_output=True, text=True)
                before, *after = r.stdout.split()
                self.assertNotEqual(before, "0", "cores were off before main: the test proves nothing")
                self.assertEqual(after, ["0", "0"], r.stderr[-500:])

    def test_a_refused_install_keeps_the_record_of_the_one_before(self):
        # With no window open nothing is installed, so the earlier install still holds.
        # The route's state reads open here, as it does on a guard changed since its
        # close (lima.yaml's boot rule): only a window (net.sh window) lets it install.
        prof = make_profile(self.root)
        self.assertEqual(mf.cmd_install(prof, "r1", fresh=True), 0)
        with mock.patch.object(mf, "window_state", lambda: "closed"):
            self.assertEqual(mf.cmd_install(prof, "r2", fresh=True), 1)
        self.assertEqual(self.needed(prof), mf.INSTALL_CURRENT)

    def test_an_install_changed_since_its_window_is_needed_again(self):
        # Something written into it after its window (or no manifest at all) makes it
        # untrusted: the run makes it again rather than reusing it.
        prof = make_profile(self.root)
        self.assertEqual(mf.cmd_install(prof, "r1", fresh=True), 0)
        with mock.patch.object(mf, "install_unchanged", REAL_INSTALL_UNCHANGED), \
                mock.patch.object(appdata, "ROOT", self.root):
            self.assertEqual(self.needed(prof), mf.INSTALL_NEEDED)   # no manifest
            os.makedirs(os.path.dirname(appdata.manifest_path(prof.name)))
            with open(appdata.manifest_path(prof.name), "w") as f:
                json.dump(appdata.manifest_of(prof.app_root), f)   # as the window left it
            self.assertEqual(self.needed(prof), mf.INSTALL_CURRENT)
            with open(os.path.join(prof.app_root, "home", "written-later"), "w") as f:
                f.write("x\n")
            self.assertEqual(self.needed(prof), mf.INSTALL_NEEDED)

    def test_uninstall_leaves_nothing_of_the_install_nor_its_manifest(self):
        prof = make_profile(self.root, build={"command": "b", "network": True})
        self.assertEqual(mf.cmd_install(prof, "r1", fresh=True), 0)
        with open(os.path.join(prof.app_root, "install-window.txt"), "w") as f:
            f.write("install: window destinations 2\n")
        with mock.patch.object(appdata, "ROOT", self.root):
            appdata.write_manifest(prof.name)
            manifest = appdata.manifest_path(prof.name)
            self.assertTrue(os.path.exists(manifest))
            with mock.patch.object(mf, "Profile", lambda pdir: prof):
                self.assertEqual(mf.main(["mf.py", "uninstall", prof.dir]), 0)
            self.assertFalse(os.path.exists(manifest))
        self.assertEqual(os.listdir(prof.app_root), [])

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


class GuardCounters(unittest.TestCase):
    """The stage reads its counters through net.sh, which must print every one of them."""

    def test_net_sh_prints_every_counter_the_stage_reads(self):
        # nft replaced: each counter answers with its own number, so a counter net.sh
        # leaves out is a failed reading, and a misread number shows.
        tmp = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, tmp)
        with open(os.path.join(tmp, "nft"), "w") as f:
            f.write('#!/bin/bash\ncase "$5" in app_out) n=1;; app_dns) n=2;; postgres_out) n=3;; other_out) n=4;;'
                    ' forward_out) n=5;; *) exit 1;; esac\necho "counter inet mfguard $5 { packets $n bytes 9 }"\n')
        os.chmod(os.path.join(tmp, "nft"), 0o755)
        with mock.patch.dict(os.environ, {"PATH": tmp + os.pathsep + os.environ["PATH"]}):
            got = mf.StageA.counters(types.SimpleNamespace(COUNTERS=mf.StageA.COUNTERS))
        self.assertEqual(got, {"app_out": 1, "app_dns": 2, "postgres_out": 3, "other_out": 4, "forward_out": 5})


class InstallScrub(unittest.TestCase):
    """The scrub removes every install in /data/app that is not exactly as its manifest
    recorded it, one with no manifest included, and keeps one that is; after it, the
    window's check finds nothing."""

    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="mf-installs-test.")
        self.addCleanup(shutil.rmtree, self.root)
        self.app = os.path.join(self.root, "data", "app")
        # btrfs_delete as a plain removal, and no folder is a subvolume.
        for p in (mock.patch.object(appdata, "ROOT", self.root),
                  mock.patch.object(mf, "btrfs_delete", self.rmtree),
                  mock.patch.object(mf, "run", lambda cmd, **k: types.SimpleNamespace(returncode=1)),
                  mock.patch.object(mf, "RUNS", os.path.join(self.root, "run")),
                  mock.patch.object(appdata, "running", lambda: {})):
            p.start()
            self.addCleanup(p.stop)

    @staticmethod
    def rmtree(path):
        if os.path.exists(path):
            shutil.rmtree(path)

    def install(self, name, manifest=True):
        d = os.path.join(self.app, name)
        for rel, text in (("installed/node_modules/m/index.js", "code"), ("home/.npmrc", "x"),
                          ("install.json", "{}"), ("install-window.txt", "install: 1")):
            os.makedirs(os.path.dirname(os.path.join(d, rel)), exist_ok=True)
            with open(os.path.join(d, rel), "w") as f:
                f.write(text)
        if manifest:
            appdata.write_manifest(name)
        return d

    def scrub(self):
        with contextlib.redirect_stdout(io.StringIO()) as out:
            n = mf.scrub_installs()
        return n, out.getvalue()

    def test_an_install_with_no_manifest_is_removed(self):
        d = self.install("old", manifest=False)
        n, out = self.scrub()
        self.assertEqual(os.listdir(d), [])
        self.assertEqual(n, {"checked": 1, "removed with no manifest": 1, "removed as changed": 0, "kept": 0})
        self.assertRegex(out, r"\A[0-9]{2}:[0-9]{2}:[0-9]{2} scrub installs: checked 1, "
                              r"removed with no manifest 1, removed as changed 0, kept 0\n\Z")

    def test_a_changed_install_is_removed_with_its_manifest_and_anything_added(self):
        d = self.install("changed")
        with open(os.path.join(d, "installed/node_modules/m/index.js"), "a") as f:
            f.write(" changed")
        os.makedirs(os.path.join(d, "written/by/the/app"))
        n, _ = self.scrub()
        self.assertEqual(os.listdir(d), [])
        self.assertFalse(os.path.lexists(appdata.manifest_path("changed")))
        self.assertEqual(n, {"checked": 1, "removed with no manifest": 0, "removed as changed": 1, "kept": 0})

    def test_a_matching_install_is_kept_as_it_is(self):
        d = self.install("same")
        before = appdata.manifest_of(d)
        os.makedirs(os.path.join(self.app, "uninstalled"))   # an empty folder is no install
        n, _ = self.scrub()
        self.assertEqual(appdata.manifest_of(d), before)
        self.assertTrue(appdata.install_matches("same"))
        self.assertEqual(n, {"checked": 1, "removed with no manifest": 0, "removed as changed": 0, "kept": 1})

    def test_after_the_scrub_the_window_opens(self):
        self.install("old", manifest=False)
        self.install("changed")
        with open(os.path.join(self.app, "changed", "install.json"), "w") as f:
            f.write('{"key": "other"}')
        self.install("same")
        self.assertEqual(appdata.found(), {"changed-installs": 2})
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(mf.scrub(), 0)
        self.assertEqual(appdata.found(), {})
        self.assertTrue(appdata.install_matches("same"))

    def test_the_runs_own_trees_go_before_the_install_is_compared(self):
        d = self.install("same")
        os.makedirs(os.path.join(d, "live", "db"))
        with contextlib.redirect_stdout(io.StringIO()) as out:
            mf.scrub()
        self.assertEqual(sorted(os.listdir(d)), ["home", "install-window.txt", "install.json", "installed"])
        self.assertIn("kept 1", out.getvalue())

    def test_a_killed_databases_shared_memory_segments_go_and_the_window_opens(self):
        shm = os.path.join(self.root, "dev", "shm")
        os.makedirs(shm)
        for e in ("PostgreSQL.1804289383", "PostgreSQL.846930886"):
            open(os.path.join(shm, e), "w").close()
        open(os.path.join(shm, "other"), "w").close()   # not a database's, not an application user's
        self.assertEqual(appdata.found(), {"shm-segments": 2})
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(mf.scrub(), 0)
        self.assertEqual(appdata.found(), {})
        self.assertEqual(os.listdir(shm), ["other"])

    def test_an_application_users_temporary_files_go_and_the_window_opens(self):
        # What the application wrote outside its TMPDIR (or before it had one) goes; what
        # other users own stays, and a link is removed, not followed.
        outside = os.path.join(self.root, "outside")
        os.makedirs(outside)
        open(os.path.join(outside, "kept"), "w").close()
        for rel in ("tmp/upload-1", "tmp/unpacked/part", "var/tmp/cache"):
            os.makedirs(os.path.dirname(os.path.join(self.root, rel)), exist_ok=True)
            open(os.path.join(self.root, rel), "w").close()
        os.symlink(outside, os.path.join(self.root, "tmp", "linked"))
        with mock.patch.object(appdata, "app_uids", lambda: set()), contextlib.redirect_stdout(io.StringIO()):
            mf.scrub()
        self.assertEqual(sorted(os.listdir(os.path.join(self.root, "tmp"))), ["linked", "unpacked", "upload-1"])
        with mock.patch.object(appdata, "app_uids", lambda: {os.getuid()}):
            self.assertEqual(appdata.found(), {"temp-files": 5})
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(mf.scrub(), 0)
            self.assertEqual(appdata.found(), {})
        self.assertIn("scrub outside data: files removed 5, database memory segments removed 0", out.getvalue())
        self.assertEqual(os.listdir(os.path.join(self.root, "tmp")), [])
        self.assertEqual(os.listdir(outside), ["kept"])

    def test_a_temporary_file_that_cannot_be_removed_fails_the_scrub(self):
        os.makedirs(os.path.join(self.root, "tmp"))
        open(os.path.join(self.root, "tmp", "upload-1"), "w").close()
        with mock.patch.object(appdata, "app_uids", lambda: {os.getuid()}), \
                mock.patch.object(mf.os, "unlink", lambda p: None), self.assertRaises(RuntimeError):
            mf.remove_temp_files()

    def test_an_install_that_cannot_be_emptied_fails_the_scrub(self):
        d = self.install("old", manifest=False)
        os.makedirs(os.path.join(d, "written"))
        with mock.patch.object(mf.shutil, "rmtree", lambda p: None), self.assertRaises(RuntimeError):
            self.scrub()


class CoreDumpScrub(unittest.TestCase):
    """The scrub removes every entry in the stores of core dumps without opening one, and
    prints of each only its program, read from its file name, and its time."""

    SLEEP = "_usr_bin_sleep.0.crash"
    NODE = "core.node.1001.0123456789abcdef0123456789abcdef.4242.1764500000000000.zst"

    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="mf-cores-test.")
        self.addCleanup(shutil.rmtree, self.root, True)
        p = mock.patch.object(appdata, "ROOT", self.root)
        p.start()
        self.addCleanup(p.stop)
        os.makedirs(self.at("usr/bin"))
        open(self.at("usr/bin/sleep"), "w").close()

    def at(self, rel):
        return os.path.join(self.root, rel)

    def dump(self, store, name, when=1764496800):   # 2025-11-30T10:00:00Z
        os.makedirs(self.at(store), exist_ok=True)
        p = self.at(os.path.join(store, name))
        with open(p, "w") as f:
            f.write("memory")
        os.chmod(p, 0)
        os.utime(p, (when, when))
        return p

    def remove(self):
        """remove_core_dumps, with any open of an entry in a store failing the test: by
        open, io.open or os.open; os.open of a folder (rmtree opens one to list it) is
        allowed."""
        stores = tuple(self.at(s) + os.sep for s in mf.corequiet.STORES)
        real_open, real_os_open = open, os.open

        def no_dump_opened(path, *a, **k):
            assert not str(path).startswith(stores), "a core dump was opened"
            return real_open(path, *a, **k)

        def no_dump_os_opened(path, flags, *a, **k):
            assert not (str(path).startswith(stores) and not os.path.isdir(path)), "a core dump was opened"
            return real_os_open(path, flags, *a, **k)
        with mock.patch("builtins.open", no_dump_opened), mock.patch("io.open", no_dump_opened), \
                mock.patch.object(mf.os, "open", no_dump_os_opened), \
                contextlib.redirect_stdout(io.StringIO()) as out:
            n = mf.remove_core_dumps()
        return n, [re.sub(r"^\d\d:\d\d:\d\d ", "", line) for line in out.getvalue().splitlines()]

    def test_every_store_is_emptied_unread_and_each_dump_named_only_by_its_program_and_time(self):
        self.dump("var/crash", self.SLEEP)
        self.dump("var/lib/systemd/coredump", self.NODE, when=1764500000)
        self.dump("var/lib/apport/coredump", "core._usr_bin_sleep.0.6f1e2d3c-4b5a-4968-8776-655443322110.4242.1764500000",
                  when=1764503000)
        n, out = self.remove()
        self.assertEqual(n, 3)
        self.assertEqual(out, ["core dump removed: program sleep, modified 2025-11-30T10:00:00Z",
                               "core dump removed: program node, modified 2025-11-30T10:53:20Z",
                               "core dump removed: program sleep, modified 2025-11-30T11:43:20Z",
                               "scrub core dumps: removed 3"])
        for s in mf.corequiet.STORES:
            self.assertEqual(os.listdir(self.at(s)), [], s)

    def test_no_part_of_a_dumps_file_name_but_its_program_is_printed(self):
        self.dump("var/crash", "_data_app_qzxshop_server.1001.crash")
        _, out = self.remove()
        self.assertEqual(out[0], "core dump removed: program server, modified 2025-11-30T10:00:00Z")
        self.assertNotIn("qzxshop", "\n".join(out))
        self.assertNotIn("1001", "\n".join(out))

    def test_a_link_is_removed_and_its_target_kept_and_a_folder_is_removed(self):
        target = self.at("kept")
        with open(target, "w") as f:
            f.write("x")
        os.makedirs(self.at("var/crash"))
        os.symlink(target, self.at("var/crash/" + self.SLEEP))
        os.makedirs(self.at("var/lib/systemd/coredump/" + self.NODE + "/inner"))
        n, out = self.remove()
        self.assertEqual(n, 2)
        self.assertTrue(os.path.exists(target))
        self.assertEqual(os.listdir(self.at("var/crash")), [])
        self.assertEqual(os.listdir(self.at("var/lib/systemd/coredump")), [])

    def test_no_store_is_no_dump(self):
        self.assertEqual(self.remove(), (0, ["scrub core dumps: removed 0"]))

    def test_a_dump_that_cannot_be_removed_fails_the_scrub_naming_no_part_of_it(self):
        self.dump("var/crash", self.SLEEP)

        def refuse(p):
            raise PermissionError(13, "Permission denied", p)
        with mock.patch.object(mf.os, "unlink", refuse), self.assertRaises(RuntimeError) as e:
            self.remove()
        self.assertEqual(str(e.exception), "scrub: a core dump could not be removed")
        # raised from None: no traceback shows the OSError, whose text holds the path
        self.assertTrue(e.exception.__suppress_context__)

    def test_a_dump_still_there_after_its_removal_fails_the_scrub(self):
        self.dump("var/crash", self.SLEEP)
        with mock.patch.object(mf.os, "unlink", lambda p: None), self.assertRaises(RuntimeError) as e:
            self.remove()
        self.assertEqual(str(e.exception), "scrub: a core dump is still there")

    def test_the_windows_check_refuses_every_store_the_scrub_empties(self):
        self.assertEqual(set(appdata.CORE_DIRS), set(mf.corequiet.STORES))

    def test_a_stuck_entry_does_not_keep_the_others_and_fails_the_scrub_after_them(self):
        self.dump("var/crash", self.SLEEP)
        self.dump("var/crash", "_usr_bin_sleep.1.crash")
        self.dump("var/lib/systemd/coredump", self.NODE)
        real_unlink = os.unlink

        def refuse_one(p):
            if p.endswith(self.SLEEP):
                raise PermissionError(13, "Permission denied", p)
            real_unlink(p)
        with mock.patch.object(mf.os, "unlink", refuse_one), self.assertRaises(RuntimeError) as e:
            self.remove()
        self.assertEqual(str(e.exception), "scrub: a core dump could not be removed")
        self.assertTrue(e.exception.__suppress_context__)
        self.assertEqual(os.listdir(self.at("var/crash")), [self.SLEEP])
        self.assertEqual(os.listdir(self.at("var/lib/systemd/coredump")), [])

    def test_an_entry_gone_between_the_listing_and_its_removal_is_no_failure(self):
        # Removed by someone else (a store's own clean-up) after the listing: nothing of
        # it is left, so it is neither a failure nor counted.
        self.dump("var/crash", self.SLEEP)
        real_listdir, listed = os.listdir, []

        def with_a_gone_one(p):
            names = real_listdir(p)
            if p == self.at("var/crash") and not listed:   # the first listing only
                listed.append(p)
                return names + ["_usr_bin_gone.0.crash"]
            return names
        with mock.patch.object(mf.os, "listdir", with_a_gone_one):
            n, out = self.remove()
        self.assertEqual(n, 1)
        self.assertEqual(out[-1], "scrub core dumps: removed 1")

    def test_the_program_read_from_each_stores_file_names(self):
        os.makedirs(self.at("usr/lib/postgresql/16/bin"))
        open(self.at("usr/lib/postgresql/16/bin/pg_ctl"), "w").close()
        hexid, boot = "0123456789abcdef0123456789abcdef", "6f1e2d3c-4b5a-4968-8776-655443322110"
        for store, name, want in (
                ("var/crash", "_usr_bin_sleep.0.crash", "sleep"),
                ("var/crash", "_usr_bin_sleep.0.upload", "sleep"),
                ("var/crash", "_usr_lib_postgresql_16_bin_pg_ctl.113.crash", "pg_ctl"),
                # a path no longer there: what follows its last _
                ("var/crash", "_opt_gone_bin_my_server.1001.crash", "server"),
                ("var/crash", ".lock", "unnamed"),
                ("var/crash", "notes.txt", "unnamed"),
                ("var/lib/apport/coredump", f"core._usr_bin_sleep.0.{boot}.42.1764500000", "sleep"),
                ("var/lib/systemd/coredump", f"core.node.1001.{hexid}.42.1764500000000000.zst", "node"),
                ("var/lib/systemd/coredump", f"core.Chrome_IOThread.1001.{hexid}.42.1764500000000000", "Chrome_IOThread"),
                ("var/lib/systemd/coredump", f"core.Web\\x20Content.1001.{hexid}.42.1764500000000000.zst", "Web_Content"),
                ("var/lib/systemd/coredump", "core.node", "unnamed")):
            with self.subTest(name=name):
                self.assertEqual(mf.core_program(store, name), want)


class ScrubSteps(unittest.TestCase):
    """mf.py scrub runs every step though one fails, and fails with the first failure once
    all have run; the core dumps go last, so an entry that cannot be removed leaves no
    subject data behind it."""

    SUBJECT = ("data/private/notes.txt", "data/dumps/shop.dump", "data/out/page.html", "data/profile/shop/profile.json",
               "data/run/shop/home/x", "data/app/shop/live/server.js", "var/lib/mf/secrets/creds.json",
               "var/lib/mf/run/earlier/stdout")

    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="mf-scrub-test.")
        self.addCleanup(shutil.rmtree, self.root, True)
        for p in (mock.patch.object(appdata, "ROOT", self.root),
                  mock.patch.object(appdata, "running", lambda: {}),
                  mock.patch.object(appdata, "app_uids", lambda: set()),
                  mock.patch.object(mf, "run", lambda cmd, **k: types.SimpleNamespace(returncode=1)),
                  mock.patch.object(mf, "btrfs_delete", InstallScrub.rmtree),
                  mock.patch.object(mf, "RUNS", self.at("var/lib/mf/run")),
                  mock.patch.object(mf, "SECRETS_DIR", self.at("var/lib/mf/secrets"))):
            p.start()
            self.addCleanup(p.stop)
        for rel in (*self.SUBJECT, "var/lib/mf/run/now/stdout", "var/crash/_usr_bin_node.1001.crash",
                    "var/lib/systemd/coredump/core.node.1001.0123456789abcdef0123456789abcdef.4242.1764500000000000.zst"):
            os.makedirs(os.path.dirname(self.at(rel)), exist_ok=True)
            open(self.at(rel), "w").close()

    def at(self, rel):
        return os.path.join(self.root, rel)

    def scrub(self):
        with contextlib.redirect_stdout(io.StringIO()):
            return mf.scrub("now")

    def left(self):
        return [rel for rel in self.SUBJECT if os.path.lexists(self.at(rel))]

    def test_everything_goes_but_the_runs_own_folder(self):
        self.assertEqual(self.scrub(), 0)
        self.assertEqual(self.left(), [])
        self.assertEqual(os.listdir(self.at("var/crash")) + os.listdir(self.at("var/lib/systemd/coredump")), [])
        self.assertEqual(os.listdir(self.at("var/lib/mf/run")), ["now"])

    def test_a_core_dump_that_cannot_be_removed_fails_the_scrub_after_the_subject_data_is_gone(self):
        real_unlink = os.unlink

        def refuse_crash(p, **k):
            if p.endswith(".crash"):
                raise PermissionError(13, "Permission denied", p)
            real_unlink(p, **k)
        with mock.patch.object(mf.os, "unlink", refuse_crash), self.assertRaises(RuntimeError) as e:
            self.scrub()
        self.assertEqual(str(e.exception), "scrub: a core dump could not be removed")
        self.assertEqual(self.left(), [])
        self.assertEqual(os.listdir(self.at("var/lib/systemd/coredump")), [])

    def test_a_failed_step_fails_the_scrub_with_its_error_after_every_later_step_ran(self):
        def broken():
            raise RuntimeError("scrub: installs failed")
        with mock.patch.object(mf, "scrub_installs", broken), self.assertRaises(RuntimeError) as e:
            self.scrub()
        self.assertEqual(str(e.exception), "scrub: installs failed")
        self.assertEqual(self.left(), [])
        self.assertFalse(os.path.lexists(self.at("var/lib/mf/run/earlier")))
        self.assertEqual(os.listdir(self.at("var/crash")), [])

    def test_with_two_failed_steps_the_first_ones_error_is_raised(self):
        def broken(msg):
            def f(*a):
                raise RuntimeError(msg)
            return f
        with mock.patch.object(mf, "remove_temp_files", broken("first")), \
                mock.patch.object(mf, "remove_runs", broken("second")), self.assertRaises(RuntimeError) as e:
            self.scrub()
        self.assertEqual(str(e.exception), "first")
        self.assertEqual(self.left(), ["var/lib/mf/run/earlier/stdout"])

    def test_a_running_database_stops_the_scrub_before_anything_is_removed(self):
        with mock.patch.object(mf, "run", lambda cmd, **k: types.SimpleNamespace(returncode=0)), \
                self.assertRaises(RuntimeError):
            self.scrub()
        self.assertEqual(self.left(), list(self.SUBJECT))


class RunFolders(unittest.TestCase):
    """The scrub removes every run's folder (run.sh's /var/lib/mf/run/RUN) but that of the
    run it is given: one a run's own cleanup failed to remove is removed by the next run."""

    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="mf-runs-test.")
        self.addCleanup(shutil.rmtree, self.root)
        self.runs = os.path.join(self.root, "run")
        p = mock.patch.object(mf, "RUNS", self.runs)
        p.start()
        self.addCleanup(p.stop)
        for rel in ("earlier/stdout", "earlier/window-setup/destinations.txt", "now/window-setup/lookups.txt",
                    "stray", "../outside/kept"):
            path = os.path.join(self.runs, rel)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            open(path, "w").close()
        os.symlink(os.path.join(self.root, "outside"), os.path.join(self.runs, "linked"))

    def test_every_other_runs_folder_goes_and_the_given_one_stays(self):
        mf.remove_runs("now")
        self.assertEqual(os.listdir(self.runs), ["now"])
        self.assertEqual(os.listdir(os.path.join(self.runs, "now", "window-setup")), ["lookups.txt"])
        self.assertTrue(os.path.exists(os.path.join(self.root, "outside", "kept")))   # a link is not followed

    def test_without_a_run_every_runs_folder_goes(self):
        mf.remove_runs()
        self.assertEqual(os.listdir(self.runs), [])
        os.rmdir(self.runs)
        mf.remove_runs()   # no folder at all

    def test_a_folder_that_cannot_be_removed_fails_the_scrub(self):
        with mock.patch.object(mf.shutil, "rmtree", lambda p: None), self.assertRaises(RuntimeError):
            mf.remove_runs("now")

    def test_the_scrub_and_its_command_pass_on_the_run_to_keep(self):
        calls = []
        with mock.patch.object(mf, "run", lambda cmd, **k: types.SimpleNamespace(returncode=1)), \
                mock.patch.object(mf.os.path, "isdir", lambda p: False), \
                mock.patch.object(mf, "scrub_installs", lambda: None), \
                mock.patch.object(mf, "remove_temp_files", lambda: 0), \
                mock.patch.object(mf, "remove_pg_segments", lambda: 0), \
                mock.patch.object(mf, "say", lambda msg: None), \
                mock.patch.object(mf, "remove_runs", calls.append):
            self.assertEqual(mf.scrub("now"), 0)
            for argv, want in ((["scrub"], None), (["scrub", "r-1"], "r-1")):
                self.assertEqual(mf.main(["mf.py", *argv]), 0)
                self.assertEqual(calls[-1], want)
            with mock.patch("sys.stderr", io.StringIO()):
                for argv in (["scrub", "Bad"], ["scrub", "../x"], ["scrub", "a", "b"]):
                    self.assertEqual(mf.main(["mf.py", *argv]), 2)
        self.assertEqual(calls, ["now", None, "r-1"])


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


def made_cluster(root, pg):
    """What pg's clusters get: (the text init appends to postgresql.conf, the statements
    that settle the golden copy), with initdb and the server replaced."""
    d = os.path.join(root, "cluster")
    statements = []
    with mock.patch.object(pg, "start", lambda datadir=None: None), \
            mock.patch.object(pg, "sql", lambda sql, db=mf.DB, check=True: statements.append(sql)):
        pg.init(d, {"db_password": "pw"})
        del statements[:]
        pg.settle_golden()
    with open(os.path.join(d, "postgresql.conf")) as f:
        return f.read(), statements


# What every cluster of stages A, C and D gets, as before stage B's conditions existed.
REPLAY_CONF = ("\n# mf real-app\n"
               f"listen_addresses = '127.0.0.1'\nport = {mf.PGPORT}\nunix_socket_directories = '{mf.SOCK}'\n"
               "shared_preload_libraries = 'pg_stat_statements'\npg_stat_statements.track = 'top'\n")


def copy_cost_choosers(sources):
    """sources: {file name: text} of guest code. The files other than mf.py that choose
    database conditions of their own: stage B's (COPY_COST), new ones (Conditions(...)),
    or a stage's CONDITIONS."""
    return sorted(n for n, text in sources.items()
                  if n != "mf.py" and re.search(r"\bCOPY_COST\b|\bConditions\(|\bCONDITIONS\s*=", text))


class DatabaseConditions(Stage):
    """Stages A, C and D replay the application on its own database with PostgreSQL's
    defaults; stage B's conditions (README.md, Database conditions) reach no other stage."""

    def test_stage_a_and_a_plain_pg_keep_autovacuum_on_and_analyze_the_golden_copy(self):
        # A plain mf.Pg is what stages C and D's database (a subclass made with a log path only) gets.
        for pg in (self.stage().pg, mf.Pg(os.path.join(self.root, "log"))):
            with self.subTest(pg=type(pg).__name__):
                shutil.rmtree(os.path.join(self.root, "cluster"), ignore_errors=True)
                self.assertEqual(made_cluster(self.root, pg), (REPLAY_CONF, ["ANALYZE", "CHECKPOINT"]))

    def test_the_golden_phase_settles_the_golden_copy_by_the_stages_conditions(self):
        st = self.stage()
        st.prof.p["visitor"] = {"hash_command": "h", "login": "v"}
        st.sec = {"visitor_password": "pw"}
        for conditions in (mf.REPLAY, mf.COPY_COST):
            with self.subTest(conditions=conditions.golden_settle):
                st.pg.conditions = conditions
                sent = []
                hashed = types.SimpleNamespace(returncode=0, stdout="hash\n", stderr="")
                with mock.patch.object(mf.subprocess, "run", lambda *a, **k: hashed), \
                        mock.patch.object(mf, "app_env", lambda prof, section, sec: {}), \
                        mock.patch.object(mf, "fingerprint", lambda pg: {"t": (1, 1, 1)}), \
                        mock.patch.object(st, "seed", lambda: True), mock.patch.object(st, "write_names", lambda: None), \
                        mock.patch.object(st.pg, "rows", lambda sql, db=mf.DB: [["1"]]), \
                        mock.patch.object(st.pg, "stop", lambda: sent.append("stop")), \
                        mock.patch.object(st.pg, "sql", lambda sql, db=mf.DB, check=True: sent.append(sql)):
                    st.phase_golden()
                self.assertEqual(sent, [*conditions.golden_settle, "stop"])

    def test_only_stage_b_chooses_database_conditions(self):
        guest = os.path.join(SLICE, "guest")
        sources = {}
        for name in os.listdir(guest):
            if name.endswith(".py"):
                with open(os.path.join(guest, name)) as f:
                    sources[name] = f.read()
        self.assertGreaterEqual(len(sources), 5)
        self.assertEqual(copy_cost_choosers(sources), ["stage_b.py"])
        # The forms a stage would use are caught.
        for bad in ("    CONDITIONS = mf.COPY_COST\n", "pg = mf.Pg(log, mf.COPY_COST)\n",
                    "pg = mf.Pg(log, mf.Conditions('fsync = off', ()))\n", "    CONDITIONS = mf.REPLAY\n"):
            with self.subTest(bad=bad):
                self.assertEqual(copy_cost_choosers({"stage_cd.py": bad}), ["stage_cd.py"])
        self.assertEqual(copy_cost_choosers({"stage_cd.py": "pg = mf.Pg(log)\n", "mf.py": "CONDITIONS = REPLAY"}), [])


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
        self.commands = []

        def run(cmd, check=True, capture=False, **_):
            self.commands.append(cmd)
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

    ZERO = "app_out 0\napp_dns 0\npostgres_out 0\nother_out 0\nforward_out 0\n"

    def test_counters_read_twice_pass(self):
        self.counters_from(self.ZERO, self.ZERO)
        self.assertEqual(self.st.run(), 0)
        checks = self.outputs()
        self.assertIn("PASS outbound_as_expected packets=0 lookups=0 expected_packets=0 expected_lookups=0", checks)
        self.assertIn("PASS forwarded_none forwarded=0 expected_forwarded=0", checks)
        self.assertTrue(checks[-1].startswith("PASS run_completed"))

    def test_a_forwarded_packet_dropped_fails_the_run_and_is_in_the_sample(self):
        # Stage B's containers send through the VM; one that reaches for the outside is
        # dropped by the guard's forward chain, and that is reported and fails the run.
        self.counters_from(self.ZERO, self.ZERO.replace("forward_out 0", "forward_out 3"))
        self.assertEqual(self.st.run(), 1)
        checks = self.outputs()
        self.assertIn("FAIL forwarded_none forwarded=3 expected_forwarded=0", checks)
        self.assertIn("PASS outbound_as_expected packets=0 lookups=0 expected_packets=0 expected_lookups=0", checks)
        out = [s for s in self.st.samples if s["kind"] == "outbound"]
        self.assertEqual([s["forward_out"] for s in out], [3])
        with open(os.path.join(self.st.out, "summary.md")) as f:
            self.assertIn("dropped; expected none | 3 |", f.read())

    def test_the_stage_makes_the_run_time_home_and_temporary_folder_for_the_application_user(self):
        self.counters_from(self.ZERO, self.ZERO)
        self.assertEqual(self.st.run(), 0)
        for d in (self.st.prof.run_home, self.st.prof.run_tmp):
            self.assertIn(["install", "-d", "-o", "mfapp", "-g", "mfapp", "-m", "0700", d], self.commands)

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
        self.counters_from(self.ZERO, "app_out 0\napp_dns 0\npostgres_out 0\nother_out 0\n")
        self.assertEqual(self.st.run(), 1)
        self.assertTrue(self.outputs()[-1].startswith("FAIL run_completed"))

    def test_an_end_check_that_cannot_run_fails_with_the_outputs_written(self):
        self.counters_from(self.ZERO, self.ZERO)
        self.route["route_closed_end"] = "raise"
        self.assertEqual(self.st.run(), 1)
        self.assertTrue(any(c.startswith("FAIL route_closed_end") for c in self.outputs()))


class BrowserPhase(Stage):
    def launch(self):
        """phase_browser with its server, database and node replaced: (the command, the
        environment, how many of mf.run's commands came before it) for each launch."""
        st = self.stage(session={"steps": [{"name": "s"}]}, ready_path="/")
        st.creds, st.pg = {}, mock.Mock()
        launched = []

        def node(cmd, **k):
            launched.append((cmd, k["env"], len(self.ran)))
            return types.SimpleNamespace(returncode=0, stdout="", stderr="")
        secrets = os.path.join(self.root, "secrets")
        os.makedirs(secrets)
        with mock.patch.object(mf, "SECRETS_DIR", secrets), mock.patch.object(mf.subprocess, "run", node), \
                mock.patch.object(mf, "write_counters", lambda pg: {}), mock.patch.object(mf.time, "sleep", lambda s: None), \
                mock.patch.object(st, "reset", lambda cold: None), mock.patch.object(st, "new_server", mock.Mock()), \
                mock.patch.object(st, "after_run", lambda where, written: None):
            st.phase_browser()
        self.assertEqual(len(launched), st.n["browser"])
        return st, launched

    def test_the_browser_gets_a_temporary_folder_of_its_own_user_root_not_the_applications(self):
        # The defect: the browser, run as root, was given the application user's 0700
        # folder; Chromium could not make its shared memory there, and its page crashed
        # right after loading, so every browser step failed.
        st, launched = self.launch()
        for cmd, env, before in launched:
            self.assertEqual(cmd[0], "node")   # run as the stage's own user, root, not through as_app_user
            tmp = env["TMPDIR"]
            self.assertIn(["install", "-d", "-o", "root", "-g", "root", "-m", "0700", tmp], self.ran[:before])
            self.assertNotEqual(tmp, st.prof.run_tmp)
        self.assertEqual(mf.Profile(st.prof.dir).browser_tmp, "/data/run/t/browser-tmp")   # under what the scrub empties


# A stand-in for Playwright, put in place of the guest's by a module loaded first: its page
# loads with 200, the browser logs its shared memory failure (with a page's words beside it),
# the page crashes or not as CRASH says, and filling the login form times out.
FAKE_PLAYWRIGHT = r"""
const Module = require("module");
const resolve = Module._resolveFilename;
Module._resolveFilename = function (req, ...rest) {
  return req === "/opt/mf-tools/node_modules/playwright" ? __filename : resolve.call(this, req, ...rest);
};
const crash = process.env.CRASH === "1";
const handlers = {};
const page = {
  on: (ev, f) => { handlers[ev] = f; },
  goto: async () => {
    process.stderr.write("  pw:browser [pid=7][err] Creating shared memory in /data/run/t/tmp/.org.chromium.Chromium.x " +
      "failed: Permission denied (13) PAGE-WORDS\n  pw:browser [pid=7][err] other PAGE-WORDS\n");
    if (crash) handlers.crash();
    handlers.pageerror(new Error("PAGE-WORDS"));
    return { status: () => 200 };
  },
  url: () => "http://127.0.0.1:1/login?next=PAGE-WORDS",
  evaluate: async () => ({ ready_state: "complete", labels: 2, inputs: 2, labels_matching: [1, 1], body_chars: 40 }),
  getByLabel: () => ({ count: async () => 1, fill: async () => { throw new Error("fill: Timeout 30000ms exceeded PAGE-WORDS"); } }),
};
module.exports = { chromium: { launch: async () => ({ version: () => "149.0.7827.0", close: async () => {},
  newContext: async () => ({ newPage: async () => page }) }) } };
"""


class BrowserDiagnostic(unittest.TestCase):
    """session_browser.cjs's line on a failed session holds counts and harness words only."""

    WORDS = {"where": {"launch", "login_page", "login_fields", "login_submit", "steps"}, "url_scheme": {"http", "https"},
             "ready_state": {"loading", "interactive", "complete"}}

    def diagnostic(self, crash):
        d = tempfile.mkdtemp(prefix="mf-browser-test.")
        self.addCleanup(shutil.rmtree, d)
        files = {"pw.cjs": FAKE_PLAYWRIGHT, "creds.json": json.dumps({"LOGIN": "v", "PASSWORD": "p"}),
                 "profile.json": json.dumps({"session": {"steps": [], "login": {"browser": {
                     "path": "/login", "fields": [{"label": "Login", "value": "{LOGIN}"}, {"label": "Password", "value": "{PASSWORD}"}],
                     "submit": "Log in", "wait_path": "/"}}}})}
        for name, text in files.items():
            with open(os.path.join(d, name), "w") as f:
                f.write(text)
        r = subprocess.run(["node", "-r", os.path.join(d, "pw.cjs"), os.path.join(SLICE, "guest", "session_browser.cjs"),
                            os.path.join(d, "profile.json"), "http://127.0.0.1:1", os.path.join(d, "creds.json")],
                           capture_output=True, text=True, timeout=60, env={**os.environ, "CRASH": str(int(crash))})
        self.assertEqual((r.returncode, r.stdout), (1, ""), r.stderr[-500:])
        lines = [ln for ln in r.stderr.splitlines() if ln.startswith("diagnostic ")]
        self.assertEqual(len(lines), 1, r.stderr[-500:])
        self.assertNotIn("pw:browser", r.stderr)
        return json.loads(lines[0][len("diagnostic "):])

    @unittest.skipUnless(shutil.which("node"), "node is not on PATH")
    def test_a_crashed_page_is_named_with_the_browsers_shared_memory_failures_counted(self):
        d = self.diagnostic(crash=True)
        self.assertEqual({k: d[k] for k in ("where", "goto_status", "crashed", "shm_failures", "page_errors")},
                         {"where": "login_fields", "goto_status": 200, "crashed": True, "shm_failures": 1, "page_errors": 1})
        self.assertNotIn("labels", d)   # a crashed page is not read

    @unittest.skipUnless(shutil.which("node"), "node is not on PATH")
    def test_the_diagnostic_holds_numbers_and_harness_words_only(self):
        for crash in (True, False):
            with self.subTest(crash=crash):
                d = self.diagnostic(crash)
                self.assertNotIn("PAGE-WORDS", json.dumps(d))
                for k, v in d.items():
                    if isinstance(v, str):
                        self.assertTrue(v in self.WORDS.get(k, ()) or (k == "browser_version" and re.fullmatch(r"[0-9.]+", v)), k)
                    else:
                        self.assertTrue(v is None or isinstance(v, (bool, int, float))
                                        or (isinstance(v, list) and all(isinstance(x, int) for x in v)), k)
                if not crash:
                    self.assertEqual((d["on_login_path"], d["fields_found"], d["labels_matching"]), (True, [1, 1], [1, 1]))


def temporary_folder_sites(sources):
    """sources: {file name: text} of guest Python. The functions that hand a process a
    TMPDIR: {(file, function)} for each dict key "TMPDIR", env["TMPDIR"] = ... or
    TMPDIR=... keyword."""
    found = set()
    for name, text in sources.items():
        for fn in ast.walk(ast.parse(text)):
            if not isinstance(fn, (ast.FunctionDef, ast.AsyncFunctionDef)):
                continue
            for node in ast.walk(fn):
                keys = []
                if isinstance(node, ast.Dict):
                    keys = node.keys
                elif isinstance(node, (ast.Assign, ast.AugAssign)):
                    targets = node.targets if isinstance(node, ast.Assign) else [node.target]
                    keys = [t.slice for t in targets if isinstance(t, ast.Subscript)]
                elif isinstance(node, ast.Call):
                    keys = [ast.Constant(k.arg) for k in node.keywords]
                if any(isinstance(k, ast.Constant) and k.value == "TMPDIR" for k in keys):
                    found.add((name, fn.name))
    return found


class TemporaryFolderOwners(unittest.TestCase):
    """Every process the stages give a TMPDIR runs as the user who owns that folder: a
    folder of another user, 0700, is one the process cannot write (the browser's defect)."""

    # (file, function) -> (the user its process runs as, the test proving the folder is that user's)
    SITES = {
        ("mf.py", "app_env"): ("mfapp", "test_stage.StageEnd.test_the_stage_makes_the_run_time_home_and_temporary_folder_for_the_application_user"),
        ("mf.py", "framework_version"): ("mfapp", "test_stage.StageEnd.test_the_stage_makes_the_run_time_home_and_temporary_folder_for_the_application_user"),
        ("mf.py", "browser_env"): ("root", "test_stage.BrowserPhase.test_the_browser_gets_a_temporary_folder_of_its_own_user_root_not_the_applications"),
        ("stage_cd.py", "node"): ("root", "test_stage_cd.StageDFlow.test_stage_d_node_gets_a_temporary_folder_of_its_own_user"),
    }

    def test_every_process_given_a_temporary_folder_has_its_owner_proved(self):
        guest = os.path.join(SLICE, "guest")
        sources = {}
        for name in os.listdir(guest):
            if name.endswith(".py"):
                with open(os.path.join(guest, name)) as f:
                    sources[name] = f.read()
        self.assertGreaterEqual(len(sources), 5)
        self.assertEqual(temporary_folder_sites(sources), set(self.SITES),
                         "a new TMPDIR: add it here with its process's user and a test that the folder is that user's")
        for site, (user, test) in self.SITES.items():
            with self.subTest(site=site):
                module, cls, method = test.split(".")
                with open(os.path.join(HERE, module + ".py")) as f:
                    tree = ast.parse(f.read())
                methods = {(c.name, m.name) for c in tree.body if isinstance(c, ast.ClassDef)
                           for m in c.body if isinstance(m, ast.FunctionDef)}
                self.assertIn((cls, method), methods, test)
        # The other files hand no process a TMPDIR of their own.
        for name in os.listdir(guest):
            if not name.endswith(".py") and os.path.isfile(os.path.join(guest, name)):
                with open(os.path.join(guest, name), errors="replace") as f:
                    code = [ln for ln in f if not ln.lstrip().startswith(("#", "//", "*"))]
                self.assertEqual([ln for ln in code if re.search(r"\bTMPDIR\s*[=:]", ln)], [], name)

    def test_the_scan_finds_each_form_of_a_temporary_folder(self):
        for bad in ('def f(p):\n    return {"TMPDIR": p}\n', 'def f(env):\n    env["TMPDIR"] = "/tmp/x"\n',
                    'def f(p):\n    return dict(PATH="/bin", TMPDIR=p)\n'):
            with self.subTest(bad=bad):
                self.assertEqual(temporary_folder_sites({"stage_x.py": bad}), {("stage_x.py", "f")})
        self.assertEqual(temporary_folder_sites({"stage_x.py": 'def f(env):\n    return env.get("TMPDIR")\n'}), set())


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
                      "other_out": 2, "forward_out": 0}],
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
