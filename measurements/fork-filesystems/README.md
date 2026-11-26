# fork-filesystems

Status: the harness and its offline tests are complete. **No run has been made, quick or full: `results/` does not exist and this README holds no figures.** Figures are added from `results/summary.md` once a full run has been accepted. Specification: `docs/plans/fork-replay-measurements.md`, slice 10.

## Question

database-fork (slice 1) measures block-sharing forks of a PostgreSQL cluster on Btrfs, which keeps a partly overwritten extent allocated until no part of it is referenced. How much disk does the same kind of fork cost after the same writes on XFS with reflink, which frees blocks one by one, and on ZFS, which copies a whole record on write? Which of the three gives the lowest disk cost after writes, and what does each cost at the fork and in time to first answer?

## Subject

database-fork's pgbench subject: `pgbench -i -s 68` (about 1 GB, `pgbench-1gb`) in a full run, `pgbench -i -s 5` (`pgbench-q1`) in a quick run. The golden copy is made as database-fork makes it: PostgreSQL 18 from PGDG, `initdb` defaults, `shared_buffers = 512MB`, `max_wal_size = 2GB`, `max_connections = 50`, `checkpoint_timeout = 1h`, `autovacuum = off`, then `VACUUM (FREEZE, ANALYZE)` and `CHECKPOINT`, so that no background maintenance writes during a reading. It lives on the VM's root disk, outside every reading.

## Method

**Configurations.** Each is one fork method on one filesystem, with its own baseline:

| Configuration | Filesystem | Fork |
|---|---|---|
| `xfs` | XFS, `reflink=1`, 4 KiB blocks | `cp -a --reflink=always` of the running source's data directory (database-fork's method 4b) |
| `zfs8k` | ZFS, `recordsize=8K` on the source's dataset and the clone | `zfs snapshot` of the source's dataset, `zfs clone` of it (the ZFS form of database-fork's method 4) |
| `zfs128k` | ZFS, `recordsize=128K` (ZFS's default) | the same |

In every configuration the fork's `postmaster.pid` is removed and a second server is started on the fork, which recovers from the source's last checkpoint. 8 KiB is PostgreSQL's page, so a page write rewrites one record; 128 KiB is what a pool gives a dataset when nothing is set, so a page write copies 16 pages' worth of record.

**WAL on its own filesystem.** Every cluster's `pg_wal` is a symbolic link to a directory on a separate XFS filesystem (`/mnt/ff-wal`, the `wal` disk), made like the XFS one. The measured filesystem then holds no WAL at all, so no WAL has to be subtracted from its readings (database-fork subtracted it with `compsize` and counted removed segments held open). The fork's WAL is copied on the WAL filesystem with `cp -a --reflink=always`, inside the timed fork, in every configuration, so the three times include the same step. The WAL filesystem is read with every reading (`walfs_*`) and is recorded, not gated: PostgreSQL removes and recycles segments, so its figures can go down.

**Consistency.** A Btrfs or ZFS snapshot of a data directory is one point in time; a copy of a data directory and then of its WAL is not, and `cp` of a directory is not either. The source is idle at the fork (no session on its database, autovacuum off, `checkpoint_timeout = 1h`), and each fork records `consistent = 1` only when the source's WAL position did not move from just before the fork to the fork's first answer; `check.py` fails the run otherwise. This gate is this slice's own (database-fork reported 4b's consistency and did not gate it).

**A unit.** Every unit starts from a new source: a real copy (`cp -a --reflink=never`, no shared blocks) of the golden cluster into the configuration's filesystem (on ZFS into a new dataset `mfff/src` with the configuration's recordsize), its WAL on the WAL filesystem, `sync`, the page cache dropped, the server started, every table read once (the row-count pass), then `CHECKPOINT`: database-fork's "used" starting state.

