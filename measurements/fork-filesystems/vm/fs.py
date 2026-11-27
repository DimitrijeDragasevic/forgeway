"""The filesystem side of the bench: how each filesystem is settled and read, and the accepted reading. Every command
and system call goes through an injectable function, so test_fs.py runs the logic offline. README.md "Figures"
defines what each reading counts."""
import os
import subprocess
import time

import figures as F

READ_TRIES, READ_PAUSE_S = 5, 5          # database-fork's: tries of one reading, and the pause before each further try
FREEING_LIMIT_S, FREEING_POLL_S = 120, 0.5
ZPOOL_SYNCS = 3                          # a block freed in a txg is reusable two txgs later (ZFS's deferred frees)
FILEFRAG_BATCH = 200


class Unsettled(Exception):
    """A filesystem that did not reach a state to read; the message says which and why."""


def sh_default(args):
    return subprocess.run(["sudo", "-n", *args], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False)


def must(sh, args):
    r = sh(args)
    if r.returncode != 0:
        last = (r.stderr.strip().splitlines() or ["no error output"])[-1]
        raise Unsettled(f"{' '.join(args[:3])} failed (exit {r.returncode}): {last}")
    return r.stdout


class Xfs:
    """An XFS filesystem. Its reading: alloc (the free-space btrees' count, the headline) and df (statfs, the
    cross-check). Settling writes back every dirty page (sync), then drops the speculative preallocations past
    the end of files and the CoW fork reservations, which hold blocks no file's data uses (prealloc -s, which also
    flushes the background inode garbage collection and waits for it, so deferred inode frees are done), and syncs
    again."""
    kind = "xfs"

    def __init__(self, mnt, sh=sh_default, statvfs=os.statvfs, sync=os.sync):
        self.mnt, self.sh, self.statvfs, self.sync = mnt, sh, statvfs, sync
        self._info = None

    def info(self):
        if self._info is None:        # the geometry does not change while the filesystem is mounted
            self._info = must(self.sh, ["xfs_info", self.mnt])
        return self._info

    def read(self):
        try:
            return F.xfs_reading(self.info(), must(self.sh, ["xfs_spaceman", "-c", "freesp -s", self.mnt]),
                                 self.statvfs(self.mnt))
        except F.Unreadable as e:
            raise Unsettled(f"{self.mnt}: {e}")

    def settle(self):
        """Returns the bytes freed while prealloc -s ran: the dropped preallocations, and any deferred inode frees it
        waited for."""
        self.sync()
        before = self.read()["alloc"]
        must(self.sh, ["xfs_spaceman", "-c", "prealloc -s", self.mnt])
        self.sync()
        return before - self.read()["alloc"]

    def exclusive(self, paths, run=None):
        """Bytes of the regular files in paths, and under the directories in paths, in extents no other file shares
        (filefrag -v, the FIEMAP shared flag). Symbolic links are not followed."""
        run = run or (lambda a: subprocess.run(a, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False))
        files = []
        for p in paths:
            if os.path.islink(p):
                continue
            if os.path.isfile(p):
                files.append(p)
                continue
            for d, _, names in os.walk(p):
                files += [os.path.join(d, n) for n in names if not os.path.islink(os.path.join(d, n))]
        total = {"shared": 0, "exclusive": 0, "files": 0, "extents": 0}
        for i in range(0, len(files), FILEFRAG_BATCH):
            r = run(["filefrag", "-v", *files[i:i + FILEFRAG_BATCH]])
            if r.returncode != 0:
                raise Unsettled(f"filefrag failed (exit {r.returncode}): {(r.stderr.strip().splitlines() or [''])[-1]}")
            try:
                part = F.filefrag_bytes(r.stdout)
            except F.Unreadable as e:
                raise Unsettled(str(e))
            for k in total:
                total[k] += part[k]
        if total["files"] != len(files):
            raise Unsettled(f"filefrag reported {total['files']} files of {len(files)}")
        return total


