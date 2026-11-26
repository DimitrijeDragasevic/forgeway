# fork-filesystems

Status: the harness and its offline tests are complete. **No run has been made, quick or full: `results/` does not exist and this README holds no figures.** Figures are added from `results/summary.md` once a full run has been accepted. Specification: `docs/plans/fork-replay-measurements.md`, slice 10.

## Question

database-fork (slice 1) measures block-sharing forks of a PostgreSQL cluster on Btrfs, which keeps a partly overwritten extent allocated until no part of it is referenced. How much disk does the same kind of fork cost after the same writes on XFS with reflink, which frees blocks one by one, on ZFS, which copies a whole record on write, and on Btrfs itself, measured here the same way? Which gives the lowest disk cost after writes, and what does each cost at the fork and in time to first answer?

## Subject

database-fork's pgbench subject: `pgbench -i -s 68` (about 1 GB, `pgbench-1gb`) in a full run, `pgbench -i -s 5` (`pgbench-q1`) in a quick run. The golden copy is made as database-fork makes it: PostgreSQL 18 from PGDG, `initdb` defaults, `shared_buffers = 512MB`, `max_wal_size = 2GB`, `max_connections = 50`, `checkpoint_timeout = 1h`, `autovacuum = off`, then `VACUUM (FREEZE, ANALYZE)` and `CHECKPOINT`, so that no background maintenance writes during a reading. It lives on the VM's root disk, outside every reading.

## Method

**Configurations.** Each is one fork method on one filesystem, with its own baseline:

| Configuration | Filesystem | Fork |
|---|---|---|
| `xfs` | XFS, `reflink=1`, 4 KiB blocks | `cp -a --reflink=always` of the running source's data directory (database-fork's method 4b) |
| `zfs8k` | ZFS, `recordsize=8K` on the source's dataset and the clone | `zfs snapshot` of the source's dataset, `zfs clone` of it (the ZFS form of database-fork's method 4) |
| `zfs128k` | ZFS, `recordsize=128K` (ZFS's default) | the same |
| `btrfs_snap` | Btrfs, made as database-fork's | `btrfs subvolume snapshot` of the source's subvolume (database-fork's method 4) |
| `btrfs_reflink` | the same | `cp -a --reflink=always` of the running source's data directory into a new directory (database-fork's method 4b) |

In every configuration the fork's `postmaster.pid` is removed and a second server is started on the fork, which recovers from the source's last checkpoint. 8 KiB is PostgreSQL's page, so a page write rewrites one record; 128 KiB is what a pool gives a dataset when nothing is set, so a page write copies 16 pages' worth of record.

**WAL on its own filesystem.** Every cluster's `pg_wal` is a symbolic link to a directory on a separate XFS filesystem (`/mnt/ff-wal`, the `wal` disk), made like the XFS one. The measured filesystem then holds no WAL at all, so no WAL has to be subtracted from its readings (database-fork subtracted it with `compsize` and counted removed segments held open). The fork's WAL is copied on the WAL filesystem with `cp -a --reflink=always`, inside the timed fork, in every configuration, so every time includes the same step. The WAL filesystem is read with every reading (`walfs_*`) and has its noise floor and control bound like any other quantity; only the rule that fails a figure below minus its floor is waived for it, since PostgreSQL removes and recycles segments, so its figures can go down.

**Consistency.** A Btrfs or ZFS snapshot of a data directory is one point in time; a copy of a data directory and then of its WAL is not, and `cp` of a directory is not either. The source is idle at the fork (no session on its database, autovacuum off, `checkpoint_timeout = 1h`), and each fork records `consistent = 1` only when the source's WAL position did not move from just before the fork to the fork's first answer; `check.py` fails the run otherwise. This gate is this slice's own (database-fork reported 4b's consistency and did not gate it).

**A unit.** Every unit starts from a new source: a real copy (`cp -a --reflink=never`, no shared blocks) of the golden cluster into the configuration's filesystem (on ZFS into a new dataset `mfff/src` with the configuration's recordsize; on Btrfs into a new subvolume `src`, for both methods, as database-fork's source), its WAL on the WAL filesystem, `sync`, the page cache dropped, the server started, every table read once (the row-count pass), then `CHECKPOINT`: database-fork's "used" starting state.

- *Fork unit* (`<cfg>_fork`, experiment `idle_ckpt`): two readings with nothing in between (`u0`, `u0b`: the control), the timed fork, a reading at the fork, the fork's exclusive bytes read twice with a settle in between (the exclusive control), verification, the write test on the fork, a reading after the writes and the exclusive bytes again, the drop (the fork's server stopped; its directory removed, its clone and snapshot destroyed, or its snapshot subvolume deleted; and its WAL directory removed), and a reading after the drop.
- *Baseline* (`<cfg>_source`): the source never forked, with the same preparation, the same two control readings, the same row-count pass and marker row the verification makes, the same write test on the source, and a reading after it.

