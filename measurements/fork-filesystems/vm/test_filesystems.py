"""Offline tests of vm/filesystems.py against a stand-in for the VM's commands: the filesystems are made as README.md
"Filesystems" says, and every check refuses the run when its condition does not hold, so that no filesystem is ever
left out of a run.

    python3 -I vm/test_filesystems.py
"""
import contextlib
import io
import os
import sys
import tempfile
import unittest
from types import SimpleNamespace

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import filesystems as FS  # noqa: E402
import test_figures as TF  # noqa: E402

ZFS_ROOT = {"mountpoint": "/mnt/ff-zfs", "mounted": "yes", "recordsize": "131072", "compression": "off", "atime": "off",
            "sync": "standard", "logbias": "latency", "primarycache": "all", "copies": "1", "redundant_metadata": "all",
            "dedup": "off",
            "checksum": "on", "xattr": "sa"}


class Host:
    """The VM as filesystems.py sees it. Each attribute is one command's answer; a test changes one of them."""

    def __init__(self):
        self.calls = []
        self.missing = set()
        self.modprobe_rc = 0
        self.version = "zfs-2.2.2-0ubuntu9.5\nzfs-kmod-2.2.2-0ubuntu9.4\n"
        self.lsblk = TF.LSBLK
        self.pools = ""
        self.mounted = set()
        self.disk_mounts = {}
        self.findmnt = {m: "xfs rw,noatime,attr2,inode64,logbufs=8,logbsize=32k,noquota" for m in FS.XFS_MOUNTS.values()}
        self.findmnt[FS.BTRFS_MNT] = "btrfs rw,noatime,max_inline=0,discard=async,space_cache=v2,subvolid=5,subvol=/"
        self.btrfs_df = TF.btrfs_df(0, 114688)
        self.fails = set()     # (command,) or (command, last argument): answered with exit 1
        self.info = {m: TF.XFS_INFO for m in FS.XFS_MOUNTS.values()}
        self.prealloc_rc = 0
        self.pool = {"health": "ONLINE", "ashift": "12", "cachefile": "none"}
        self.root = dict(ZFS_ROOT)
        self.params = {"zfs_arc_max": str(FS.ARC_MAX), "zfs_bclone_enabled": "0", "zfs_txg_timeout": "5"}

    def which(self, t):
        return None if t in self.missing else f"/usr/sbin/{t}"

    def read(self, path):
        name = os.path.basename(path)
        if name not in self.params:
            raise FileNotFoundError(path)
        return self.params[name] + "\n"

    def run(self, args):
        self.calls.append(args)
        ok = lambda out="": SimpleNamespace(returncode=0, stdout=out, stderr="")
        a = args
        if (a[0],) in self.fails or (a[0], a[-1]) in self.fails:
            return SimpleNamespace(returncode=1, stdout="", stderr=f"{a[0]}: failed in this test")
        if a[0] == "modprobe":
            return SimpleNamespace(returncode=self.modprobe_rc, stdout="", stderr="modprobe: FATAL: Module zfs not found")
        if a[:2] == ["zfs", "version"]:
            return ok(self.version)
        if a[0] == "lsblk":
            return ok(self.lsblk) if "-b" in a else ok(self.disk_mounts.get(a[-1], "\n"))
        if a[:2] == ["zpool", "list"]:
            return ok(self.pools)
        if a[0] == "mountpoint":
            return SimpleNamespace(returncode=0 if a[-1] in self.mounted else 32, stdout="", stderr="")
        if a[0] == "findmnt":
            return ok(self.findmnt[a[-1]] + "\n")
        if a[0] == "xfs_info":
            return ok(self.info[a[-1]])
        if a[:3] == ["xfs_spaceman", "-c", "freesp -s"]:
            return ok(TF.freesp(6000000))
        if a[:3] == ["xfs_spaceman", "-c", "prealloc -s"]:
            return SimpleNamespace(returncode=self.prealloc_rc, stdout="", stderr="prealloc: Inappropriate ioctl")
        if a[:2] == ["zpool", "get"]:
            return ok("".join(f"{k}\t{v}\n" for k, v in self.pool.items()))
        if a[:3] == ["btrfs", "filesystem", "df"]:
            return ok(self.btrfs_df)
        if a[:2] == ["zfs", "get"]:
            return ok("".join(f"{k}\t{v}\n" for k, v in self.root.items()))
        return ok()

    def prepare(self):
        return FS.prepare(TF.CONF, "501:20", self.run, self.read, self.which)

    def ran(self, *head):
        return [c for c in self.calls if c[:len(head)] == list(head)]