- *Fork unit* (`<cfg>_fork`, experiment `idle_ckpt`): two readings with nothing in between (`u0`, `u0b`: the control), the timed fork, a reading at the fork, the fork's exclusive bytes read twice with a settle in between (the exclusive control), verification, a 60 s `pgbench -n -c4 -j4` write test on the fork (10 s in a quick run), a reading after the writes and the exclusive bytes again, the drop (the fork's server stopped, its directory removed, or its clone and snapshot destroyed, and its WAL directory removed), and a reading after the drop.
- *Baseline* (`<cfg>_source`): the source never forked, with the same preparation, the same two control readings, the same row-count pass and marker row the verification makes, the same write test on the source, and a reading after it.

**Readings.** Before each reading every live server runs `CHECKPOINT`. Each try first stops the run if a live cluster has autovacuum on or a `VACUUM` or `ANALYZE` running, and waits (polling every 0.5 s, up to 60 s, then the run stops) while a removed file on the measured filesystem is still held open, since both filesystems keep its blocks until the close and no path leads to them. The try then settles both filesystems, reads both, settles again and reads again; it is accepted when the two reads are equal, and otherwise taken again after 5 s, up to 5 tries (database-fork's counts), after which the run stops with what moved. To settle:
- XFS: `sync`; `xfs_spaceman -c "prealloc -s"`, which drops the speculative preallocations past the end of files and the CoW reservations, blocks no file's data uses yet; `sync` again; `statfs`, which also pushes XFS's deferred inode frees. What the drop freed is recorded (`settle_freed_<at>_bytes`).
- ZFS: `zpool sync` three times, since a block freed in one transaction group is reusable only two groups later; then, until the pool's `freeing` is 0, polling every 0.5 s for up to 120 s, so that a destroyed clone's background free is done.

**Timing.** As database-fork: on `CLOCK_MONOTONIC`, from just before the fork's first action to the moment a new connection to the fork returns the row of `SELECT aid FROM pgbench_accounts WHERE aid = 1`, polled every 2 ms. The `harness` rows time the same poll against the source with no fork (20 times, 5 in a quick run). The ZFS fork runs `sudo -n zfs snapshot` and `sudo -n zfs clone`, so `sudo`'s start is inside its time.

**Verification.** As database-fork: a fork is complete when the exact row count of every user table equals the source's (`complete`), and independent when a marker row written on each side is not visible on the other (`independent`).

**Order and repetitions.** 5 repetitions of each of the 6 units in a full run, 2 in a quick run. Within each repetition the units run in an order rotated by one position against the previous repetition. Before the first, one unrecorded fork unit per configuration runs (no verification, no writes), so that no recorded unit is a filesystem's first use.

## Filesystems

`vm/filesystems.py` makes the filesystems anew at every run, as root, on the VM's three data disks (raw Lima disks, which Lima neither formats nor mounts; `vm/disks.conf` names them and their sizes, and each is found in the VM as the only whole disk of its size). Any check that fails refuses the run before anything is measured (`run.sh` exit 10); no filesystem is ever left out.

| Setting | Value | Why |
|---|---|---|
| XFS | `mkfs.xfs -m reflink=1,rmapbt=0 -b size=4096` | reflink is what makes the copy share blocks. `rmapbt=0` is pinned rather than left to the version's default (Ubuntu 24.04's xfsprogs 6.6 leaves it off; later releases turn it on), since the reverse-mapping btree adds metadata per extent. 4 KiB is the default and the arm64 kernel's page, and the sector size of database-fork's Btrfs |
| XFS mount | `noatime` | a read then writes no inode; the WAL filesystem the same |
| ZFS pool | `mfff`: `ashift=12`, `compression=off`, `atime=off`, no cache file | `ashift=12` is 4 KiB sectors, as above; compression would make the figures depend on how well pgbench's rows compress; `atime=off` because on ZFS an access-time update rewrites the dnode, so the row-count pass and the verification would allocate |
| ZFS recordsize | per configuration, set on the source's dataset and on the clone | a clone takes its properties from its parent in the dataset tree (the pool's root), not from its origin snapshot; `check_recordsize` stops the run when either dataset has another |
| `zfs_arc_max` | 1 GiB | the VM has 4 GiB and PostgreSQL's `shared_buffers` is 512 MB; left alone the ARC may grow to half the memory and compete with them, and its size would differ from run to run |

