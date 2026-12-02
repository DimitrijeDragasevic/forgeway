#!/usr/bin/env python3
"""What of a subject application is on this VM's disk or running in it, run as root
before the route out opens (net.sh open) and before stage B's microVM root filesystem
is built (setup-b.sh). Prints counts only, never a name or a path.

  appdata.py [run RUN]       nothing of an application may be there but its installs,
                             each as it was when its install window closed; with RUN,
                             the run that is going on, its own folder may hold the
                             records of its earlier windows
  appdata.py [run RUN] install NAME
                             the same, and the install window's own exception: the
                             profile NAME's folder holds exactly profile.json and its
                             source (source.tar.gz or source/)
  appdata.py manifest NAME   records the install NAME as it is (run.sh, once the install
                             window has closed): every entry's path, type, size, mode and
                             content hash, in MANIFESTS, outside the install

An install (/data/app/NAME) may hold the install's own entries only (INSTALL_ENTRIES:
the installed and built trees, the package manager's home and the install's records),
which hold the application's code and dependencies, never its rows, and must match its
manifest exactly: no entry added, removed or changed since its window closed (nothing
the application wrote while it ran). In every allowed folder no symbolic link may lead
out of it and no file may have a hard link outside it. Everything else counts: any
entry of the databases, profiles, dumps, Neon's storage, the outputs and notes, the
run homes, the CRIU images, any run's folder in RUNS (but RUN's, while it holds only
WINDOW_RECORDS, each holding only RECORD_FILES, none a link or hard-linked), any
container (running or stopped), and any database, application, microVM, forwarder,
stage namespace or stage unit still there. Outside those folders, it counts what the
application or a database leaves where the harness does not put it: each entry in the
temporary folders (TEMP_DIRS) that an application user (SERVER_USERS) owns, each entry in
/dev/shm that is a database's shared memory segment (PostgreSQL.*) or holds anything an
application user owns, and any core dump (CORE_DIRS).

Prints "appdata KIND N" for each kind found, and exits 1 when there is any; exits 0
when there is none.
"""
import collections
import hashlib
import json
import os
import pwd
import re
import shutil
import stat
import subprocess
import sys

ROOT = "/"   # the machine's root; tests point it at a scratch folder
# The folders that only ever hold an application's data, its outputs or its notes.
DATA_DIRS = {"pg": "databases", "profile": "profiles", "dumps": "dumps", "neon": "neon-storage",
             "private": "outputs", "out": "outputs", "run": "run-homes"}
CRIU = "dev/shm/mfb-criu"
# run.sh's folder for each run (mf.py's RUNS), which holds the stage's output; a run's own
# cleanup can fail to remove it. Before a window, the run's folder holds at most the
# records net.sh close wrote for its earlier windows (run.sh's close_route LABEL).
RUNS = "var/lib/mf/run"
WINDOW_RECORDS = frozenset({"window-setup", "window-setup-b", "window-setup-neon", "window-setup-cd"})
RECORD_FILES = frozenset({"destinations.txt", "lookups.txt"})
MANIFESTS = "var/lib/mf/install-manifests"
# What mf.py's install leaves in /data/app/NAME (its trees and INSTALL_RECORDS).
INSTALL_ENTRIES = frozenset({"installed", "built", "home", "install.json", "install.json.tmp", "install-window.txt"})
SOURCES = ("source.tar.gz", "source")
# Where the application or a database could leave its data outside the folders above:
# temporary files (the application's TMPDIR is under its run home, mf.py app_env, but a
# program may ignore it), the shared memory segments of a database killed while it ran,
# and core dumps (mf.py and fc-init.sh turn cores off; a core of anything still refuses).
SERVER_USERS = ("mfapp", "postgres")
TEMP_DIRS = ("tmp", "var/tmp")
SHM = "dev/shm"
PG_SEGMENT = "PostgreSQL."
CORE_DIRS = ("var/crash", "var/lib/systemd/coredump", "var/lib/apport/coredump")


def at(*parts):
    return os.path.join(ROOT, *parts)


def entries(path):
    try:
        return sorted(os.listdir(path))
    except (FileNotFoundError, NotADirectoryError):
        return []


