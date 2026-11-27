"""Offline tests of vm/figures.py: each parser reads the tools' output into the figure README.md defines, and refuses
output it cannot read rather than reading it as 0.

    python3 -I vm/test_figures.py
"""
import os
import sys
import unittest
from types import SimpleNamespace

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import figures as F  # noqa: E402

# xfs_info of a 24 GiB filesystem made by mkfs.xfs -m reflink=1,rmapbt=0 -b size=4096 (xfsprogs 6.6's layout)
XFS_INFO = """\
meta-data=/dev/vdb               isize=512    agcount=4, agsize=1572864 blks
         =                       sectsz=512   attr=2, projid32bit=1
         =                       crc=1        finobt=1, sparse=1, rmapbt=0
         =                       reflink=1    bigtime=1 inobtcount=1 nrext64=0
data     =                       bsize=4096   blocks=6291456, imaxpct=25
         =                       sunit=0      swidth=0 blks
naming   =version 2              bsize=4096   ascii-ci=0, ftype=1
log      =internal log           bsize=4096   blocks=16384, version=2
         =                       sectsz=512   sunit=0 blks, lazy-count=1
realtime =none                   extsz=4096   blocks=0, rtextents=0
"""


def freesp(blocks):
    return f"""\
   from      to extents  blocks    pct
      1       1       3       3   0.00
 524288 1048575       4 {blocks - 3}  99.99
total free extents 7
total free blocks {blocks}
average free extent size {blocks / 7:.1f}
"""


def statvfs(blocks, bfree, frsize=4096):
    return SimpleNamespace(f_blocks=blocks, f_bfree=bfree, f_frsize=frsize)


def filefrag(*files):
    """filefrag -v output; files are (path, block size, [(length, expected, flags)])."""
    out = ["Filesystem type is: 58465342"]
    for path, bs, extents in files:
        n = sum(e[0] for e in extents)
        out.append(f"File size of {path} is {n * bs} ({n} block{'s' if n != 1 else ''} of {bs} bytes)")
        out.append(" ext:     logical_offset:        physical_offset: length:   expected: flags:")
        lo = 0
        for i, (length, expected, flags) in enumerate(extents):
            exp = f"{expected:10d}:" if expected else " " * 11
            out.append(f"{i:4d}: {lo:10d}..{lo + length - 1:10d}: {1000 + lo:10d}..{1000 + lo + length - 1:10d}: "
                       f"{length:6d}: {exp} {flags}")
            lo += length
        out.append(f"{path}: {len(extents)} extent{'s' if len(extents) != 1 else ''} found")
    return "\n".join(out) + "\n"


class Xfs(unittest.TestCase):
    def test_geometry_reads_block_size_blocks_reflink_and_rmapbt(self):
        self.assertEqual(F.xfs_geometry(XFS_INFO), (4096, 6291456, "1", "0"))

    def test_geometry_takes_the_data_sections_blocks_not_the_logs(self):
        info = XFS_INFO.replace("blocks=6291456", "blocks=100")
        self.assertEqual(F.xfs_geometry(info)[1], 100)

    def test_geometry_refuses_output_without_reflink(self):
        with self.assertRaises(F.Unreadable):
            F.xfs_geometry(XFS_INFO.replace("reflink=1", "refl1nk=1"))

    def test_geometry_refuses_output_without_a_data_section(self):
        with self.assertRaises(F.Unreadable):
            F.xfs_geometry("\n".join(ln for ln in XFS_INFO.splitlines() if not ln.startswith("data")))

    def test_freesp_reads_the_total_free_blocks_line(self):
        self.assertEqual(F.freesp_free_blocks(freesp(6000000)), 6000000)

    def test_freesp_refuses_output_without_the_total(self):
        with self.assertRaises(F.Unreadable):
            F.freesp_free_blocks(freesp(6000000).replace("total free blocks", "free blocks"))

    def test_reading_is_allocated_blocks_by_the_btrees_and_by_statfs(self):
        r = F.xfs_reading(XFS_INFO, freesp(6000000), statvfs(6275072, 5990000))
        self.assertEqual(r, {"alloc": (6291456 - 6000000) * 4096, "df": (6275072 - 5990000) * 4096})

    def test_reading_refuses_more_free_blocks_than_the_filesystem_has(self):
        with self.assertRaises(F.Unreadable):
            F.xfs_reading(XFS_INFO, freesp(6291457), statvfs(1, 1))

    def test_filefrag_splits_extents_by_the_shared_flag_in_each_files_block_size(self):
        text = filefrag(("/m/fork/base/5/16384", 4096, [(10, None, "shared"), (3, None, ""), (2, 25, "last,shared,eof")]),
                        ("/m/fork/PG_VERSION", 1024, [(1, None, "last,eof")]),
                        ("/m/fork/empty", 4096, []))
        self.assertEqual(F.filefrag_bytes(text), {"shared": 12 * 4096, "exclusive": 3 * 4096 + 1024, "files": 3,
                                                  "extents": 4})

    def test_filefrag_refuses_an_extent_not_yet_on_disk(self):
        for flags in ("last,delalloc,eof", "unknown_loc,last", "inline,last"):
            with self.subTest(flags=flags), self.assertRaises(F.Unreadable):
                F.filefrag_bytes(filefrag(("/m/f", 4096, [(1, None, flags)])))

    def test_filefrag_refuses_an_extent_before_any_file_header(self):
        with self.assertRaises(F.Unreadable):
            F.filefrag_bytes("   0:        0..       1:      24..        25:      2:             last,eof\n")


