"""Makes the measured filesystems on the VM's data disks and checks that they are what the measurement needs. Runs
inside the VM as root (vm/provision.sh), at every run, so each run starts from new filesystems:

  XFS   /mnt/ff-xfs  the XFS configuration's clusters: mkfs.xfs -m reflink=1,rmapbt=0 -b size=4096, mounted noatime
  XFS   /mnt/ff-wal  every cluster's WAL (pg_wal is a symlink to it), made and mounted the same way
  ZFS   /mnt/ff-zfs  pool mfff: ashift=12, compression=off, atime=off, no cache file; the ZFS configurations' clusters
  Btrfs /mnt/ff-btrfs  mkfs.btrfs -m single -d single, mounted noatime,max_inline=0, no compression (database-fork's);
                     the Btrfs configurations' clusters

Any check that fails refuses the run: it prints "refusing the run: ..." and exits 1, and run.sh exits 10. No
filesystem is ever left out. bench.py runs verify() again at its start and writes what it returns to settings.txt.

usage: filesystems.py --conf vm/disks.conf --owner UID:GID     (as root)
Standard library only; every command goes through an injectable run(), so test_filesystems.py runs it offline."""
import argparse
import os
import shutil
import subprocess
import sys

# Run with python3 -I (no PYTHONPATH, no user site, no script directory on the path): the slice's own modules are
# found here only.
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import figures as F  # noqa: E402

POOL = "mfff"
XFS_MNT, WAL_MNT, ZFS_MNT, BTRFS_MNT = "/mnt/ff-xfs", "/mnt/ff-wal", "/mnt/ff-zfs", "/mnt/ff-btrfs"
XFS_MOUNTS = {"xfs": XFS_MNT, "wal": WAL_MNT}
BLOCK = 4096
ARC_MAX = 1073741824
ARC_PARAM = "/sys/module/zfs/parameters/zfs_arc_max"
TOOLS = ("mkfs.xfs", "xfs_info", "xfs_spaceman", "filefrag", "findmnt", "lsblk", "wipefs", "mountpoint",
         "modprobe", "zfs", "zpool", "mkfs.btrfs", "btrfs")
# The ZFS properties settings.txt records, beyond the three that are checked.
ZFS_RECORDED = ("recordsize", "compression", "atime", "sync", "logbias", "primarycache", "copies",
                "redundant_metadata", "dedup", "checksum", "xattr")
BTRFS_MOUNT_OPTS = "noatime,max_inline=0"
ZFS_PARAMS = ("zfs_arc_max", "zfs_bclone_enabled", "zfs_txg_timeout")


class Refuse(Exception):
    """The run cannot measure what it is meant to; the message says why."""


def default_run(args):
    return subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False)


def default_read(path):
    with open(path) as f:
        return f.read()


def must(run, args, what):
    """Run a command that has to succeed; its output, or a refusal with its last error line."""
    r = run(args)
    if r.returncode != 0:
        last = (r.stderr.strip().splitlines() or ["no error output"])[-1]
        raise Refuse(f"{what} failed (exit {r.returncode}): {last}")
    return r.stdout


def zfs_ready(run):
    """The ZFS module loads, and the userland and the module are the same OpenZFS release. Returns both versions."""
    must(run, ["modprobe", "zfs"], "modprobe zfs (the kernel's ZFS module)")
    try:
        user, kmod = F.zfs_versions(must(run, ["zfs", "version"], "zfs version"))
        if F.upstream(user) != F.upstream(kmod):
            raise Refuse(f"the ZFS userland is {user} but the kernel module {kmod}: not the same OpenZFS release")
    except F.Unreadable as e:
        raise Refuse(str(e))
    return user, kmod


def mount_options(run, mnt, fstype, label):
    """The options of the filesystem mounted at mnt, which must be of fstype and mounted noatime."""
    fstype_opts = must(run, ["findmnt", "-n", "-o", "FSTYPE,OPTIONS", mnt], f"findmnt {mnt}").split()
    if len(fstype_opts) != 2 or fstype_opts[0] != fstype:
        raise Refuse(f"{mnt} is not a mounted {label} filesystem ({' '.join(fstype_opts) or 'not mounted'})")
    if "noatime" not in fstype_opts[1].split(","):
        raise Refuse(f"{mnt} is mounted without noatime ({fstype_opts[1]})")
    return fstype_opts[1]