Every run records `settings.txt` (each filesystem's checked settings, the ZFS properties `recordsize`, `compression`, `atime`, `sync`, `logbias`, `primarycache`, `copies`, `dedup`, `checksum`, `xattr`, and the module parameters `zfs_arc_max`, `zfs_bclone_enabled`, `zfs_txg_timeout`) and `versions.txt` (kernel, CPU, memory, PostgreSQL, pgbench, `mkfs.xfs`, `zfs version`, `cp`, Python, and the three mounts' options).

Before it makes anything, the provisioning (`vm/provision.sh`) installs `zfsutils-linux`, `xfsprogs` and `e2fsprogs` (for `filefrag`), and `filesystems.py` refuses the run when a command is missing, when `modprobe zfs` fails, when `zfs version` does not show one userland and one kernel module version of the same OpenZFS release, when a filesystem it made does not show `reflink=1`, `rmapbt=0`, 4 KiB blocks and `noatime` (XFS) or `ONLINE`, `ashift=12`, its mount point, `compression=off` and `atime=off` (ZFS), when `xfs_spaceman` cannot read the free space or drop preallocations, or when `zfs_arc_max` is not 1 GiB. `bench.py` runs the same checks again at its start.

### ZFS and XFS on this VM's image

Found without a VM, from the package archive and the image manifests, and **not verified on a VM**:
- The VM uses Lima's `_images/ubuntu-24.04` template, the image database-fork uses. Its arm64 cloud image (release 20261017) runs kernel `6.8.0-147-generic` (`https://cloud-images.ubuntu.com/releases/noble/release-20261017/ubuntu-24.04-server-cloudimg-arm64.manifest`).
- That kernel's module package ships the ZFS module: `linux-modules-6.8.0-147-generic` for arm64 lists `zfs.ko.zst` (`https://packages.ubuntu.com/noble-updates/arm64/linux-modules-6.8.0-147-generic/filelist`). So nothing is built in the VM and no `dkms` is installed.
- `zfsutils-linux` 2.2.2-0ubuntu9.5 is in noble-updates for arm64 (`https://packages.ubuntu.com/noble-updates/zfsutils-linux`); it is the userland of OpenZFS 2.2.2, the release the kernel's module is built from, which is what the version check requires.
- `xfsprogs` 6.6 is in noble, and the 6.8 kernel has XFS reflink (`reflink=1` has been `mkfs.xfs`'s default since xfsprogs 5.1).
- Lima's default template is Ubuntu 26.10 (kernel 7.3, `https://cloud-images.ubuntu.com/releases/stonking/release-20261025/ubuntu-26.10-server-cloudimg-arm64.manifest`); it is not used, to keep database-fork's image.

Whether `modprobe zfs` succeeds in a `vz` guest of that image is the first thing a run shows: when it does not, the provisioning prints the reason and the run is refused (exit 10).

## Figures

Every disk figure is the difference of two readings of allocated blocks, not of file sizes. Rows are in `raw.csv` (database-fork's columns), as `<quantity>_<figure>_bytes`.

Readings (quantities):
- XFS `alloc`, the headline: the data section's blocks less the free blocks in the free-space btrees (`xfs_spaceman -c "freesp -s"`, "total free blocks"), times the block size. It counts every allocated block: file data, inodes, directories, the extent and reference-count btrees, the internal log (fixed in size, so it cancels in every difference).
- XFS `df`, the cross-check: what `statfs` counts as used (`f_blocks - f_bfree`). `statfs` holds back the blocks of XFS's per-AG metadata reservations from its free count, whether or not they are used yet, so as the reference-count btree grows under copy-on-write it moves inside that reservation and `df` does not show it. That is why `alloc` is the headline here, not `statfs` as the plan first said. Each XFS `df` figure must be within 1 MiB plus 2% of the `alloc` figure; `check.py` fails the run otherwise.
- ZFS `alloc`, the headline: the pool's `allocated` after the settle: every block of every dataset and snapshot, their metadata, the pool's own metadata (space maps, the MOS), and ZIL blocks still allocated. With `sync=standard` (recorded), PostgreSQL's fsyncs write ZIL blocks; three committed transaction groups after the last write the ZIL of those groups is no longer needed.
- ZFS `zfsused`: the pool root dataset's `used` (the datasets, their snapshots and their metadata); `pool_other` = `alloc - zfsused`, the pool's own metadata and anything not charged to a dataset, recorded and not gated.
- `walfs_alloc`, `walfs_df`: the WAL filesystem's, as XFS's.

Figures per `idle_ckpt` unit:

| Figure | Definition |
|---|---|
| `time_to_answer_ms` | the timed fork |
| `<q>_at_fork_bytes` | reading at the fork less `u0` (before the fork) |
| `<q>_after_writes_bytes` | reading after the write test less `u0`: **the disk cost after writes**, on the fork (`<cfg>_fork`) and on the source never forked (`<cfg>_source`) |
| `<q>_freed_on_drop_bytes` | reading after the writes less reading after the drop |
| `left_after_drop_bytes` | `alloc` after the drop less `u0`: what the source's own writes (checkpoints) left |
| `excl_at_fork_bytes`, `excl_after_writes_bytes` | the fork's own blocks. XFS: the bytes of the fork's data files' extents without FIEMAP's shared flag (`filefrag -v`), WAL excluded. ZFS: the clone's `used`, which is the blocks only the clone references |
| `clone_written_<at>_bytes`, `snap_used_<at>_bytes` | ZFS: the clone's `written` (bytes written to it since its snapshot) and the snapshot's `used` (the source's blocks only the snapshot still holds) |
| `write_tps`, `write_xacts`, `wal_writes_bytes` | the write test's throughput, transactions and LSN advance |
| `wal_at_fork_bytes`, `consistent` | LSN advance on both servers during the fork; the gate above |
| `fork_files_left` | the fork's files, WAL directory, clone and snapshot still present after the drop |

`summary.md` gives per configuration the median, minimum and maximum (n) of the main figures, and the fork's cost beyond the same writes on a source never forked: the difference of the medians of the fork's and the baseline's `alloc_after_writes_bytes`.

**Noise floor.** As database-fork: each unit's two readings with nothing in between give `control` rows, and the floor of each quantity (XFS, ZFS, XFS exclusive, ZFS exclusive, WAL filesystem) is its largest absolute control difference. A gated disk figure below minus its floor fails the run, and a control difference above its bound fails the run instead of raising the floor. The bounds are provisional until the first real run: XFS and both exclusive quantities 16,384 bytes (four 4 KiB blocks, database-fork's bound for Btrfs data); ZFS 131,072 bytes (one 128 KiB record, since the pool's own metadata moves in larger steps); the WAL filesystem 16,384.

## Checks

`vm/check.py` fails the run (`bench.py` exits 1, `run.sh` passes it on) when: a row records a failure (a fork that did not answer, a write test with no result, a run that stopped, with the harness's own message or the exception's type and code location only); a `complete`, `independent` or `consistent` flag is not 1; a metric of the units has fewer than 5 values (2 in a quick run), or a configuration has no fork time, fork growth, baseline throughput or baseline growth at all; a control difference is above its bound; a gated disk figure is below minus its floor; an XFS `df` figure is outside its cross-check bound; or a fork file is left after the drop. `vm/test_bench.py` shows each rule catching its bad case on a simulated run, and the simulated run passing.

## Comparing with Btrfs

database-fork's comparable figures are its method 4 (snap) and its never-forked source, `idle_ckpt`, `alloc_data_after_writes_bytes + alloc_meta_after_writes_bytes`, on its `pgbench-1gb` subject. Conditions that match database-fork's: the VM's image and shape (Ubuntu 24.04 arm64, `vz`, 4 CPUs, 4 GiB, a 20 GiB root disk, Lima's plain mode, NTP off); PostgreSQL 18 from PGDG and the golden copy's settings above; the subjects and pgbench scales; the starting state of every unit; the write test (`pgbench -n -c4 -j4 -T60`); repetitions (5, quick 2) and the rotated order; the control readings and the floor rule; the timing path and poll; the verification; 5 tries of a reading 5 s apart; the readings counting data and metadata together, WAL excluded.

Differences, each forced by the filesystem or by what this slice measures:
- Only block-sharing forks are run, and only the `idle_ckpt` condition with its control. database-fork's methods 1, 2, 3, 3c and 5, its conditions `idle_dirty`, `idle_pristine`, `loaded` and `loaded_nofork`, its series and its `pgbench-10gb` and `dump` subjects are not.
- XFS has no snapshot of a directory, so its fork is a copy of the running data directory, as database-fork's 4b, which database-fork ran under load only; here it runs idle and is gated as consistent.
- WAL is on its own XFS filesystem instead of on the measured one, and the fork's WAL is copied there inside the timed fork in every configuration. database-fork's snapshot took `pg_wal` with the data directory in one step. Times to first answer therefore include a second copy that database-fork's method 4 does not have, and the ZFS ones `sudo` (database-fork's `btrfs subvolume snapshot` ran without it).
- Each filesystem is on its own disk, made anew at every run; database-fork used one 110 GiB Btrfs disk for every method, cleaned at every run.
- Readings are each filesystem's own (above), settled as each filesystem needs. database-fork's Btrfs readings split the data by file (`compsize`) and required that no unreferenced data appeared and nothing was left outside the source cluster; XFS and ZFS have no such tool, so this slice records `left_after_drop_bytes` without gating it and gates only `fork_files_left`.
- The mounts are `noatime` and `atime=off`; database-fork's Btrfs used its default (`relatime`) with `max_inline=0`.
- The page cache is dropped before each source starts; the ZFS ARC is not emptied by that (below).
- One warm-up per configuration instead of one in all, since each filesystem has its own first use.
- No clock-step record: database-fork's guest recorded wall-clock steps because its loaded units read a per-transaction log on the wall clock; this slice runs no loaded unit and times everything on `CLOCK_MONOTONIC`. As there, plain mode runs no guest agent and NTP is off.
- The host side follows replay-concurrency's `run.sh` (a single bench run, polled every 15 s, a 3 h limit, 40 min quick), not database-fork's per-subject runs with a 48 h limit and samples of other `mf-*` machines; the census below takes the place of those samples.
- The bounds of the floor for ZFS, and the cross-check bound for XFS, are this slice's.

## How to run

```sh
measurements/fork-filesystems/run.sh --quick   # pgbench-q1, 2 repetitions -> results-quick/ (ignored by git)
measurements/fork-filesystems/run.sh           # full run: pgbench-1gb, 5 repetitions, on mains power, clean tree -> results/
bash measurements/fork-filesystems/test.sh     # offline tests on the host, with stand-ins only
```

`run.sh` creates the three data disks (raw, sizes from `vm/disks.conf`) and the VM `mf-fork-filesystems` from `lima.yaml` when they are missing, and reuses them when they exist. It refuses (exit 2) when `limactl list` fails, a VM whose CPUs, memory, root disk, VM type, architecture, plain mode or data disks differ from `lima.yaml`'s, a data disk of another size or format or attached to another machine, and `lima.yaml` and `vm/disks.conf` naming different disks; it never changes or deletes a VM or a disk. It starts the VM (and stops it at the end, an interrupt or a TERM included), copies the tracked files of this directory except `results/` and this README into it and checks a SHA-256 over them there (exit 5 when they differ, before or after the bench), runs `vm/provision.sh` (exit 10 when it or a filesystem check fails), and runs `vm/bench.py` detached in the VM, polling it and stopping it past the time limit (exit 4). It holds the Mac awake with `caffeinate -i`.

A full run is refused before the VM is started when the host is not on mains power, when this directory or `../lib/vm-census.sh` has uncommitted changes, or when the first census sample fails. The census ([`../lib/README.md`](../lib/README.md)) of the Virtualization.framework virtual machines on the host, Colima's and Docker Desktop's included, takes a sample before the VM starts, one as the bench starts, one at each poll and one at the end; a sample whose helper exits non-zero without printing its own failed line is recorded as failed. A run is rejected, with its output kept in `results.incoming/` (or `results-quick.incoming/`) and `results/` left as it was, when the host slept or `pmset -g log` could not be read (3), the time limit passed (4), the code in the VM changed (5), the output could not be copied out (8), the bench did not finish (7: an exit status other than 0 or 1, or no `summary.json`), or the output names the local user (6); a full run also when the census found a virtual machine that was not running at the start, the others together over its CPU limit (`vm-census.sh limit`) in a sample interval, or a failed sample (9). A quick run records the census and is not judged by it. Otherwise the bench's status is the exit status: 0, or 1 when a check failed.

`results/` holds `raw.csv`, `summary.md`, `checks.txt`, `summary.json`, `settings.txt`, `versions.txt`, `console.log` (the bench's log), `exit-status` and `host.txt` (start and end, the commit, uncommitted changes, the source hash and the VM's hash before and after, the census helper's hash, the machine's shape and data disks, power and Lima's machines at both ends, the census report with the other virtual machines unnamed, host sleeps).

`test.sh` runs the Python tests (the parsers against canned tool output, the making and checking of the filesystems against stand-in commands, the settling and the accepted reading, the bench on a simulated run, and each check against its bad case), `test/exits.sh` (every refusal and rejection of `run.sh` beside a control, under stand-ins for `limactl`, `pmset` and the `ps` and `lsof` the census reads, on a committed copy of this directory, including a census helper killed mid-sample and a TERM during the bench), and the tests of the census helper (`../lib/test-vm-census.sh`). It starts no VM and runs nothing as root.

## What this does not cover

- No part of the guest side has run on a VM: the provisioning, `modprobe zfs` in a `vz` guest, the filesystems' making and checks, the fork commands, the readings and the timings are proven only against stand-ins. The first quick run is the first test of them.
- The bounds are provisional: the control bounds (above), and the cross-check bound of 1 MiB plus 2%, which assumes the per-AG reservation's use moves by less than that. The first real runs show whether ZFS's `allocated` settles to equal readings within 5 tries, and whether XFS's deferred inode frees are pushed by `statfs` on this kernel as assumed (a reading still moving fails the run, so neither can pass unseen).
- Dropping the page cache does not empty the ZFS ARC, so a ZFS source may start with blocks of the previous unit cached, which the XFS one cannot; the ARC is capped at 1 GiB, and this may move the ZFS times to first answer and the write tests' throughput, not the disk figures.
- ZFS block cloning (`zfs_bclone_enabled`, recorded) and XFS without reflink are not measured; neither is ext4. A ZFS pool on one disk only, with no separate log device.
- An idle `mf-*` machine running from the start is not refused: the census passes it while the others stay under its limit, and `host.txt` lists every `mf-*` machine at both ends.
- `run.sh`'s refusal when `limactl` or `jq` is missing is not tested (`jq` is in `/usr/bin` on macOS, which a test cannot take off the path).
- One VM with 4 CPUs on a laptop SSD shared with other work; the census rejects a full run beside busy virtual machines, not beside busy host processes.
