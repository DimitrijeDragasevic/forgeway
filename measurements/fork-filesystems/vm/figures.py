"""The parsers of what the filesystem tools print, and the figures made from them. Pure standard library, so that
test_figures.py runs them on the host against canned output. README.md "Figures" defines each figure."""
import re
import statistics


class Unreadable(Exception):
    """A tool's output that does not have the shape the parser needs: never read as 0."""


# ---------------------------------------------------------------- XFS
def xfs_info(text):
    """xfs_info's output as {section: {key: value}} (meta-data, data, naming, log, realtime); a line that starts
    with '=' continues the section above it. Values are kept as text."""
    out, section = {}, None
    for line in text.splitlines():
        if not line.strip():
            continue
        head, eq, rest = line.partition("=")
        if not eq:
            continue
        if head.strip():
            section = head.strip()
        if section is None:
            raise Unreadable("xfs_info: a continuation line before any section")
        for k, v in re.findall(r"([a-z][a-z0-9_-]*)=([^\s,]+)", rest):
            out.setdefault(section, {})[k] = v
    for need in ("meta-data", "data"):
        if need not in out:
            raise Unreadable(f"xfs_info: no {need} section")
    return out


def xfs_geometry(text):
    """(block size, data blocks, reflink, rmapbt) of an XFS filesystem, from xfs_info."""
    info = xfs_info(text)
    try:
        return (int(info["data"]["bsize"]), int(info["data"]["blocks"]), info["meta-data"]["reflink"],
                info["meta-data"].get("rmapbt", "0"))
    except (KeyError, ValueError) as e:
        raise Unreadable(f"xfs_info: no {e} in its data or meta-data section")


def freesp_free_blocks(text):
    """The free blocks xfs_spaceman's `freesp -s` counts: every block in the free-space btrees, the blocks statfs
    holds back for the per-AG metadata reservations included."""
    m = re.findall(r"^total free blocks (\d+)$", text, re.M)
    if len(m) != 1:
        raise Unreadable("freesp -s: no single 'total free blocks' line")
    return int(m[0])


def xfs_reading(info_text, freesp_text, statvfs):
    """One reading of an XFS filesystem: alloc, the data blocks not free by its free-space btrees; df, what statfs
    counts as used (its total less its free blocks). Bytes."""
    bsize, blocks, _, _ = xfs_geometry(info_text)
    free = freesp_free_blocks(freesp_text)
    if free > blocks:
        raise Unreadable(f"freesp -s counts {free} free blocks of {blocks}")
    return {"alloc": (blocks - free) * bsize, "df": (statvfs.f_blocks - statvfs.f_bfree) * statvfs.f_frsize}


def filefrag_bytes(text):
    """filefrag -v over a set of files: {'shared', 'exclusive'} bytes of their extents, by the extents' shared
    flag; each extent's length is in the block size its file's header names. An extent not yet allocated
    (delalloc, unknown_loc) or held inline is refused: the reading was taken before the data reached the disk, or
    the filesystem is not the one assumed."""
    shared = excl = 0
    bs = None
    files = extents = 0
    for line in text.splitlines():
        m = re.match(r"^File size of .* is \d+ \(\d+ blocks? of (\d+) bytes\)", line)
        if m:
            bs, files = int(m.group(1)), files + 1
            continue
        f = line.split(":")
        if len(f) < 5 or not f[0].strip().isdigit():
            continue
        if bs is None:
            raise Unreadable("filefrag -v: an extent before any file header")
        try:
            length = int(f[3])
        except ValueError:
            raise Unreadable(f"filefrag -v: unreadable extent line {line.strip()!r}")
        flags = set(f[-1].strip().split(","))
        if flags & {"delalloc", "unknown_loc", "inline", "data_inline"}:
            raise Unreadable(f"filefrag -v: an extent with flags {','.join(sorted(flags))}, not on disk as a block extent")
        extents += 1
        if "shared" in flags:
            shared += length * bs
        else:
            excl += length * bs
    return {"shared": shared, "exclusive": excl, "files": files, "extents": extents}