def command(cmd):
    """(exit code, output) of a command; 127 when it is not there."""
    if not shutil.which(cmd[0]):
        return 127, ""
    r = subprocess.run(cmd, capture_output=True, text=True)
    return r.returncode, r.stdout


def running():
    """Counts of what is running: database, application, microVM and forwarder processes,
    stage B's namespaces, stage units and containers. A container list that cannot be
    read where Docker is installed counts as one container."""
    n = collections.Counter()
    for cmd in (["pgrep", "-x", "postgres"], ["pgrep", "-u", "mfapp"], ["pgrep", "-x", "firecracker"],
                ["pgrep", "-f", "/opt/mf/nsfwd\\.py"]):
        rc, out = command(cmd)
        n["processes"] += max(1, len(out.split())) if rc == 0 else 0   # found, even with no ID printed
    _, out = command(["ip", "netns", "list"])
    n["namespaces"] = sum(1 for line in out.splitlines() if line.split() and re.fullmatch(r"mfbs?\d+", line.split()[0]))
    _, out = command(["systemctl", "list-units", "--no-legend", "--plain", "--state=active,activating", "mf-stage-*"])
    n["stages"] = sum(1 for line in out.splitlines() if line.strip())
    rc, out = command(["docker", "ps", "-aq"])
    if rc != 127:
        n["containers"] = len(out.split()) if rc == 0 else max(1, len(out.split()))
    return n


def app_uids():
    """The user IDs of SERVER_USERS that exist on this machine."""
    uids = set()
    for user in SERVER_USERS:
        try:
            uids.add(pwd.getpwnam(user).pw_uid)
        except KeyError:
            pass
    return uids


def owned(base, uids):
    """How many entries of the tree at base (base included, a link not followed) a user
    in uids owns."""
    if not os.path.lexists(base):
        return 0
    paths = [base]
    if os.path.isdir(base) and not os.path.islink(base):
        for d, dirs, files in os.walk(base):
            paths += [os.path.join(d, x) for x in dirs + files]
    return sum(1 for p in paths if os.lstat(p).st_uid in uids)


def tree_links(base, counts, inodes):
    """Walks base (a file or a folder, not followed when it is a link): counts each
    symbolic link that leads out of base, and notes every hard-linked file's inode."""
    if os.path.islink(base):
        counts["links"] += 1
        return
    real = os.path.realpath(base)
    paths = [base]
    if os.path.isdir(base):
        for d, dirs, files in os.walk(base):
            paths += [os.path.join(d, x) for x in dirs + files]
    for p in paths:
        st = os.lstat(p)
        if stat.S_ISLNK(st.st_mode):
            if os.path.commonpath([real, os.path.realpath(p)]) != real:
                counts["links"] += 1
        elif not stat.S_ISDIR(st.st_mode) and st.st_nlink > 1:
            inodes[(st.st_dev, st.st_ino)].append(st.st_nlink)


def manifest_of(app):
    """Every entry under the install folder app: relative path -> [type, size, mode, sha256
    of the content (a link's target for a link, "" for a folder)]."""
    out = {}
    for d, dirs, files in os.walk(app):
        dirs.sort()
        for name in sorted(dirs + files):
            p = os.path.join(d, name)
            st = os.lstat(p)
            if stat.S_ISLNK(st.st_mode):
                kind, digest = "link", hashlib.sha256(os.readlink(p).encode()).hexdigest()
            elif stat.S_ISDIR(st.st_mode):
                kind, digest = "dir", ""
            elif stat.S_ISREG(st.st_mode):
                h = hashlib.sha256()
                with open(p, "rb") as f:
                    for block in iter(lambda: f.read(1 << 20), b""):
                        h.update(block)
                kind, digest = "file", h.hexdigest()
            else:
                kind, digest = "other", ""
            out[os.path.relpath(p, app)] = [kind, st.st_size if kind == "file" else 0, stat.S_IMODE(st.st_mode), digest]
    return out


def manifest_path(name):
    return at(MANIFESTS, f"{name}.json")


def install_matches(name, app=None):
    """Whether the install folder app (default /data/app/NAME) is exactly as its manifest
    recorded it."""
    try:
        with open(manifest_path(name)) as f:
            recorded = json.load(f)
    except (OSError, ValueError):
        return False
    return recorded == manifest_of(app or at("data", "app", name))