**The write test** is the same work in every unit of every configuration: `pgbench -n -c 4 -j 4 -t N`, N transactions for each of the 4 clients, 4N in all, with N = 30,000 (120,000 transactions) in a full run and N = 9,000 (36,000) in a quick run. database-fork's write test ran for a fixed time (`-T60`, `-T10` quick), so how much it wrote depended on the throughput, which differs between filesystems; a fixed number of transactions makes every configuration's figures the cost of the same writes. N was chosen to be about the size of database-fork's 1 GB `-T60` write load, and the quick N about the size of its `-T10` quick load. Each write test records its transactions (`write_xacts`), its elapsed time (`write_elapsed_s`) and its throughput (`write_tps`). A write test still running after 300 s (50 s in a quick run) is stopped, and so is one that fails or reports another number of transactions; the unit records a failure and the run fails its checks. `settings.txt` and the setup rows `write_xacts_per_client` and `write_xacts_total` of `raw.csv` record N and 4N.

**Readings.** Before each reading every live server runs `CHECKPOINT`. Each try first stops the run if a live cluster has autovacuum on or a `VACUUM` or `ANALYZE` running, and waits (polling every 0.5 s, up to 60 s, then the run stops) while a removed file on the measured filesystem is still held open, since every one of these filesystems keeps its blocks until the close and no path leads to them. The try then settles both filesystems, reads both, settles again and reads again; it is accepted when the two reads are equal, and otherwise taken again after 5 s, up to 5 tries (database-fork's counts), after which the run stops with what moved. To settle:
- XFS: `sync`; `xfs_spaceman -c "prealloc -s"`, which drops the speculative preallocations past the end of files and the CoW reservations (blocks no file's data uses yet), and also flushes XFS's background inode garbage collection and waits for it, so deferred inode frees are done; `sync` again. Everything freed while `prealloc -s` ran is recorded (`settle_freed_<at>_bytes`): the dropped preallocations and any deferred inode frees it waited for.
- ZFS: `zpool sync` three times, since a block freed in one transaction group is reusable only two groups later; then, until the pool's `freeing` is 0, polling every 0.5 s for up to 120 s, so that a destroyed clone's background free is done.
- Btrfs, as database-fork: `sync` and `btrfs filesystem sync` (the transaction committed), `btrfs subvolume sync` (a deleted subvolume's cleanup waited for), then `sync` and `btrfs filesystem sync` again.

**Timing.** As database-fork: on `CLOCK_MONOTONIC`, from just before the fork's first action to the moment a new connection to the fork returns the row of `SELECT aid FROM pgbench_accounts WHERE aid = 1`, polled every 2 ms. The `harness` rows time the same poll against a source with no fork (20 times, 5 in a quick run); that source is the XFS configuration's only, so the harness is the poll's own cost on one filesystem, not each configuration's. The ZFS fork runs `sudo -n zfs snapshot` and `sudo -n zfs clone`, so `sudo`'s start is inside its time; the Btrfs snapshot is taken as the user, as database-fork took it.

**Verification.** A fork is complete when the exact row count of every user table equals the source's (`complete`), and independent when a marker row written on each side is not visible on the other (`independent`), as database-fork's, except that database-fork's `complete` also required equal object counts per type (tables, views, indexes, constraints, functions and others), which this slice does not check (below).

**Order and repetitions.** 5 repetitions of each of the 10 units in a full run, 2 in a quick run. Within each repetition the units run in an order rotated by one position against the previous repetition. Before the first, one unrecorded fork unit per configuration runs (no verification, no writes), so that no recorded unit is a filesystem's first use.

## Filesystems

`vm/filesystems.py` makes the filesystems anew at every run, as root, on the VM's four data disks (raw Lima disks, which Lima neither formats nor mounts; `vm/disks.conf` names them and their sizes, and each is found in the VM as the only whole disk of its size). Any check that fails refuses the run before anything is measured (`run.sh` exit 10); no filesystem is ever left out.

| Setting | Value | Why |
|---|---|---|
| XFS | `mkfs.xfs -m reflink=1,rmapbt=0 -b size=4096` | reflink is what makes the copy share blocks. `rmapbt=0` is pinned rather than left to the version's default (Ubuntu 24.04's xfsprogs 6.6 leaves it off; later releases turn it on), since the reverse-mapping btree adds metadata per extent. 4 KiB is the default and the arm64 kernel's page, and the sector size of database-fork's Btrfs |
| XFS mount | `noatime` | a read then writes no inode; the WAL filesystem the same |
| Btrfs | `mkfs.btrfs -m single -d single`, mounted `noatime,max_inline=0`, no compression: database-fork's | `single` keeps one copy of metadata (on one disk `mkfs.btrfs` would otherwise keep two, `DUP`); `max_inline=0` keeps small files' data out of the metadata, so that the data and metadata figures split as database-fork's; compression would make the figures depend on how well pgbench's rows compress. The run is refused when the mount lacks `noatime` or `max_inline=0`, has any `compress` option, or a chunk type is not `single` |
| ZFS pool | `mfff`: `ashift=12`, `compression=off`, `atime=off`, no cache file | `ashift=12` is 4 KiB sectors, as above; compression would make the figures depend on how well pgbench's rows compress; `atime=off` because on ZFS an access-time update rewrites the dnode, so the row-count pass and the verification would allocate |
| ZFS recordsize | per configuration, set on the source's dataset and on the clone | a clone takes its properties from its parent in the dataset tree (the pool's root), not from its origin snapshot; `check_recordsize` stops the run when either dataset has another |
| ZFS `redundant_metadata` | `all`, ZFS's default, recorded and not changed | ZFS keeps a second copy of every metadata block (below, "Comparing the filesystems") |
| `zfs_arc_max` | 1 GiB | the VM has 4 GiB and PostgreSQL's `shared_buffers` is 512 MB; left alone the ARC may grow to half the memory and compete with them, and its size would differ from run to run |

Every run records `settings.txt` (each filesystem's checked settings, the Btrfs mount options and chunk profiles, the ZFS properties `recordsize`, `compression`, `atime`, `sync`, `logbias`, `primarycache`, `copies`, `redundant_metadata`, `dedup`, `checksum`, `xattr`, the module parameters `zfs_arc_max`, `zfs_bclone_enabled`, `zfs_txg_timeout`, each configuration's method, and the write test with its N, 4N and time limit) and `versions.txt` (kernel, CPU, memory, PostgreSQL, pgbench, `mkfs.xfs`, `zfs version`, `mkfs.btrfs`, `cp`, Python, and the four mounts' options).

Before it makes anything, the provisioning (`vm/provision.sh`) installs `zfsutils-linux`, `xfsprogs`, `e2fsprogs` (for `filefrag`) and `btrfs-progs`, and `filesystems.py` refuses the run when a command is missing, when `modprobe zfs` fails, when `zfs version` does not show one userland and one kernel module version of the same OpenZFS release, when `mkfs.btrfs` or the Btrfs mount fails, when a filesystem it made does not show `reflink=1`, `rmapbt=0`, 4 KiB blocks and `noatime` (XFS), the Btrfs settings above, or `ONLINE`, `ashift=12`, its mount point, `compression=off` and `atime=off` (ZFS), when `xfs_spaceman` cannot read the free space or drop preallocations, or when `zfs_arc_max` is not 1 GiB. `bench.py` runs the same checks again at its start.

### ZFS, XFS and Btrfs on this VM's image

Found without a VM, from the package archive and the image manifests, and **not verified on a VM**:
- The VM uses Lima's `_images/ubuntu-24.04` template, the image database-fork uses. Its arm64 cloud image (release 20261017) runs kernel `6.8.0-147-generic` (`https://cloud-images.ubuntu.com/releases/noble/release-20261017/ubuntu-24.04-server-cloudimg-arm64.manifest`).
- That kernel's module package ships the ZFS module: `linux-modules-6.8.0-147-generic` for arm64 lists `zfs.ko.zst` (`https://packages.ubuntu.com/noble-updates/arm64/linux-modules-6.8.0-147-generic/filelist`). So nothing is built in the VM and no `dkms` is installed.
- `zfsutils-linux` 2.2.2-0ubuntu9.5 is in noble-updates for arm64 (`https://packages.ubuntu.com/noble-updates/zfsutils-linux`); it is the userland of OpenZFS 2.2.2, the release the kernel's module is built from, which is what the version check requires.
- `xfsprogs` 6.6 is in noble, and the 6.8 kernel has XFS reflink (`reflink=1` has been `mkfs.xfs`'s default since xfsprogs 5.1).
- Btrfs is database-fork's own filesystem on this image; the `btrfs-progs` version is recorded in `versions.txt` and was not looked up for this slice.
- Lima's default template is Ubuntu 26.10 (kernel 7.3, `https://cloud-images.ubuntu.com/releases/stonking/release-20261025/ubuntu-26.10-server-cloudimg-arm64.manifest`); it is not used, to keep database-fork's image.

Whether `modprobe zfs` succeeds in a `vz` guest of that image is the first thing a run shows: when it does not, the provisioning prints the reason and the run is refused (exit 10).

## Figures

Every disk figure is the difference of two readings of allocated blocks, not of file sizes. Rows are in `raw.csv` (database-fork's columns), as `<quantity>_<figure>_bytes`.

Readings (quantities):
- XFS `alloc`, the headline: the data section's blocks less the free blocks in the free-space btrees (`xfs_spaceman -c "freesp -s"`, "total free blocks"), times the block size. It counts every allocated block: file data, inodes, directories, the extent and reference-count btrees, the internal log (fixed in size, so it cancels in every difference).
- XFS `df`, the cross-check: what `statfs` counts as used (`f_blocks - f_bfree`). `statfs` holds back the blocks of XFS's per-AG metadata reservations from its free count, whether or not they are used yet, so as the reference-count btree grows under copy-on-write it moves inside that reservation and `df` does not show it. That is why `alloc` is the headline here, not `statfs` as the plan first said. Each XFS `df` figure must be within 1 MiB plus 2% of the `alloc` figure; `check.py` fails the run otherwise.
- ZFS `alloc`, the headline: the pool's `allocated` after the settle: every block of every dataset and snapshot, their metadata, the pool's own metadata (space maps, the MOS), and ZIL blocks still allocated. With `sync=standard` (recorded), PostgreSQL's fsyncs write ZIL blocks; three committed transaction groups after the last write the ZIL of those groups is no longer needed.
- ZFS `zfsused`: the pool root dataset's `used` (the datasets, their snapshots and their metadata); `pool_other` = `alloc - zfsused`, the pool's own metadata and anything not charged to a dataset. It has ZFS's floor and bound; as for the WAL filesystem, only the rule that fails a figure below minus its floor is waived for it.
- Btrfs `alloc`, the headline, database-fork's figure: `data` + `meta`, from `btrfs filesystem df -b` after the settle. `data` is the data chunks' used bytes, `meta` the metadata and system chunks' used bytes; `GlobalReserve` is a reservation inside the metadata chunks and is not counted again. A `df` output without one line each for Data, Metadata and System, or with two profiles of one, stops the run.
- `walfs_alloc`, `walfs_df`: the WAL filesystem's, as XFS's.

Figures per `idle_ckpt` unit:

| Figure | Definition |
|---|---|
| `time_to_answer_ms` | the timed fork |
| `<q>_at_fork_bytes` | reading at the fork less `u0` (before the fork) |
| `<q>_after_writes_bytes` | reading after the write test less `u0`: **the disk cost after writes**, on the fork (`<cfg>_fork`) and on the source never forked (`<cfg>_source`) |
| `<q>_freed_on_drop_bytes` | reading after the writes less reading after the drop |
| `left_after_drop_bytes` | `alloc` after the drop less `u0`: what the source's own writes (checkpoints) left |
| `excl_at_fork_bytes`, `excl_after_writes_bytes` | the fork's own blocks. XFS: the bytes of the fork's data files' extents without FIEMAP's shared flag (`filefrag -v`), WAL excluded. Btrfs: the Exclusive column of `btrfs filesystem du -s --raw` over the fork's data directory's entries, WAL excluded, summed as database-fork summed it. ZFS: the clone's `used`, which is the blocks only the clone references |
| `clone_written_<at>_bytes`, `snap_used_<at>_bytes` | ZFS: the clone's `written` (bytes written to it since its snapshot) and the snapshot's `used` (the source's blocks only the snapshot still holds) |
| `settle_freed_<at>_bytes` | XFS: everything freed while `prealloc -s` ran (above); ZFS and Btrfs: 0 |
| `write_xacts`, `write_elapsed_s`, `write_tps`, `wal_writes_bytes` | the write test's transactions, wall-clock time, throughput and LSN advance |
| `wal_at_fork_bytes`, `consistent` | LSN advance on both servers during the fork; the gate above |
| `fork_files_left` | the fork's files, data directory, WAL directory, clone and snapshot still present after the drop |

`summary.md` gives per configuration the median, minimum and maximum (n) of the main figures, the write test's transactions, elapsed time and throughput for the fork and the source, and the fork's cost beyond the same writes on a source never forked: the difference of the medians of the fork's and the baseline's `alloc_after_writes_bytes`.

**Noise floor.** As database-fork: each unit's two readings with nothing in between give `control` rows, and the floor of each quantity (XFS, ZFS, Btrfs, Btrfs data, Btrfs metadata, the exclusive bytes of each filesystem, WAL filesystem) is its largest absolute control difference. A disk figure below minus its floor fails the run (except the WAL filesystem's and `pool_other`, above), and a control difference above its bound fails the run instead of raising the floor. The bounds are provisional until the first real run: XFS and its exclusive bytes 16,384 bytes (four 4 KiB blocks, database-fork's bound for Btrfs data); ZFS 131,072 bytes (one 128 KiB record, since the pool's own metadata moves in larger steps) and its exclusive bytes 16,384; Btrfs data 16,384, metadata 65,536 and exclusive bytes 16,384 (database-fork's), and the headline their sum, 81,920; the WAL filesystem 16,384.

## Checks

`vm/check.py` fails the run (`bench.py` exits 1, `run.sh` passes it on) when: a row records a failure (a fork that did not answer, a write test with no result, past its time limit or with another number of transactions, a run that stopped, with the harness's own message or the exception's type and code location only); a `complete`, `independent` or `consistent` flag is not 1; a metric of the units has fewer than 5 values (2 in a quick run), or a configuration has no fork time, fork growth, baseline throughput or baseline growth at all; a control difference is above its bound; a gated disk figure is below minus its floor; an XFS `df` figure is outside its cross-check bound; or a fork file is left after the drop. `bench.py` calls it at the end of a run; it has no command line of its own. `vm/test_bench.py` shows each rule catching its bad case on a simulated run, and the simulated run passing.

## Comparing the filesystems

The five configurations are compared with each other, inside this slice: the same subject, the same starting state, the same write test of 4N transactions, the same order, repetitions, readings and checks, each on its own disk in the same VM. The comparable figures are each configuration's `alloc_after_writes_bytes` on the fork and on its never-forked source, and the difference of their medians, which `summary.md` puts side by side. On Btrfs, `alloc` is database-fork's figure (data plus metadata), so `btrfs_snap` and `btrfs_reflink` are database-fork's methods 4 and 4b measured with this slice's write test.

database-fork is the method reference, and it is not rerun. What this slice keeps of it: the VM's image and shape (Ubuntu 24.04 arm64, `vz`, 4 CPUs, 4 GiB, a 20 GiB root disk, Lima's plain mode, NTP off); PostgreSQL 18 from PGDG and the golden copy's settings above; the subjects and pgbench scales; the starting state of every unit; pgbench's options other than the length of the test (`-n -c 4 -j 4`); repetitions (5, quick 2) and the rotated order; the control readings and the floor rule; the timing path and poll; the verification's row counts and markers; 5 tries of a reading 5 s apart; the readings counting data and metadata together, WAL excluded; and its Btrfs as it made, mounted, settled and read it. database-fork's own Btrfs figures were taken with its timed write test, whose amount of work depends on the throughput, so they are not directly comparable with this slice's Btrfs figures, nor with its XFS and ZFS ones.

Differences from database-fork, each forced by the filesystems or by what this slice measures:
- The write test is `-t N` instead of `-T60` (`-T10` quick), so that every configuration does the same writes (above).
- Only block-sharing forks are run, and only the `idle_ckpt` condition with its control. database-fork's methods 1, 2, 3, 3c and 5, its conditions `idle_dirty`, `idle_pristine`, `loaded` and `loaded_nofork`, its series and its `pgbench-10gb` and `dump` subjects are not.
- XFS has no snapshot of a directory, so its fork is a copy of the running data directory, as database-fork's 4b, which database-fork ran under load only; here it and `btrfs_reflink` run idle and are gated as consistent.
- WAL is on its own XFS filesystem instead of on the measured one, and the fork's WAL is copied there inside the timed fork in every configuration. database-fork's snapshot took `pg_wal` with the data directory in one step. Times to first answer therefore include a second copy that database-fork's method 4 does not have, and the ZFS ones `sudo`.
- Each filesystem is on its own disk, made anew at every run; database-fork used one 110 GiB Btrfs disk for every method, cleaned at every run.
- Readings are each filesystem's own (above), settled as each filesystem needs. database-fork's Btrfs readings split the data by file (`compsize`) to take the WAL out, and required that no unreferenced data appeared and nothing was left outside the source cluster. Here the WAL is on its own filesystem, so no split is needed; XFS and ZFS have no such tool, so for every filesystem, Btrfs included, this slice records `left_after_drop_bytes` without gating it and gates only `fork_files_left`.
- `complete` checks row counts only. database-fork's also required the fork's object counts per type to equal the parent's; it carried that check for its logical copies (dump and restore), which can lose an object, and this slice runs only whole-cluster block copies of a pgbench subject. A fork that lost an index or a function while every table kept its rows would pass here.
- ZFS keeps two copies of its metadata (`redundant_metadata=all`, the default, recorded); database-fork's Btrfs (`-m single`), this slice's Btrfs and XFS keep one. A rough estimate, not measured: the indirect blocks that point at a dataset's records are 128 KiB of 1,024 block pointers each, about 128 of them per GiB at 8 KiB records (16 MiB before ZFS's metadata compression) and about 8 at 128 KiB (1 MiB). Writes spread over most of the 1 GB subject rewrite most of them, so the second copy may add up to about that much again to a ZFS `after_writes` figure, on the fork and on its source alike, more at 8 KiB records than at 128 KiB.
- The mounts are `noatime` (Btrfs also `max_inline=0`, as database-fork's) and `atime=off` on ZFS. `noatime` is database-fork's own mount option; `max_inline=0` exists on Btrfs only.
- The page cache is dropped before each source starts; the ZFS ARC is not emptied by that (below).
- One warm-up per configuration instead of one in all, since each filesystem has its own first use.
- No clock-step record: database-fork's guest recorded wall-clock steps because its loaded units read a per-transaction log on the wall clock; this slice runs no loaded unit and times everything on `CLOCK_MONOTONIC`. As there, plain mode runs no guest agent and NTP is off.
- The host side follows replay-concurrency's `run.sh` (a single bench run, polled every 15 s, a 5 h limit for the ten units per repetition, 40 min quick), not database-fork's per-subject runs with a 48 h limit and samples of other `mf-*` machines; the census below takes the place of those samples.
- The bounds of the floor for XFS and ZFS, and the cross-check bound for XFS, are this slice's.

## How to run

```sh
measurements/fork-filesystems/run.sh --quick   # pgbench-q1, 2 repetitions -> results-quick/ (ignored by git)
measurements/fork-filesystems/run.sh           # full run: pgbench-1gb, 5 repetitions, on mains power, clean tree -> results/
bash measurements/fork-filesystems/test.sh     # offline tests on the host, with stand-ins only
```

`run.sh` creates the four data disks (raw, sizes from `vm/disks.conf`) and the VM `mf-fork-filesystems` from `lima.yaml` when they are missing, and reuses them when they exist. It refuses (exit 2) when `limactl list` fails, a VM whose CPUs, memory, root disk, VM type, architecture, plain mode or data disks differ from `lima.yaml`'s, a data disk of another size or format or attached to another machine, and `lima.yaml` and `vm/disks.conf` naming different disks; it never changes or deletes a VM or a disk. It starts the VM (and stops it at the end, an interrupt or a TERM included), copies the tracked files of this directory except `results/` and this README into it and checks a SHA-256 over them there (exit 5 when they differ, before or after the bench), runs `vm/provision.sh` (exit 10 when it or a filesystem check fails), and runs `vm/bench.py` detached in the VM, polling it and stopping it past the time limit (exit 4). It holds the Mac awake with `caffeinate -i`.

A full run is refused before the VM is started when the host is not on mains power, when this directory or `../lib/vm-census.sh` has uncommitted changes, or when the first census sample fails. The census ([`../lib/README.md`](../lib/README.md)) of the Virtualization.framework virtual machines on the host, Colima's and Docker Desktop's included, takes a sample before the VM starts, one as the bench starts, one at each poll and one at the end; a sample whose helper exits non-zero without printing its own failed line is recorded as failed. A run is rejected, with its output kept in `results.incoming/` (or `results-quick.incoming/`) and `results/` left as it was, when the host slept or `pmset -g log` could not be read (3), the time limit passed (4), the code in the VM changed (5), the output could not be copied out (8), the bench did not finish (7: an exit status other than 0 or 1, or no `summary.json`), or the output names the local user (6); a full run also when the census found a virtual machine that was not running at the start, the others together over its CPU limit (`vm-census.sh limit`) in a sample interval, or a failed sample (9). A quick run records the census and is not judged by it. Otherwise the bench's status is the exit status: 0, or 1 when a check failed.

`results/` holds `raw.csv`, `summary.md`, `checks.txt`, `summary.json`, `settings.txt`, `versions.txt`, `console.log` (the bench's log), `exit-status` and `host.txt` (start and end, the commit, uncommitted changes, the source hash and the VM's hash before and after, the census helper's hash, the machine's shape and data disks, power and Lima's machines at both ends, the census report with the other virtual machines unnamed, host sleeps).

`test.sh` runs the Python tests (the parsers against canned tool output, the making and checking of the filesystems against stand-in commands, the settling and the accepted reading, the bench on a simulated run with each check against its bad case, and the fork, the source's copy, the drop, the reading, the write test and the verification as `bench.py` has them, with recording stand-ins for the commands they run), `test/exits.sh` (every refusal and rejection of `run.sh` beside a control, under stand-ins for `limactl`, `pmset` and the `ps` and `lsof` the census reads, on a committed copy of this directory, including a census helper killed mid-sample and a TERM during the bench), and the tests of the census helper (`../lib/test-vm-census.sh`). It starts no VM and runs nothing as root.

## What this does not cover

- No part of the guest side has run on a VM: the provisioning, `modprobe zfs` in a `vz` guest, the filesystems' making and checks, the fork commands, the readings and the timings are proven only against stand-ins. The offline tests show which commands the fork, the source's copy, the drop and the readings run and in what order, and how their output is read; not that the commands do on a real filesystem what is assumed of them. The first quick run is the first test of them.
- The bounds are provisional: the control bounds (above), and the cross-check bound of 1 MiB plus 2%, which assumes the per-AG reservation's use moves by less than that. The first real runs show whether ZFS's `allocated` and Btrfs's `df` settle to equal readings within 5 tries, and whether XFS's deferred inode frees are all done when `prealloc -s` returns on this kernel, as assumed. Movement between the two reads of a try cannot pass unseen: the try is taken again, and after 5 the run stops.
- Dropping the page cache does not empty the ZFS ARC, so a ZFS source may start with blocks of the previous unit cached, which the XFS and Btrfs ones cannot; the ARC is capped at 1 GiB. This may move the ZFS times to first answer and the write tests' throughput and elapsed time. With the same `-t N` in every unit, throughput no longer sets how much is written; it can still change how the writes group into extents and transaction groups, so the disk figures are not proven independent of it.
- ZFS block cloning (`zfs_bclone_enabled`, recorded) and XFS without reflink are not measured; neither is ext4. A ZFS pool on one disk only, with no separate log device; Btrfs on one disk, with one copy of everything.
- An idle `mf-*` machine running from the start is not refused: the census passes it while the others stay under its limit, and `host.txt` lists every `mf-*` machine at both ends.
- `run.sh`'s refusal when `limactl` or `jq` is missing is not tested (`jq` is in `/usr/bin` on macOS, which a test cannot take off the path).
- One VM with 4 CPUs on a laptop SSD shared with other work; the census rejects a full run beside busy virtual machines, not beside busy host processes.