# ---------------------------------------------------------------- ZFS
def zfs_versions(text):
    """`zfs version`: (userland, kernel module) version strings, e.g. ('2.2.2-0ubuntu9.5', '2.2.2-0ubuntu9.4')."""
    user = re.findall(r"^zfs-(\d[^\s]*)$", text, re.M)
    kmod = re.findall(r"^zfs-kmod-(\d[^\s]*)$", text, re.M)
    if len(user) != 1 or len(kmod) != 1:
        raise Unreadable("zfs version: not one zfs- and one zfs-kmod- line (is the module loaded?)")
    return user[0], kmod[0]


def upstream(version):
    """The OpenZFS release a packaged version is built from: '2.2.2-0ubuntu9.5' -> '2.2.2'."""
    m = re.match(r"^(\d+\.\d+\.\d+)", version)
    if not m:
        raise Unreadable(f"version {version!r} does not start with an OpenZFS release")
    return m.group(1)


def tab_values(text, names):
    """`zfs get -Hp -o property,value a,b` or `zpool get -Hp -o property,value ...`: {property: value} for exactly the
    properties asked for."""
    out = {}
    for line in text.splitlines():
        if line.strip():
            k, _, v = line.partition("\t")
            out[k] = v
    if set(out) != set(names):
        raise Unreadable(f"expected properties {','.join(names)}, got {','.join(sorted(out)) or 'none'}")
    return out


def int_values(text, names):
    v = tab_values(text, names)
    try:
        return {k: int(x) for k, x in v.items()}
    except ValueError:
        raise Unreadable(f"a property of {','.join(names)} is not a number: {v}")


def zfs_reading(pool_text, list_text, pool):
    """One reading of the pool, in bytes, from `zpool get -Hp -o property,value allocated <pool>` and
    `zfs list -Hp -o name,used -d 1 -t filesystem <pool>`:
      alloc       the pool's allocated space: every block the pool holds (the headline)
      zfsused     the root dataset's used. ZFS charges its own metadata (the MOS: space maps, the dataset directory)
                  to the root as hidden children, so this holds that metadata as well as the datasets
      ds          the sum of the used of the datasets one level below the root (the source, the clone), each with
                  its snapshots
      pool_meta   zfsused - ds: the pool's own metadata and the root's own empty filesystem
      pool_other  alloc - zfsused: allocated blocks charged to no dataset (ZIL blocks, the likely part)
    alloc = ds + pool_meta + pool_other."""
    alloc = int_values(pool_text, ["allocated"])["allocated"]
    used, children = None, {}
    for line in list_text.splitlines():
        if not line.strip():
            continue
        f = line.split("\t")
        if len(f) != 2 or not f[1].isdigit():
            raise Unreadable(f"zfs list: unreadable line {line.strip()!r}")
        name, v = f[0], int(f[1])
        if name == pool and used is None:
            used = v
        elif name.startswith(pool + "/") and "/" not in name[len(pool) + 1:] and "@" not in name \
                and name not in children:
            children[name] = v
        else:
            raise Unreadable(f"zfs list: {name!r} is not {pool} or a dataset one level below it, once")
    if used is None:
        raise Unreadable(f"zfs list: no line for {pool}")
    ds = sum(children.values())
    return {"alloc": alloc, "zfsused": used, "ds": ds, "pool_meta": used - ds, "pool_other": alloc - used}


# ---------------------------------------------------------------- Btrfs
BTRFS_CHUNKS = ("Data", "Metadata", "System")


def btrfs_df(text):
    """`btrfs filesystem df -b`: {chunk type: (profile, total, used)}, bytes, for each line of the form
    'Data, single: total=N, used=N'. Data, Metadata and System must each be there once; GlobalReserve, a reservation
    held inside the metadata chunks, is kept and never counted."""
    out = {}
    for line in text.splitlines():
        m = re.match(r"^\s*([A-Za-z+]+), (\w+): total=(\d+), used=(\d+)\s*$", line)
        if not m:
            continue
        if m.group(1) in out:
            raise Unreadable(f"btrfs filesystem df: two {m.group(1)} lines (more than one profile)")
        out[m.group(1)] = (m.group(2), int(m.group(3)), int(m.group(4)))
    for need in BTRFS_CHUNKS:
        if need not in out:
            raise Unreadable(f"btrfs filesystem df: no {need} line (output {text.strip()[:80]!r})")
    return out