class Prepare(unittest.TestCase):
    def test_makes_both_xfs_filesystems_btrfs_and_the_pool_on_their_own_disks_and_checks_them(self):
        h = Host()
        lines = h.prepare()
        self.assertEqual([c[-1] for c in h.ran("wipefs")], ["/dev/vdb", "/dev/vdc", "/dev/vdd", "/dev/vde"])
        self.assertEqual(h.ran("mkfs.xfs"), [["mkfs.xfs", "-f", "-q", "-m", "reflink=1,rmapbt=0", "-b", "size=4096", d]
                                             for d in ("/dev/vdb", "/dev/vdc")])
        # database-fork's Btrfs: one copy of data and of metadata, no inline data, noatime, no compression
        self.assertEqual(h.ran("mkfs.btrfs"), [["mkfs.btrfs", "-q", "-f", "-L", "mfbtrfs", "-m", "single", "-d", "single",
                                                "/dev/vde"]])
        self.assertEqual(h.ran("mount"), [["mount", "-o", "noatime", "/dev/vdb", "/mnt/ff-xfs"],
                                          ["mount", "-o", "noatime", "/dev/vdc", "/mnt/ff-wal"],
                                          ["mount", "-o", "noatime,max_inline=0", "/dev/vde", "/mnt/ff-btrfs"]])
        create = h.ran("zpool", "create")[0]
        for opt in ("ashift=12", "cachefile=none", "compression=off", "atime=off", "mountpoint=/mnt/ff-zfs"):
            self.assertIn(opt, create)
        self.assertEqual(create[-2:], ["mfff", "/dev/vdd"])
        self.assertEqual(h.ran("sh"), [["sh", "-c", f"echo {FS.ARC_MAX} > {FS.ARC_PARAM}"]])
        self.assertEqual([c[-1] for c in h.ran("chown", "501:20")], ["/mnt/ff-xfs", "/mnt/ff-wal", "/mnt/ff-zfs",
                                                                      "/mnt/ff-btrfs"])
        # the checks come after everything is made, and the chown after the checks
        order = [c[0] for c in h.calls]
        self.assertLess(max(i for i, c in enumerate(order) if c == "zpool" and h.calls[i][1] == "create"),
                        order.index("findmnt"))
        self.assertLess(max(i for i, c in enumerate(order) if c == "findmnt"), order.index("chown"))
        self.assertIn("zfs userland 2.2.2-0ubuntu9.5, kernel module 2.2.2-0ubuntu9.4", lines)
        self.assertTrue(any("reflink=1 rmapbt=0" in ln for ln in lines), lines)
        self.assertIn("/mnt/ff-btrfs: btrfs, mount options rw,noatime,max_inline=0,discard=async,space_cache=v2,"
                      "subvolid=5,subvol=/, data=single metadata=single system=single", lines)
        self.assertTrue(any("redundant_metadata=all" in ln for ln in lines), lines)

    def test_removes_what_an_earlier_run_left_before_wiping(self):
        h = Host()
        h.pools = "mfff\n"
        h.mounted = {"/mnt/ff-xfs", "/mnt/ff-wal", "/mnt/ff-btrfs"}
        h.prepare()
        first_wipe = next(i for i, c in enumerate(h.calls) if c[0] == "wipefs")
        destroy = h.calls.index(["zpool", "destroy", "-f", "mfff"])
        umounts = [i for i, c in enumerate(h.calls) if c[0] == "umount"]
        self.assertEqual([h.calls[i][-1] for i in umounts], ["/mnt/ff-xfs", "/mnt/ff-wal", "/mnt/ff-btrfs"])
        self.assertLess(max([destroy, *umounts]), first_wipe)

    def test_leaves_alone_a_pool_of_another_name(self):
        h = Host()
        h.pools = "other\n"
        h.prepare()
        self.assertEqual(h.ran("zpool", "destroy"), [])