class Zfs:
    """The ZFS pool. Its reading (figures.zfs_reading): alloc (the pool's allocated, the headline), zfsused (the root
    dataset's used), split into ds (the datasets below the root) and pool_meta (the pool's own metadata, charged to
    the root), and pool_other (alloc less zfsused). Settling makes the pool commit ZPOOL_SYNCS transaction groups, so
    that blocks freed before it (deferred by two groups) are free, then waits until a destroyed dataset's background
    free (the pool's freeing) is done."""
    kind = "zfs"

    def __init__(self, pool, sh=sh_default, sleep=time.sleep, clock=time.monotonic):
        self.pool, self.sh, self.sleep, self.clock = pool, sh, sleep, clock

    def read(self):
        try:
            return F.zfs_reading(must(self.sh, ["zpool", "get", "-Hp", "-o", "property,value", "allocated", self.pool]),
                                 must(self.sh, ["zfs", "list", "-Hp", "-o", "name,used", "-d", "1", "-t", "filesystem",
                                                self.pool]),
                                 self.pool)
        except F.Unreadable as e:
            raise Unsettled(f"pool {self.pool}: {e}")

    def freeing(self):
        try:
            return F.int_values(must(self.sh, ["zpool", "get", "-Hp", "-o", "property,value", "freeing", self.pool]),
                                ["freeing"])["freeing"]
        except F.Unreadable as e:
            raise Unsettled(f"pool {self.pool}: {e}")

    def settle(self):
        """Returns 0: a ZFS settle frees nothing a file holds."""
        t0 = self.clock()
        while True:
            for _ in range(ZPOOL_SYNCS):
                must(self.sh, ["zpool", "sync", self.pool])
            left = self.freeing()
            if left == 0:
                return 0
            if self.clock() - t0 > FREEING_LIMIT_S:
                raise Unsettled(f"pool {self.pool} still had {left} bytes to free after {FREEING_LIMIT_S} s")
            self.sleep(FREEING_POLL_S)

    def props(self, name, names):
        try:
            return F.int_values(must(self.sh, ["zfs", "get", "-Hp", "-o", "property,value", ",".join(names), name]), names)
        except F.Unreadable as e:
            raise Unsettled(f"{name}: {e}")


class Btrfs:
    """A Btrfs filesystem, read as database-fork read it. Its reading: alloc (the headline), the used bytes of the
    data chunks (data) plus those of the metadata and system chunks (meta), from btrfs filesystem df. Settling
    writes back every dirty page and commits the transaction (sync, btrfs filesystem sync), waits until deleted
    subvolumes are cleaned up (btrfs subvolume sync), and does both again."""
    kind = "btrfs"

    def __init__(self, mnt, sh=sh_default, sync=os.sync):
        self.mnt, self.sh, self.sync = mnt, sh, sync

    def read(self):
        try:
            return F.btrfs_reading(must(self.sh, ["btrfs", "filesystem", "df", "-b", self.mnt]))
        except F.Unreadable as e:
            raise Unsettled(f"{self.mnt}: {e}")

    def fs_sync(self):
        self.sync()
        must(self.sh, ["btrfs", "filesystem", "sync", self.mnt])

    def settle(self):
        """Returns 0: a Btrfs settle frees nothing a file holds."""
        self.fs_sync()
        must(self.sh, ["btrfs", "subvolume", "sync", self.mnt])
        self.fs_sync()
        return 0

    def exclusive(self, paths):
        """Bytes in paths no other file or subvolume shares (btrfs filesystem du, its Exclusive column). Symbolic
        links are left out."""
        paths = [p for p in paths if not os.path.islink(p)]
        if not paths:
            raise Unsettled("btrfs filesystem du: no paths to read")
        try:
            return {"exclusive": F.btrfs_du_exclusive(
                must(self.sh, ["btrfs", "filesystem", "du", "-s", "--raw", *paths]), paths)}
        except F.Unreadable as e:
            raise Unsettled(str(e))


def stable_reading(data, wal, before_try, tries=READ_TRIES, pause=READ_PAUSE_S, sleep=time.sleep, log=print):
    """One accepted reading of the measured filesystem (data) and the WAL filesystem (wal): each try calls
    before_try(i) (the maintenance check and the wait for removed files still open), settles both, reads both,
    settles both again and reads again; it is accepted when the two reads are equal. Otherwise it is taken again
    after `pause`, up to `tries` tries, and then the run stops. Returns (the reading, the bytes the first settle of the
    accepted try freed on data). The WAL filesystem's quantities are named walfs_*."""
    seen = []
    for i in range(1, tries + 1):
        before_try(i)
        freed = data.settle()
        wal.settle()
        a = {**data.read(), **{f"walfs_{k}": v for k, v in wal.read().items()}}
        data.settle()
        wal.settle()
        b = {**data.read(), **{f"walfs_{k}": v for k, v in wal.read().items()}}
        if a == b:
            if i > 1:
                log(f"disk reading: accepted at try {i} of {tries}; earlier tries: {'; '.join(seen)}")
            return a, freed
        seen.append("moved: " + ", ".join(f"{k} {b[k] - a[k]:+d}" for k in a if a[k] != b[k]))
        log(f"disk reading: try {i} of {tries} was not accepted ({seen[-1]}); "
            + (f"taking it again in {pause} s" if i < tries else "no tries left"))
        if i < tries:
            sleep(pause)
    raise Unsettled(f"no try of a disk reading was accepted, each of {tries} tries {pause} s apart: {'; '.join(seen)}")