def xfs_checked(run, mnt):
    """The XFS filesystem at mnt is mounted noatime, has reflink=1, rmapbt=0 and 4 KiB blocks, and xfs_spaceman can
    read its free space and drop its preallocations. Returns its settings lines."""
    opts = mount_options(run, mnt, "xfs", "XFS")
    info = must(run, ["xfs_info", mnt], f"xfs_info {mnt}")
    try:
        bsize, blocks, reflink, rmapbt = F.xfs_geometry(info)
        F.freesp_free_blocks(must(run, ["xfs_spaceman", "-c", "freesp -s", mnt], f"xfs_spaceman freesp {mnt}"))
    except F.Unreadable as e:
        raise Refuse(f"{mnt}: {e}")
    if reflink != "1":
        raise Refuse(f"{mnt}: xfs_info shows reflink={reflink}, not reflink=1")
    if rmapbt != "0":
        raise Refuse(f"{mnt}: xfs_info shows rmapbt={rmapbt}, not rmapbt=0")
    if bsize != BLOCK:
        raise Refuse(f"{mnt}: xfs_info shows bsize={bsize}, not {BLOCK}")
    must(run, ["xfs_spaceman", "-c", "prealloc -s", mnt], f"xfs_spaceman prealloc {mnt}")
    return [f"{mnt}: xfs, mount options {opts}, bsize={bsize} blocks={blocks} reflink={reflink} rmapbt={rmapbt}"]


def btrfs_checked(run, mnt=BTRFS_MNT):
    """The Btrfs filesystem at mnt is mounted noatime and max_inline=0 without compression, and its data, metadata and
    system chunks are all single, one copy each (database-fork's mkfs.btrfs -m single -d single). Returns its settings
    lines."""
    opts = mount_options(run, mnt, "btrfs", "Btrfs")
    if "max_inline=0" not in opts.split(","):
        raise Refuse(f"{mnt} is mounted without max_inline=0 ({opts})")
    comp = [o for o in opts.split(",") if o.startswith("compress")]
    if comp:
        raise Refuse(f"{mnt} is mounted with {','.join(comp)}; the figures are of uncompressed data")
    try:
        df = F.btrfs_df(must(run, ["btrfs", "filesystem", "df", "-b", mnt], f"btrfs filesystem df {mnt}"))
    except F.Unreadable as e:
        raise Refuse(f"{mnt}: {e}")
    profiles = {k: df[k][0] for k in F.BTRFS_CHUNKS}
    off = [f"{k} is {p}" for k, p in profiles.items() if p != "single"]
    if off:
        raise Refuse(f"{mnt}: {', '.join(off)}, not single")
    return [f"{mnt}: btrfs, mount options {opts}, " + " ".join(f"{k.lower()}={p}" for k, p in profiles.items())]


def zfs_checked(run, read):
    """Pool mfff is online with ashift=12, mounted at /mnt/ff-zfs, compression and atime off on its root dataset,
    and the ARC limited to ARC_MAX. Returns its settings lines."""
    try:
        pool = F.tab_values(must(run, ["zpool", "get", "-Hp", "-o", "property,value", "health,ashift,cachefile", POOL],
                                 f"zpool get {POOL}"), ["health", "ashift", "cachefile"])
        root = F.tab_values(must(run, ["zfs", "get", "-Hp", "-o", "property,value", "mountpoint,mounted," + ",".join(ZFS_RECORDED), POOL],
                                 f"zfs get {POOL}"), ["mountpoint", "mounted", *ZFS_RECORDED])
    except F.Unreadable as e:
        raise Refuse(f"pool {POOL}: {e}")
    want = {"health": ("ONLINE", pool), "ashift": ("12", pool), "mountpoint": (ZFS_MNT, root), "mounted": ("yes", root),
            "compression": ("off", root), "atime": ("off", root)}
    for k, (v, got) in want.items():
        if got[k] != v:
            raise Refuse(f"pool {POOL}: {k} is {got[k]}, not {v}")
    params = {}
    for p in ZFS_PARAMS:
        try:
            params[p] = read(f"/sys/module/zfs/parameters/{p}").strip()
        except OSError:
            params[p] = "absent"
    if params["zfs_arc_max"] != str(ARC_MAX):
        raise Refuse(f"zfs_arc_max is {params['zfs_arc_max']}, not {ARC_MAX}")
    return [f"pool {POOL}: " + " ".join(f"{k}={v}" for k, v in pool.items()),
            f"dataset {POOL}: " + " ".join(f"{k}={v}" for k, v in root.items()),
            "zfs module parameters: " + " ".join(f"{k}={v}" for k, v in params.items())]


