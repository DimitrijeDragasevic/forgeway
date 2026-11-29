#!/usr/bin/env python3
"""Bytes of the data disk that closing the given removed-but-open files would free: sudo python3 heldwal.py
/proc/PID/fd/N... Prints four integers: the bytes, the number of extents they are, the number of extents of the
files (each file's file extent items, shared ones included: closing a file frees its items for every extent, whether
or not the extent itself is freed), and the number of files (several fds of one file count once). common.py's
alloc_reading counts with it the removed WAL segments a process still holds open, as WAL, after the reading's sync (an
extent not yet committed is not found), and bounds their metadata with the last three.

An extent counts when every reference to it belongs to one of the given files: closing them frees it then, whole
(its on-disk size, as compsize counts it) and once however many of the files, or fds of one file, reference it. An
extent that another file still references (a snapshot's copy of the segment, a reflink) stays allocated after the
close and is already counted through that file, so it does not count.

It counts only removed files: each fd it opens must have no link left and its /proc link must end in " (deleted)",
so an fd number its holder reused for another file in between (the background writer opening its next segment) fails
the count instead of counting a live file. Every extent of a given file must have a reference to that file among its
references; one without (a reference the backref walk did not find) fails the count too.

Read-only: it opens each fd path read-only and uses three btrfs ioctls that read the trees (tree search, inode
lookup, logical-to-inode resolution, which needs root). On any error it prints one line naming the error, harness
text only, and exits 1; the caller takes the reading again and never counts the files as 0."""
import ctypes
import errno
import fcntl
import os
import struct
import sys

TREE_SEARCH, INO_LOOKUP, LOGICAL_INO_V2 = 0xD0009411, 0xD0009412, 0xC038943B
EXTENT_DATA = 108
REG, PREALLOC = 1, 2
REFS_BUF = 65536
IGNORE_OFFSET = 1


class Failed(Exception):
    pass


def root_of(fd):
    """The id of the subvolume (tree) the open file is in."""
    a = bytearray(struct.pack("=QQ", 0, 256) + b"\0" * 4080)
    fcntl.ioctl(fd, INO_LOOKUP, a)
    return struct.unpack_from("=Q", a)[0]


def extents(fd, ino):
    """[disk_bytenr, disk_num_bytes] of the regular and preallocated extents of inode ino in fd's subvolume."""
    out, off = [], 0
    while True:
        key = struct.pack("=QQQQQQQIIII4Q", 0, ino, ino, off, 2**64 - 1, 0, 2**64 - 1, EXTENT_DATA, EXTENT_DATA,
                          4096, 0, 0, 0, 0, 0)
        a = bytearray(key + b"\0" * (4096 - len(key)))
        fcntl.ioctl(fd, TREE_SEARCH, a)
        n = struct.unpack_from("=I", a, 64)[0]
        if n == 0:
            return out
        p, last = 104, None
        for _ in range(n):
            _, objid, offset, typ, ln = struct.unpack_from("=QQQII", a, p)
            p += 32
            if typ == EXTENT_DATA and objid == ino and a[p + 20] in (REG, PREALLOC):
                bytenr, dnb = struct.unpack_from("=QQ", a, p + 21)
                if bytenr:          # 0: a hole
                    out.append((bytenr, dnb))
            p += ln
            last = offset
        if last is None or last == 2**64 - 1:
            return out
        off = last + 1


def refs(fd, bytenr):
    """{(root, inode)} of every reference to the extent at bytenr."""
    buf = ctypes.create_string_buffer(REFS_BUF)
    a = bytearray(struct.pack("=QQ3QQQ", bytenr, REFS_BUF, 0, 0, 0, IGNORE_OFFSET, ctypes.addressof(buf)))
    fcntl.ioctl(fd, LOGICAL_INO_V2, a)
    _, missing, cnt, missed = struct.unpack_from("=IIII", buf.raw)
    if missed or missing:
        raise Failed(f"the references of one extent did not fit in {REFS_BUF} bytes")
    v = struct.unpack_from(f"={cnt}Q", buf.raw, 16)
    return {(v[i + 2], v[i]) for i in range(0, cnt, 3)}


def fd_target(fd):
    """What this process's fd names, as /proc shows it ("PATH (deleted)" once the file is removed)."""
    return os.readlink(f"/proc/self/fd/{fd}")


def freed_bytes(fd_paths):
    fds, held = [], set()
    try:
        for path in fd_paths:
            fd = os.open(path, os.O_RDONLY)
            fds.append(fd)
            if os.fstat(fd).st_nlink != 0 or not fd_target(fd).endswith(" (deleted)"):
                raise Failed("a given fd no longer names a removed file")
            held.add((root_of(fd), os.fstat(fd).st_ino))
        freed, counted, items, files, seen = 0, 0, 0, set(), set()
        for fd in fds:
            own = (root_of(fd), os.fstat(fd).st_ino)
            first = own not in files
            files.add(own)
            for bytenr, dnb in extents(fd, own[1]):
                if first:
                    items += 1
                if bytenr in seen:
                    continue
                seen.add(bytenr)
                r = refs(fd, bytenr)
                if own not in r:
                    raise Failed("an extent of a held file has no reference to that file")
                if r <= held:
                    freed += dnb
                    counted += 1
        return freed, counted, items, len(files)
    finally:
        for fd in fds:
            os.close(fd)


def main():
    try:
        print(*freed_bytes(sys.argv[1:]))
    except OSError as e:
        print(errno.errorcode.get(e.errno, f"errno {e.errno}"), file=sys.stderr)
        sys.exit(1)
    except Failed as e:
        print(str(e), file=sys.stderr)
        sys.exit(1)


if __name__ == "__main__":
    main()