class Refusals(unittest.TestCase):
    """Each case changes one answer of a good host; the run is refused with a message naming the cause, and nothing
    is wiped when the refusal comes before the disks are made."""

    def refused(self, change, says, wiped=None):
        h = Host()
        change(h)
        with self.assertRaises(FS.Refuse) as cm:
            h.prepare()
        self.assertIn(says, str(cm.exception))
        if wiped is not None:
            self.assertEqual(bool(h.ran("wipefs")), wiped)
        return h

    def test_a_missing_command(self):
        for t in ("xfs_spaceman", "mkfs.btrfs", "btrfs"):
            with self.subTest(t=t):
                self.refused(lambda h: h.missing.add(t), f"missing commands: {t} ", wiped=False)

    def test_the_zfs_module_does_not_load(self):
        self.refused(lambda h: setattr(h, "modprobe_rc", 1), "modprobe zfs", wiped=False)

    def test_the_zfs_userland_and_module_are_different_releases(self):
        self.refused(lambda h: setattr(h, "version", "zfs-2.2.2-0ubuntu9.5\nzfs-kmod-2.2.0-0ubuntu1\n"),
                     "not the same OpenZFS release", wiped=False)

    def test_the_zfs_module_is_not_loaded_after_all(self):
        self.refused(lambda h: setattr(h, "version", "zfs-2.2.2-0ubuntu9.5\n"), "zfs-kmod", wiped=False)

    def test_a_data_disk_is_missing(self):
        self.refused(lambda h: setattr(h, "lsblk", TF.LSBLK.replace("vdd 42949672960 disk\n", "")),
                     "0 disks of 40 GiB for zfs", wiped=False)

    def test_two_disks_of_one_size(self):
        self.refused(lambda h: setattr(h, "lsblk", TF.LSBLK + "vdf 17179869184 disk\n"), "2 disks of 16 GiB for wal",
                     wiped=False)

    def test_a_data_disk_mounted_elsewhere(self):
        self.refused(lambda h: h.disk_mounts.update({"/dev/vdc": "/srv\n"}), "the wal disk /dev/vdc is mounted at /srv")

    def test_xfs_without_reflink(self):
        self.refused(lambda h: h.info.update({"/mnt/ff-xfs": TF.XFS_INFO.replace("reflink=1", "reflink=0")}),
                     "/mnt/ff-xfs: xfs_info shows reflink=0")

    def test_xfs_with_rmapbt(self):
        self.refused(lambda h: h.info.update({"/mnt/ff-wal": TF.XFS_INFO.replace("rmapbt=0", "rmapbt=1")}),
                     "/mnt/ff-wal: xfs_info shows rmapbt=1")

    def test_xfs_with_another_block_size(self):
        self.refused(lambda h: h.info.update({"/mnt/ff-xfs": TF.XFS_INFO.replace("bsize=4096   blocks=6291456",
                                                                                 "bsize=1024   blocks=6291456")}),
                     "bsize=1024")

    def test_xfs_mounted_with_atime(self):
        self.refused(lambda h: h.findmnt.update({"/mnt/ff-xfs": "xfs rw,relatime,attr2"}), "without noatime")

    def test_not_xfs_at_all(self):
        self.refused(lambda h: h.findmnt.update({"/mnt/ff-wal": "ext4 rw,noatime"}), "not a mounted XFS filesystem")

    def test_btrfs_mounted_with_atime(self):
        self.refused(lambda h: h.findmnt.update({FS.BTRFS_MNT: "btrfs rw,relatime,max_inline=0"}), "without noatime")

    def test_btrfs_without_max_inline_0(self):
        """Inline data sits in metadata, so the data and metadata figures would not be database-fork's."""
        self.refused(lambda h: h.findmnt.update({FS.BTRFS_MNT: "btrfs rw,noatime,space_cache=v2"}),
                     "mounted without max_inline=0")

    def test_btrfs_with_compression(self):
        for opt in ("compress=zstd:3", "compress-force=lzo"):
            with self.subTest(opt=opt):
                self.refused(lambda h: h.findmnt.update({FS.BTRFS_MNT: f"btrfs rw,noatime,max_inline=0,{opt}"}),
                             f"mounted with {opt}")

    def test_btrfs_chunks_not_single(self):
        """A DUP profile keeps two copies, which would double a figure against database-fork's."""
        for kind in ("Data", "Metadata", "System"):
            with self.subTest(kind=kind):
                self.refused(lambda h: setattr(h, "btrfs_df", TF.btrfs_df(0, 114688).replace(f"{kind}, single",
                                                                                              f"{kind}, DUP")),
                             f"{kind} is DUP, not single")

    def test_btrfs_df_unreadable(self):
        self.refused(lambda h: setattr(h, "btrfs_df", "ERROR: not a btrfs filesystem\n"), "no Data line")

    def test_not_btrfs_at_all(self):
        self.refused(lambda h: h.findmnt.update({FS.BTRFS_MNT: "ext4 rw,noatime"}), "not a mounted Btrfs filesystem")

    def test_mkfs_btrfs_or_its_mount_fails(self):
        self.refused(lambda h: h.fails.add(("mkfs.btrfs",)), "mkfs.btrfs on the btrfs disk failed")
        self.refused(lambda h: h.fails.add(("mount", FS.BTRFS_MNT)), "mount /mnt/ff-btrfs failed")

    def test_xfs_spaceman_cannot_drop_preallocations(self):
        self.refused(lambda h: setattr(h, "prealloc_rc", 1), "xfs_spaceman prealloc")

    def test_pool_properties(self):
        for k, bad in (("health", "DEGRADED"), ("ashift", "9")):
            with self.subTest(k=k):
                self.refused(lambda h: h.pool.update({k: bad}), f"{k} is {bad}")

    def test_root_dataset_properties(self):
        for k, bad in (("compression", "lz4"), ("atime", "on"), ("mounted", "no"), ("mountpoint", "/mfff")):
            with self.subTest(k=k):
                self.refused(lambda h: h.root.update({k: bad}), f"{k} is {bad}")

    def test_the_arc_limit_did_not_take(self):
        self.refused(lambda h: h.params.update({"zfs_arc_max": "0"}), "zfs_arc_max is 0")

    def test_main_prints_the_refusal_and_exits_1(self):
        h = Host()
        h.modprobe_rc = 1
        with tempfile.NamedTemporaryFile("w", suffix=".conf") as f:
            f.write(TF.CONF)
            f.flush()
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                rc = FS.main(["--conf", f.name, "--owner", "501:20"], h.run, h.read, h.which)
        self.assertEqual(rc, 1)
        self.assertTrue(err.getvalue().startswith("refusing the run: modprobe zfs"), err.getvalue())


if __name__ == "__main__":
    unittest.main(verbosity=1)