def verify(run=default_run, read=default_read):
    """The checks alone, on filesystems made before: settings lines, or Refuse."""
    lines = []
    for mnt in XFS_MOUNTS.values():
        lines += xfs_checked(run, mnt)
    return lines + btrfs_checked(run) + zfs_checked(run, read)


def prepare(conf_text, owner, run=default_run, read=default_read, which=shutil.which):
    """Check the tools and ZFS, find the four data disks, make the filesystems anew, check them. Returns the
    settings lines."""
    missing = [t for t in TOOLS if not which(t)]
    if missing:
        raise Refuse(f"missing commands: {' '.join(missing)} (packages xfsprogs, e2fsprogs, zfsutils-linux, btrfs-progs)")
    user, kmod = zfs_ready(run)
    try:
        conf = F.read_conf(conf_text)
        disks = F.find_disks(must(run, ["lsblk", "-b", "-dn", "-o", "NAME,SIZE,TYPE"], "lsblk"), conf)
    except F.Unreadable as e:
        raise Refuse(str(e))
    # what an earlier run left: the pool (destroyed, its disk is made again below) and the XFS and Btrfs mounts
    if POOL in must(run, ["zpool", "list", "-H", "-o", "name"], "zpool list").split():
        must(run, ["zpool", "destroy", "-f", POOL], f"zpool destroy {POOL}")
    for mnt in (*XFS_MOUNTS.values(), BTRFS_MNT):
        if run(["mountpoint", "-q", mnt]).returncode == 0:
            must(run, ["umount", mnt], f"umount {mnt}")
    for role, dev in disks.items():
        held = [m for m in must(run, ["lsblk", "-n", "-o", "MOUNTPOINTS", dev], f"lsblk {dev}").split() if m]
        if held:
            raise Refuse(f"the {role} disk {dev} is mounted at {' '.join(held)}; it must be the measurement's own")
        must(run, ["wipefs", "-a", "-q", dev], f"wipefs {dev}")
    for role, mnt in XFS_MOUNTS.items():
        must(run, ["mkfs.xfs", "-f", "-q", "-m", "reflink=1,rmapbt=0", "-b", f"size={BLOCK}", disks[role]],
             f"mkfs.xfs on the {role} disk")
        must(run, ["mkdir", "-p", mnt], f"mkdir {mnt}")
        must(run, ["mount", "-o", "noatime", disks[role], mnt], f"mount {mnt}")
    must(run, ["mkfs.btrfs", "-q", "-f", "-L", "mfbtrfs", "-m", "single", "-d", "single", disks["btrfs"]],
         "mkfs.btrfs on the btrfs disk")
    must(run, ["mkdir", "-p", BTRFS_MNT], f"mkdir {BTRFS_MNT}")
    must(run, ["mount", "-o", BTRFS_MOUNT_OPTS, disks["btrfs"], BTRFS_MNT], f"mount {BTRFS_MNT}")
    must(run, ["zpool", "create", "-f", "-o", "ashift=12", "-o", "cachefile=none", "-O", "compression=off",
               "-O", "atime=off", "-O", f"mountpoint={ZFS_MNT}", POOL, disks["zfs"]], f"zpool create {POOL}")
    must(run, ["sh", "-c", f"echo {ARC_MAX} > {ARC_PARAM}"], "setting zfs_arc_max")
    lines = [f"zfs userland {user}, kernel module {kmod}",
             "data disks: " + ", ".join(f"{r} {d}" for r, d in disks.items())]
    lines += verify(run, read)
    for mnt in (*XFS_MOUNTS.values(), ZFS_MNT, BTRFS_MNT):
        must(run, ["chown", owner, mnt], f"chown {mnt}")
    return lines


def main(argv=None, run=default_run, read=default_read, which=shutil.which):
    ap = argparse.ArgumentParser()
    ap.add_argument("--conf", required=True)
    ap.add_argument("--owner", required=True, help="UID:GID the mount points are given to")
    a = ap.parse_args(argv)
    try:
        with open(a.conf) as f:
            lines = prepare(f.read(), a.owner, run, read, which)
    except Refuse as e:
        print(f"refusing the run: {e}", file=sys.stderr)
        return 1
    print("\n".join(lines))
    return 0


if __name__ == "__main__":
    if os.geteuid() != 0:
        print("refusing the run: filesystems.py runs as root (sudo)", file=sys.stderr)
        sys.exit(1)
    sys.exit(main())