class Zfs(unittest.TestCase):
    def test_versions_read_userland_and_module(self):
        self.assertEqual(F.zfs_versions("zfs-2.2.2-0ubuntu9.5\nzfs-kmod-2.2.2-0ubuntu9.4\n"),
                         ("2.2.2-0ubuntu9.5", "2.2.2-0ubuntu9.4"))

    def test_versions_refuse_output_without_a_module_line(self):
        with self.assertRaises(F.Unreadable):
            F.zfs_versions("zfs-2.2.2-0ubuntu9.5\nzfs-kmod-unknown\n")

    def test_upstream_is_the_openzfs_release(self):
        self.assertEqual(F.upstream("2.2.2-0ubuntu9.5"), "2.2.2")
        with self.assertRaises(F.Unreadable):
            F.upstream("unknown")

    def test_reading_splits_the_roots_used_into_the_datasets_and_the_pools_metadata(self):
        """alloc = ds + pool_meta + pool_other: ds the children's used, pool_meta what the root holds beyond them (the
        MOS), pool_other what the pool holds beyond the root."""
        listed = "mfff\t1150000000\nmfff/src\t1100000000\nmfff/fork\t40000000\n"
        self.assertEqual(F.zfs_reading("allocated\t1200000000\n", listed, "mfff"),
                         {"alloc": 1200000000, "zfsused": 1150000000, "ds": 1140000000, "pool_meta": 10000000,
                          "pool_other": 50000000})
        self.assertEqual(F.zfs_reading("allocated\t200000\n", "mfff\t100000\n", "mfff")["ds"], 0)   # no dataset yet

    def test_reading_refuses_a_missing_or_extra_or_non_numeric_property(self):
        for pool in ("", "allocated\t1\nfree\t2\n", "allocated\t-\n"):
            with self.subTest(pool=pool), self.assertRaises(F.Unreadable):
                F.zfs_reading(pool, "mfff\t1\n", "mfff")

    def test_reading_refuses_a_listing_it_would_miscount(self):
        """A snapshot or a grandchild is already in its parent's used, another pool's dataset is not this pool's, and
        a line twice or none for the root would count the wrong total."""
        for listed in ("", "mfff/src\t1\n", "mfff\t9\nmfff\t9\n", "mfff\t9\nmfff/src\t1\nmfff/src\t1\n",
                       "mfff\t9\nmfff/src@fork\t1\n", "mfff\t9\nmfff/src/a\t1\n", "mfff\t9\nmfffx/src\t1\n",
                       "mfff\t9\nmfff/src\t-\n", "mfff 9\n", "mfff\t9\t1\n"):
            with self.subTest(listed=listed), self.assertRaises(F.Unreadable):
                F.zfs_reading("allocated\t10\n", listed, "mfff")


def btrfs_df(data, meta, system=16384, profile="single", reserve=49152):
    """btrfs filesystem df -b of a filesystem with these used bytes (btrfs-progs 6.6's layout). The global reserve
    is in use, as while a transaction commits, so that a reading counting it again would differ."""
    return (f"Data, {profile}: total=1082130432, used={data}\n"
            f"System, {profile}: total=8388608, used={system}\n"
            f"Metadata, {profile}: total=268435456, used={meta}\n"
            f"GlobalReserve, single: total=5767168, used={reserve}\n")


def btrfs_du(*exclusive):
    """btrfs filesystem du -s --raw of paths with these exclusive bytes."""
    return "     Total   Exclusive  Set shared  Filename\n" + "".join(
        f"{e + 8192:>10} {e:>11} {8192:>11}  /mnt/ff-btrfs/fork/p{i}\n" for i, e in enumerate(exclusive))