def write_manifest(name):
    os.makedirs(at(MANIFESTS), mode=0o700, exist_ok=True)
    os.chmod(at(MANIFESTS), 0o700)   # makedirs leaves a folder that was there as it was
    tmp = manifest_path(name) + ".tmp"
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        json.dump(manifest_of(at("data", "app", name)), f, sort_keys=True)
    os.replace(tmp, manifest_path(name))


def plain(path, kind):
    """Whether path is a folder (kind "dir") or a file with no other link ("file"), and not
    a symbolic link."""
    st = os.lstat(path)
    return stat.S_ISDIR(st.st_mode) if kind == "dir" else stat.S_ISREG(st.st_mode) and st.st_nlink == 1


def run_folder_allowed(path):
    """Whether the run's folder holds only the records of its earlier windows."""
    if not plain(path, "dir"):
        return False
    for e in entries(path):
        rec = os.path.join(path, e)
        if e not in WINDOW_RECORDS or not plain(rec, "dir"):
            return False
        if any(f not in RECORD_FILES or not plain(os.path.join(rec, f), "file") for f in entries(rec)):
            return False
    return True


def on_disk(install_name=None, run_name=None):
    """Counts of what is on disk outside what is allowed (the module's docstring)."""
    n = collections.Counter()
    inodes = collections.defaultdict(list)
    n["run-folders"] = sum(1 for r in entries(at(RUNS)) if r != run_name or not run_folder_allowed(at(RUNS, r)))
    for d, kind in DATA_DIRS.items():
        names = entries(at("data", d))
        if d == "profile" and install_name is not None and install_name in names:
            names.remove(install_name)
            prof = at("data", "profile", install_name)
            got = entries(prof) if os.path.isdir(prof) and not os.path.islink(prof) else []
            if len(got) != 2 or "profile.json" not in got or not set(got) & set(SOURCES):
                n["profiles"] += 1
            else:
                for e in got:
                    tree_links(os.path.join(prof, e), n, inodes)
        n[kind] += len(names)
    for name in entries(at("data", "app")):
        app = at("data", "app", name)
        if os.path.islink(app) or not os.path.isdir(app):
            n["app-entries"] += 1
            continue
        extra = [e for e in entries(app) if e not in INSTALL_ENTRIES]
        n["app-entries"] += len(extra)
        # An empty folder holds nothing (mf.py uninstall leaves it); any other must be
        # exactly as its manifest recorded it.
        if entries(app) and not extra:
            for e in entries(app):
                tree_links(os.path.join(app, e), n, inodes)
            n["changed-installs"] += not install_matches(name)
    # A hard-linked file has every one of its links inside the allowed folders.
    n["hard-links"] = sum(1 for seen in inodes.values() if len(seen) < seen[0])
    n["criu-images"] = int(os.path.lexists(at(CRIU)))
    uids = app_uids()
    n["temp-files"] = sum(owned(at(d, e), uids) for d in TEMP_DIRS for e in entries(at(d)))
    n["shm-segments"] = sum(1 for e in entries(at(SHM)) if at(SHM, e) != at(CRIU)
                            and (e.startswith(PG_SEGMENT) or owned(at(SHM, e), uids)))
    n["core-dumps"] = sum(len(entries(at(d))) for d in CORE_DIRS)
    return n


def found(install_name=None, run_name=None):
    n = on_disk(install_name, run_name)
    n.update(running())
    return {k: v for k, v in sorted(n.items()) if v}


def main(argv):
    def named(args, word):
        return len(args) >= 2 and args[0] == word and re.fullmatch(r"[a-z0-9-]+", args[1])

    args, run_name, name = argv[1:], None, None
    if len(args) == 2 and named(args, "manifest"):
        write_manifest(args[1])
        return 0
    if named(args, "run"):
        run_name, args = args[1], args[2:]
    if len(args) == 2 and named(args, "install"):
        name, args = args[1], []
    if args:
        print(__doc__, file=sys.stderr)
        return 2
    left = found(name, run_name)
    for kind, count in left.items():
        print(f"appdata {kind} {count}")
    return 1 if left else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