def btrfs_reading(df_text):
    """One reading of a Btrfs filesystem, as database-fork took it: data, the data chunks' used bytes; meta, the
    metadata and system chunks' used bytes; alloc, their sum, the headline. Bytes."""
    df = btrfs_df(df_text)
    data, meta = df["Data"][2], df["Metadata"][2] + df["System"][2]
    return {"alloc": data + meta, "data": data, "meta": meta}


def btrfs_du_exclusive(text, paths):
    """`btrfs filesystem du -s --raw P1 .. Pn`: the sum of the Exclusive column, one line per path after the header,
    as database-fork summed it. Output with another number of lines, or a line without a number there, is refused."""
    lines = [ln for ln in text.splitlines() if ln.strip()]
    if not lines or lines[0].split()[:2] != ["Total", "Exclusive"]:
        raise Unreadable("btrfs filesystem du: no 'Total Exclusive' header")
    if len(lines) - 1 != len(paths):
        raise Unreadable(f"btrfs filesystem du: {len(lines) - 1} lines for {len(paths)} paths")
    total = 0
    for ln in lines[1:]:
        f = ln.split()
        if len(f) < 4 or not f[1].isdigit():
            raise Unreadable(f"btrfs filesystem du: unreadable line {ln.strip()!r}")
        total += int(f[1])
    return total


# ---------------------------------------------------------------- disks
def read_conf(text):
    """vm/disks.conf: [(role, Lima disk name, GiB)] in order."""
    out = []
    for line in text.splitlines():
        if line.strip() and not line.lstrip().startswith("#"):
            f = line.split()
            if len(f) != 3 or not f[2].isdigit():
                raise Unreadable(f"disks.conf: unreadable line {line!r}")
            out.append((f[0], f[1], int(f[2])))
    if sorted(r for r, _, _ in out) != ["btrfs", "wal", "xfs", "zfs"]:
        raise Unreadable("disks.conf: the roles must be xfs, wal, zfs and btrfs, once each")
    return out


def find_disks(lsblk_text, conf):
    """`lsblk -b -dn -o NAME,SIZE,TYPE`: {role: /dev/NAME}, each role's disk the only whole disk of its exact size."""
    disks = []
    for line in lsblk_text.splitlines():
        f = line.split()
        if len(f) == 3 and f[2] == "disk" and f[1].isdigit():
            disks.append((f[0], int(f[1])))
    out = {}
    for role, _, gib in conf:
        match = [n for n, s in disks if s == gib * 1073741824]
        if len(match) != 1:
            raise Unreadable(f"{len(match)} disks of {gib} GiB for {role}, not 1 (disks: "
                             + (", ".join(f"{n} {s}" for n, s in disks) or "none") + ")")
        out[role] = f"/dev/{match[0]}"
    return out


# ---------------------------------------------------------------- figures
def deltas(a, b):
    """b - a for every quantity of two readings (they have the same keys)."""
    if set(a) != set(b):
        raise Unreadable(f"readings with different quantities: {sorted(a)} and {sorted(b)}")
    return {k: b[k] - a[k] for k in a}


def crosscheck_bound(alloc_delta):
    """How far the XFS figure by statfs may be from the one by the free-space btrees: 1 MiB, plus 2% of the figure.
    statfs leaves out the metadata blocks the per-AG reservations hold (the reference-count btree, which CoW
    grows), so the two differ by that metadata; README.md "Figures" says why this bound is provisional."""
    return 1048576 + abs(alloc_delta) * 0.02


def median_range(values):
    """(median, min, max) of a non-empty list of numbers."""
    v = sorted(values)
    return statistics.median(v), v[0], v[-1]