class Btrfs(unittest.TestCase):
    def test_df_reads_each_chunk_types_profile_total_and_used(self):
        self.assertEqual(F.btrfs_df(btrfs_df(500000, 120000)),
                         {"Data": ("single", 1082130432, 500000), "System": ("single", 8388608, 16384),
                          "Metadata": ("single", 268435456, 120000), "GlobalReserve": ("single", 5767168, 49152)})

    def test_reading_is_data_used_and_metadata_plus_system_used(self):
        """database-fork's figure: GlobalReserve is a reservation inside the metadata chunks, not counted again."""
        self.assertEqual(F.btrfs_reading(btrfs_df(500000, 120000)),
                         {"alloc": 500000 + 120000 + 16384, "data": 500000, "meta": 120000 + 16384})

    def test_df_refuses_a_missing_chunk_type_or_one_with_two_profiles(self):
        good = btrfs_df(1, 2)
        for text in (good.replace("System", "Sys"), "", good + "Data, DUP: total=1, used=1\n"):
            with self.subTest(text=text), self.assertRaises(F.Unreadable):
                F.btrfs_df(text)

    def test_du_sums_the_exclusive_column(self):
        self.assertEqual(F.btrfs_du_exclusive(btrfs_du(4096, 0, 12288), ["a", "b", "c"]), 16384)

    def test_du_refuses_another_number_of_lines_a_missing_header_or_a_line_without_a_number(self):
        for text, paths in ((btrfs_du(4096), ["a", "b"]), (btrfs_du(4096).split("\n", 1)[1], ["a"]),
                            (btrfs_du(4096).replace(" 4096 ", " - "), ["a"])):
            with self.subTest(text=text), self.assertRaises(F.Unreadable):
                F.btrfs_du_exclusive(text, paths)


CONF = ("# role name GiB\nxfs mf-fork-filesystems-xfs 24\nwal mf-fork-filesystems-wal 16\nzfs mf-fork-filesystems-zfs 40\n"
        "btrfs mf-fork-filesystems-btrfs 32\n")
LSBLK = ("vda 21474836480 disk\nvdb 25769803776 disk\nvdc 17179869184 disk\nvdd 42949672960 disk\nvde 34359738368 disk\n"
         "sr0 1048576 rom\n")


class Disks(unittest.TestCase):
    def test_each_role_is_the_one_whole_disk_of_its_size(self):
        self.assertEqual(F.find_disks(LSBLK, F.read_conf(CONF)), {"xfs": "/dev/vdb", "wal": "/dev/vdc", "zfs": "/dev/vdd",
                                                           "btrfs": "/dev/vde"})

    def test_a_missing_or_doubled_disk_is_refused(self):
        for lsblk in (LSBLK.replace("vdc 17179869184", "vdc 17179869185"), LSBLK + "vde 42949672960 disk\n"):
            with self.subTest(lsblk=lsblk), self.assertRaises(F.Unreadable):
                F.find_disks(lsblk, F.read_conf(CONF))

    def test_a_partition_of_the_right_size_is_not_a_disk(self):
        with self.assertRaises(F.Unreadable):
            F.find_disks(LSBLK.replace("vdd 42949672960 disk", "vdd1 42949672960 part"), F.read_conf(CONF))

    def test_conf_needs_each_role_once(self):
        for text in (CONF.replace("wal ", "xfs "), CONF + "zfs other 8\n", CONF.replace(" 24", " 24GiB"),
                     "".join(ln + "\n" for ln in CONF.splitlines() if not ln.startswith("btrfs"))):
            with self.subTest(text=text), self.assertRaises(F.Unreadable):
                F.read_conf(text)


class Figures(unittest.TestCase):
    def test_deltas_are_later_less_earlier_per_quantity(self):
        self.assertEqual(F.deltas({"alloc": 10, "df": 4}, {"alloc": 15, "df": 3}), {"alloc": 5, "df": -1})

    def test_deltas_refuse_readings_of_different_quantities(self):
        with self.assertRaises(F.Unreadable):
            F.deltas({"alloc": 1}, {"alloc": 1, "df": 1})

    def test_crosscheck_bound_is_one_mib_plus_two_percent(self):
        self.assertEqual(F.crosscheck_bound(-100 * 1048576), 1048576 + 2 * 1048576)


if __name__ == "__main__":
    unittest.main(verbosity=1)
