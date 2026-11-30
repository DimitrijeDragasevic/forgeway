"""Offline tests of guest/appdata.py, the check net.sh open and setup-b.sh run before the
route out opens or the microVM root filesystem is built, and of net.sh open's use of it.

  python3 -I tests/test_appdata.py

The machine is a scratch folder (appdata.ROOT) and its commands (pgrep, ip, systemctl,
docker) are stand-ins: each test puts one thing of an application on disk or running and
proves that it refuses, or proves that what is allowed passes.
"""
import contextlib
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "guest"))
import appdata  # noqa: E402

REAL_APP_UIDS = appdata.app_uids


class Machine(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="mf-appdata-test.")
        self.addCleanup(shutil.rmtree, self.root)
        self.answers = {}   # the first words of a command -> (exit, output)
        self.uids = set()   # the application users' IDs; everything here is the tester's
        for p in (mock.patch.object(appdata, "ROOT", self.root),
                  mock.patch.object(appdata, "command", self.command),
                  mock.patch.object(appdata, "app_uids", lambda: self.uids)):
            p.start()
            self.addCleanup(p.stop)

    def command(self, cmd):
        for n in (4, 3, 2, 1):
            key = tuple(cmd[:n])
            if key in self.answers:
                return self.answers[key]
        # pgrep finds nothing (exit 1); Docker is there with no container.
        return (1, "") if cmd[0] == "pgrep" else (0, "")

    def path(self, *parts):
        return os.path.join(self.root, *parts)

    def write(self, rel, text="x"):
        p = self.path(rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w") as f:
            f.write(text)
        return p

    def install(self, name="app"):
        """An install as its window leaves it, with its manifest recorded."""
        self.write(f"data/app/{name}/installed/node_modules/pg/index.js", "module.exports = 1\n")
        self.write(f"data/app/{name}/built/build/server.js", "listen()\n")
        self.write(f"data/app/{name}/home/.npm/_cacache/index", "cache\n")
        self.write(f"data/app/{name}/install.json", "{}")
        self.write(f"data/app/{name}/install-window.txt", "install: window destinations 2\n")
        appdata.write_manifest(name)

    def found(self, install=None, run=None):
        return appdata.found(install, run)


class Nothing(Machine):
    def test_an_empty_machine_passes(self):
        self.assertEqual(self.found(), {})
        self.assertEqual(appdata.main(["appdata.py"]), 0)

    def test_an_unchanged_install_passes_both_forms(self):
        self.install()
        self.assertEqual(self.found(), {})
        self.assertEqual(self.found("app"), {})

    def test_an_empty_install_folder_passes(self):
        os.makedirs(self.path("data/app/app"))
        self.assertEqual(self.found(), {})


class OnDisk(Machine):
    def test_each_folder_of_subject_data_refuses(self):
        for d, kind in (("pg", "databases"), ("profile", "profiles"), ("dumps", "dumps"), ("neon", "neon-storage"),
                        ("private", "outputs"), ("out", "outputs"), ("run", "run-homes")):
            with self.subTest(d):
                self.write(f"data/{d}/app/f")
                self.assertEqual(self.found(), {kind: 1})
                shutil.rmtree(self.path("data", d))

    def test_criu_images_refuse(self):
        os.makedirs(self.path("dev/shm/mfb-criu"))
        self.assertEqual(self.found(), {"criu-images": 1})

    def test_an_application_users_temporary_files_refuse(self):
        # The application may ignore its TMPDIR (mf.py app_env); what it or a database
        # leaves in the temporary folders counts, each entry of a tree.
        for d in ("tmp", "var/tmp"):
            with self.subTest(d):
                self.write(f"{d}/upload-1")
                self.write(f"{d}/unpacked/part")
                self.assertEqual(self.found(), {})   # another user's (root's, the system's)
                self.uids = {os.getuid()}
                self.assertEqual(self.found(), {"temp-files": 3})
                self.uids = set()
                shutil.rmtree(self.path(d))

    def test_both_application_users_count_and_a_missing_one_is_none(self):
        users = {"mfapp": 1001, "postgres": 113}

        def getpwnam(name):
            if name not in users:
                raise KeyError(name)
            return mock.Mock(pw_uid=users[name])
        with mock.patch.object(appdata.pwd, "getpwnam", getpwnam):
            self.assertEqual(REAL_APP_UIDS(), {1001, 113})
            del users["postgres"]
            self.assertEqual(REAL_APP_UIDS(), {1001})

    def test_a_databases_shared_memory_segment_refuses(self):
        # A database killed while it ran leaves its segments, which can hold query data.
        self.write("dev/shm/PostgreSQL.1804289383")
        self.write("dev/shm/other")
        self.assertEqual(self.found(), {"shm-segments": 1})
        self.uids = {os.getuid()}   # anything an application user owns there counts too
        self.assertEqual(self.found(), {"shm-segments": 2})

    def test_criu_images_count_once(self):
        self.uids = {os.getuid()}
        self.write("dev/shm/mfb-criu/1/pages-1.img")
        self.assertEqual(self.found(), {"criu-images": 1})

    def test_any_core_dump_refuses(self):
        # Cores are off for the stage (mf.py no_cores); one of anything holds its memory.
        self.write("var/crash/_usr_bin_node.1001.crash")
        self.write("var/lib/systemd/coredump/core.postgres.113.zst")
        self.write("var/lib/apport/coredump/core._usr_bin_node.1001.6f1e2d3c-4b5a-4968-8776-655443322110.4242.1764500000")
        self.assertEqual(self.found(), {"core-dumps": 3})

    def test_an_entry_beside_an_install_refuses(self):
        # A copy's tree, a live tree or anything else the scrub should have removed.
        for extra in ("live", "copy1", "golden", "notes.txt"):
            with self.subTest(extra):
                self.install()
                self.write(f"data/app/app/{extra}")
                self.assertEqual(self.found(), {"app-entries": 1})
                os.unlink(self.path("data/app/app", extra))

    def test_a_file_or_link_in_place_of_an_install_folder_refuses(self):
        self.write("data/app/stray")
        os.symlink(self.path("data/pg"), self.path("data/app/linked"))
        self.assertEqual(self.found(), {"app-entries": 2})


class InstallManifest(Machine):
    def test_a_file_written_into_home_after_the_window_refuses(self):
        self.install()
        self.write("data/app/app/home/.npm/_logs/debug.log", "rendered page")
        self.assertEqual(self.found(), {"changed-installs": 1})
        self.assertEqual(self.found("app"), {"changed-installs": 1})

    def test_a_file_changed_in_built_refuses(self):
        self.install()
        self.write("data/app/app/built/build/server.js", "listen(1)\n")
        self.assertEqual(self.found(), {"changed-installs": 1})

    def test_a_same_size_change_a_mode_change_and_a_removal_each_refuse(self):
        for change in ("same-size", "mode", "removed", "record"):
            with self.subTest(change):
                self.install()
                p = self.path("data/app/app/installed/node_modules/pg/index.js")
                if change == "same-size":
                    self.write("data/app/app/installed/node_modules/pg/index.js", "module.exports = 2\n")
                elif change == "mode":
                    os.chmod(p, 0o777)
                elif change == "removed":
                    os.unlink(p)
                else:
                    self.write("data/app/app/install-window.txt", "install: window destinations 3\n")
                self.assertEqual(self.found(), {"changed-installs": 1})
                shutil.rmtree(self.path("data/app"))

    def test_an_install_without_a_manifest_refuses(self):
        self.install()
        os.unlink(appdata.manifest_path("app"))
        self.assertEqual(self.found(), {"changed-installs": 1})
        self.write("var/lib/mf/install-manifests/app.json", "not json")
        self.assertEqual(self.found(), {"changed-installs": 1})

    def test_the_manifest_is_kept_outside_the_install_and_private(self):
        self.install()
        p = appdata.manifest_path("app")
        self.assertFalse(os.path.realpath(p).startswith(os.path.realpath(self.path("data"))))
        self.assertEqual(os.stat(p).st_mode & 0o777, 0o600)
        self.assertEqual(os.stat(os.path.dirname(p)).st_mode & 0o777, 0o700)
        os.chmod(os.path.dirname(p), 0o755)   # a folder left open by something else
        appdata.write_manifest("app")
        self.assertEqual(os.stat(os.path.dirname(p)).st_mode & 0o777, 0o700)
        with open(p) as f:
            m = json.load(f)
        self.assertEqual(m["home/.npm/_cacache/index"][0], "file")
        self.assertEqual(m["home/.npm/_cacache/index"][1], len("cache\n"))

    def test_the_manifest_command_records_the_install(self):
        self.write("data/app/app/install.json", "{}")
        self.assertEqual(appdata.main(["appdata.py", "manifest", "app"]), 0)
        self.assertEqual(self.found(), {})


class Links(Machine):
    def test_a_link_out_of_an_install_refuses(self):
        self.install()
        os.symlink(self.path("data/pg"), self.path("data/app/app/home/out"))
        appdata.write_manifest("app")   # recorded in the window: still refused
        self.assertEqual(self.found(), {"links": 1})

    def test_an_install_entry_that_is_a_link_refuses(self):
        self.install()
        shutil.rmtree(self.path("data/app/app/home"))
        os.makedirs(self.path("elsewhere"))
        os.symlink(self.path("elsewhere"), self.path("data/app/app/home"))
        appdata.write_manifest("app")
        self.assertEqual(self.found(), {"links": 1})

    def test_a_link_inside_an_install_tree_passes(self):
        self.install()
        os.symlink("../pg/index.js", self.path("data/app/app/installed/node_modules/pg/alias.js"))
        appdata.write_manifest("app")
        self.assertEqual(self.found(), {})

    def test_a_hard_link_out_of_an_install_refuses(self):
        self.install()
        os.link(self.path("data/app/app/installed/node_modules/pg/index.js"), self.path("outside"))
        appdata.write_manifest("app")
        self.assertEqual(self.found(), {"hard-links": 1})

    def test_a_hard_link_between_the_installs_own_trees_passes(self):
        self.install()
        os.link(self.path("data/app/app/installed/node_modules/pg/index.js"), self.path("data/app/app/home/pg.js"))
        appdata.write_manifest("app")
        self.assertEqual(self.found(), {})


class InstallWindow(Machine):
    def profile(self, *entries, name="app"):
        for e in entries:
            if e == "source":
                self.write(f"data/profile/{name}/source/server.js")
            else:
                self.write(f"data/profile/{name}/{e}")

    def test_profile_json_and_its_source_pass_only_in_the_install_form(self):
        for source in ("source.tar.gz", "source"):
            with self.subTest(source):
                self.profile("profile.json", source)
                self.assertEqual(self.found("app"), {})
                self.assertEqual(self.found(), {"profiles": 1})
                shutil.rmtree(self.path("data/profile"))

    def test_any_other_entry_in_the_profile_folder_refuses(self):
        for extra in ("data.sql", "app.dump", "prepare.sh", "source.tar.gz"):
            with self.subTest(extra):
                self.profile("profile.json", "source", extra)
                self.assertEqual(self.found("app"), {"profiles": 1})
                shutil.rmtree(self.path("data/profile"))

    def test_a_profile_folder_without_its_source_or_profile_json_refuses(self):
        for entries in (("profile.json",), ("source.tar.gz",), ("data.sql", "source.tar.gz")):
            with self.subTest(entries):
                self.profile(*entries)
                self.assertEqual(self.found("app"), {"profiles": 1})
                shutil.rmtree(self.path("data/profile"))

    def test_another_profiles_folder_refuses(self):
        self.profile("profile.json", "source")
        self.profile("profile.json", "source", name="other")
        self.assertEqual(self.found("app"), {"profiles": 1})

    def test_a_profile_folder_that_is_a_link_refuses(self):
        self.profile("profile.json", "source", name="real")
        os.symlink(self.path("data/profile/real"), self.path("data/profile/app"))
        self.assertEqual(self.found("app"), {"profiles": 2})

    def test_a_link_in_the_profile_folder_refuses(self):
        self.profile("source")
        self.write("elsewhere.json")
        os.symlink(self.path("elsewhere.json"), self.path("data/profile/app/profile.json"))
        self.assertEqual(self.found("app"), {"links": 1})
        os.unlink(self.path("data/profile/app/profile.json"))
        self.profile("profile.json")
        os.symlink(self.path("data/dumps"), self.path("data/profile/app/source/dumps"))
        self.assertEqual(self.found("app"), {"links": 1})

    def test_a_hard_link_out_of_the_profile_folder_refuses(self):
        self.profile("profile.json", "source")
        os.link(self.path("data/profile/app/source/server.js"), self.path("outside"))
        self.assertEqual(self.found("app"), {"hard-links": 1})


class RunFolders(Machine):
    """run.sh's folder for each run (/var/lib/mf/run/RUN): one a run's cleanup failed to
    remove refuses every window; the run that is going on may keep its earlier windows'
    records only."""

    def records(self, run="now", labels=("setup", "setup-b", "setup-neon")):
        for label in labels:
            self.write(f"var/lib/mf/run/{run}/window-{label}/destinations.txt", "")
            self.write(f"var/lib/mf/run/{run}/window-{label}/lookups.txt", "")
        os.makedirs(self.path("var/lib/mf/run", run), exist_ok=True)

    def test_another_runs_folder_refuses_in_every_form(self):
        self.write("var/lib/mf/run/earlier/stdout", "phase restore")
        self.profile = self.write("data/profile/app/profile.json")
        self.write("data/profile/app/source.tar.gz")
        for install, run in ((None, None), (None, "now"), ("app", "now"), ("app", None)):
            with self.subTest(install=install, run=run):
                self.assertEqual(self.found(install, run), {"run-folders": 1} if install else
                                 {"run-folders": 1, "profiles": 1})

    def test_the_runs_own_folder_passes_with_its_earlier_windows_records_only(self):
        for labels in ((), ("setup",), ("setup", "setup-b", "setup-neon")):
            with self.subTest(labels=labels):
                self.records(labels=labels)
                self.assertEqual(self.found(run="now"), {})
                self.assertEqual(self.found(), {"run-folders": 1})
                self.assertEqual(self.found(run="other"), {"run-folders": 1})
                shutil.rmtree(self.path("var/lib/mf/run"))

    def test_anything_else_in_the_runs_own_folder_refuses(self):
        def stage_output():
            self.write("var/lib/mf/run/now/stdout", "phase restore")

        def later_window():
            self.write("var/lib/mf/run/now/window-install/destinations.txt")

        def other_record():
            self.write("var/lib/mf/run/now/window-setup/install.out")

        def record_as_file():
            shutil.rmtree(self.path("var/lib/mf/run/now/window-setup"))
            self.write("var/lib/mf/run/now/window-setup")

        def record_link():
            os.unlink(self.path("var/lib/mf/run/now/window-setup/lookups.txt"))
            self.write("data/dumps/app.dump")
            os.symlink(self.path("data/dumps/app.dump"), self.path("var/lib/mf/run/now/window-setup/lookups.txt"))
            os.unlink(self.path("data/dumps/app.dump"))

        def hard_link():
            os.link(self.path("var/lib/mf/run/now/window-setup/lookups.txt"), self.path("outside"))

        def folder_link():
            os.rename(self.path("var/lib/mf/run/now"), self.path("elsewhere"))
            os.symlink(self.path("elsewhere"), self.path("var/lib/mf/run/now"))

        for case in (stage_output, later_window, other_record, record_as_file, record_link, hard_link, folder_link):
            with self.subTest(case.__name__):
                self.records()
                case()
                self.assertEqual(self.found(run="now"), {"run-folders": 1})
                for p in ("var/lib/mf/run", "elsewhere", "outside"):
                    if os.path.isdir(self.path(p)):
                        shutil.rmtree(self.path(p))
                    elif os.path.lexists(self.path(p)):
                        os.unlink(self.path(p))

    def test_the_allowed_records_are_those_of_run_sh_windows_before_its_last(self):
        # run.sh's close_route LABEL [tolerate] writes window-LABEL; the install window is
        # the last one, so its record is never there when a window opens.
        with open(os.path.join(os.path.dirname(HERE), "run.sh")) as f:
            labels = set(re.findall(r"^\s*close_route ([a-z-]+)(?: tolerate)?$", f.read(), re.M))
        self.assertEqual(labels, {"setup", "setup-b", "setup-neon", "setup-cd", "install"})
        self.assertEqual(appdata.WINDOW_RECORDS, {f"window-{x}" for x in labels - {"install"}})

    def test_the_command_takes_the_run_in_both_forms(self):
        self.records()
        self.write("data/profile/app/profile.json")
        self.write("data/profile/app/source.tar.gz")
        with redirect_stdout(io.StringIO()):
            self.assertEqual(appdata.main(["appdata.py", "run", "now", "install", "app"]), 0)
            self.assertEqual(appdata.main(["appdata.py", "install", "app"]), 1)
            shutil.rmtree(self.path("data/profile"))
            self.assertEqual(appdata.main(["appdata.py", "run", "now"]), 0)
            self.assertEqual(appdata.main(["appdata.py"]), 1)


class Running(Machine):
    def test_each_process_kind_refuses(self):
        for cmd in (("pgrep", "-x", "postgres"), ("pgrep", "-u", "mfapp"), ("pgrep", "-x", "firecracker"),
                    ("pgrep", "-f", "/opt/mf/nsfwd\\.py")):
            with self.subTest(cmd):
                self.answers = {cmd: (0, "101\n102\n")}
                self.assertEqual(self.found(), {"processes": 2})
                # pgrep's exit 0 is a match even when it prints no process ID
                self.answers = {cmd: (0, "")}
                self.assertEqual(self.found(), {"processes": 1})

    def test_stage_b_namespaces_refuse_and_others_do_not(self):
        self.answers = {("ip", "netns", "list"): (0, "mfb1 (id: 0)\nmfbs2\nother3\nmfbx\n")}
        self.assertEqual(self.found(), {"namespaces": 2})

    def test_an_active_stage_unit_refuses(self):
        self.answers = {("systemctl", "list-units"): (0, "mf-stage-b-r1.service loaded active running\n")}
        self.assertEqual(self.found(), {"stages": 1})

    def test_running_and_stopped_containers_refuse(self):
        # Only docker ps -a (answered here) lists stopped containers too.
        self.answers = {("docker", "ps", "-aq"): (0, "a1b2\nc3d4\n")}
        self.assertEqual(self.found(), {"containers": 2})

    def test_a_container_list_that_cannot_be_read_refuses(self):
        self.answers = {("docker", "ps", "-aq"): (1, "")}
        self.assertEqual(self.found(), {"containers": 1})

    def test_a_machine_without_docker_has_no_containers(self):
        self.answers = {("docker", "ps", "-aq"): (127, "")}
        self.assertEqual(self.found(), {})


class Command(Machine):
    def test_it_prints_counts_only_and_exits_1(self):
        self.install(name="secretname")
        self.write("data/app/secretname/home/x")
        self.write("data/dumps/secretname.dump")
        out = io.StringIO()
        with redirect_stdout(out):
            self.assertEqual(appdata.main(["appdata.py", "install", "secretname"]), 1)
        lines = out.getvalue().splitlines()
        self.assertEqual(lines, ["appdata changed-installs 1", "appdata dumps 1"])
        self.assertTrue(all(re.fullmatch(r"appdata [a-z-]+ \d+", line) for line in lines))

    def test_a_malformed_call_is_a_usage_error(self):
        for argv in (["install"], ["install", "../x"], ["install", "A"], ["manifest"], ["check", "x"], ["install", "a", "b"],
                     ["run"], ["run", "Bad"], ["run", "a", "b"], ["run", "a", "manifest", "b"], ["install", "a", "run", "b"],
                     ["run", "a", "run", "b"], ["run", "a", "install"]):
            with self.subTest(argv), mock.patch("sys.stderr", io.StringIO()):
                self.assertEqual(appdata.main(["appdata.py", *argv]), 2)


class NetOpen(unittest.TestCase):
    """net.sh open's own part: its lines up to the window's first change to the machine,
    with appdata.py replaced by a stand-in that records its arguments."""

    def open(self, *args, rc=0):
        with open(os.path.join(os.path.dirname(HERE), "guest", "net.sh")) as f:
            lines = f.read().splitlines()
        start = lines.index("  open)")
        end = next(i for i in range(start, len(lines)) if lines[i].strip().startswith('mkdir -p "$WIN"'))
        with tempfile.TemporaryDirectory() as tmp:
            fake, called = os.path.join(tmp, "appdata.py"), os.path.join(tmp, "called")
            with open(fake, "w") as f:
                f.write(f"import json, sys\njson.dump(sys.argv[1:], open({called!r}, 'w'))\n"
                        f"print('appdata databases 2')\nprint('a line that is not a count')\nsys.exit({rc})\n")
            body = "\n".join(lines[start:end]).replace("/opt/mf/appdata.py", fake)
            # net.sh's data (the data disk's mount, which test_stage_cd's NetOpen runs on the
            # whole script) finds no disk here
            script = "data() { :; }\ncase $1 in\n" + body + "\n    echo opened ;;\nesac\n"
            r = subprocess.run(["bash", "-c", script, "net.sh", "open", *args], capture_output=True, text=True)
            with contextlib.suppress(FileNotFoundError), open(called) as f:
                return r.returncode, r.stdout, r.stderr, json.load(f)
            return r.returncode, r.stdout, r.stderr, None

    def test_each_form_runs_its_check_before_the_route_opens(self):
        for args in ((), ("run", "r1"), ("install", "sample"), ("run", "r1", "install", "sample")):
            want = list(args)
            with self.subTest(args=args):
                rc, out, _, called = self.open(*args)
                self.assertEqual((rc, out, called), (0, "opened\n", want))

    def test_a_finding_refuses_and_only_its_counts_reach_the_error(self):
        for args in ((), ("run", "r1"), ("run", "r1", "install", "sample")):
            with self.subTest(args=args):
                rc, out, err, _ = self.open(*args, rc=1)
                self.assertEqual((rc, out), (1, ""))
                self.assertIn("appdata databases 2", err)
                self.assertNotIn("not a count", err)

    def test_any_other_form_is_a_usage_error_and_checks_nothing(self):
        for args in (("install",), ("sample",), ("install", "sample", "x"), ("run",), ("run", "r1", "x"),
                     ("install", "sample", "run", "r1"), ("run", "r1", "run", "r2"), ("as", "r1"),
                     ("as", "r1", "install", "sample")):
            with self.subTest(args=args):
                rc, out, _, called = self.open(*args)
                self.assertEqual((rc, out, called), (2, "", None))


if __name__ == "__main__":
    unittest.main()
