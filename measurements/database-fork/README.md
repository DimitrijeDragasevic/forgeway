# database-fork

Question: how long from "fork this database" until the fork answers a query, how much disk the fork costs, what forking does to a source that is being written to, and how all of this changes with the size of the data and the number of forks that already exist?

Status: the harness is complete and `run.sh --quick` passes. **No full run has been accepted yet: `results/` does not exist and this README holds no figures.** Figures are added from `results/<subject>/summary.md` once a full run has been accepted (see "Run"). Specification: `docs/plans/fork-replay-measurements.md`, slice 1.

## Subjects

Each subject is run, checked and accepted on its own, into `results/<subject>/`.

| Subject | Data | Notes |
|---|---|---|
| `pgbench-1gb` | `pgbench -i -s 68`, about 1 GB | |
| `pgbench-10gb` | `pgbench -i -s 680`, about 10 GB | |
| `dump` | any custom-format `pg_dump` file, given with `--dump FILE` and restored in the VM | see below |

The dump subject. The file is copied into the VM (`/var/tmp/mf-dump`, removed at the end) and restored with `pg_restore --no-owner --no-privileges` into an empty PostgreSQL 18 cluster, which becomes the golden copy. The restore is complete when the restored catalog holds, for every object type (table, view, materialized view, sequence, index not backing a constraint, primary key/unique/exclusion constraint, foreign key, trigger, function, extension), as many objects as the dump's table of contents lists, comment entries excluded; both counts are in `raw.csv` (`toc_*`, `restored_*`) and a difference fails the checks. Nothing about the dump is hard-coded: the dump is the reference. The write test and the load test need a known workload, so `pgbench -i -s 10` tables are added to the restored database after that comparison (the run refuses a dump that already has `pgbench_*` relations); every other figure covers the whole database. Only sizes, counts, timings and hashes leave the VM: the dump's object names, `pg_restore` output and any error text that could quote the data stay in `/mnt/data/mf/guest-only/` in the VM, and `guest/leakcheck.py` fails the run if any object name of the restored catalog (and the dump's database and owner names) appears in the output. The leak check first plants one of those names in a scratch file and must find it. `run-info.txt` records the dump's size and SHA-256, not its name.

A dump made by PostgreSQL 16 is measured here on 18. What a team on PostgreSQL 16 gets: methods 1, 2, 3c and 4 exist there as measured (the `STRATEGY` clause of `CREATE DATABASE` exists since 15); method 3 does not, because `file_copy_method` is new in 18, and `STRATEGY FILE_COPY` on 16 copies the files, which is row 3c; Neon publishes a PostgreSQL 16 compute image. Times on 16 itself are not measured.

`--quick` uses `pgbench-q1` (scale 5), `pgbench-q2` (scale 15) and either the dump given with `--dump` or `dump-synthetic`: a small dump made in the VM with the features of an application schema (an extension, an enum, foreign keys, a trigger function, a GIN index on an operator class the extension owns) and random object names, so that the dump path and the leak check run without a real dump.

## Methods

| Method | Fork command |
|---|---|
| 1 | `CREATE DATABASE` + `pg_dump -Fc \| pg_restore` |
| 2 | `CREATE DATABASE ... TEMPLATE ... STRATEGY WAL_LOG` |
| 3 | `CREATE DATABASE ... TEMPLATE ... STRATEGY FILE_COPY` with `file_copy_method = clone` (btrfs reflink) |
| 3c | the same with `file_copy_method = copy`: a control for what the clone changes |
| 4 | `btrfs subvolume snapshot` of the running source's data directory, delete `postmaster.pid`, start a second server on it |
| 4b | `cp -a --reflink=always` of the running data directory (not atomic), in the load test only |
| 5 | Neon from its published arm64 images: a pageserver branch of the source's timeline plus a compute container on it |

## What is measured

**Starting state.** Every unit, the never-forked baseline included, starts from a new source: a btrfs subvolume holding a real copy (`cp --reflink=never`, no shared blocks) of the golden cluster, page cache dropped, server started, every table read once (the row-count pass), then `CHECKPOINT`. This is the "used" state of the main tables. Within each repetition the units run in an order rotated by one position against the previous repetition, after one unrecorded warm-up unit.

**Conditions of the source at fork time.**
- `idle_ckpt`: the starting state, no session connected to the source database; the main table.
- `idle_dirty`: the starting state, then `pgbench -c4 -j4` for 10 s, then wait until no session is connected; the fork sees unflushed changes.
- `idle_pristine` (control, one repetition): the starting state without the row-count pass, to show whether a fork of a source whose tables were never read takes longer than one of the "used" source.
- `loaded`: the starting state with `pgbench -c4 -j4` running against the source during the fork.

**Time to first answer.** Timed on `CLOCK_MONOTONIC`. The harness holds a connection to the `postgres` database of the source before the clock starts (methods 1 to 3 run their SQL on it; no `psql` process starts inside the timing). The clock starts just before the method's first action and stops when a new connection to the fork returns the row of `SELECT aid FROM pgbench_accounts WHERE aid = 1`, polled every 2 ms; the same loop serves every method. The `harness` rows time that loop against the source with no fork: its cost is part of every time.

**WAL.** Reported as LSN bytes on every server involved (source and, for methods 4 and 4b, the fork): at the fork, and during the write test. It is excluded from every disk figure.

**Disk.** Two readings, both on the btrfs data disk:
- *Allocation*: used bytes of `btrfs filesystem df -b`, data and metadata (with system) separately, minus the disk usage of the extents behind every live cluster's `pg_wal` (`compsize -b`: each extent counted once, so a snapshot's WAL shared with its source counts once, and counted whole, so the unreferenced rest of a recycled WAL segment's old extents is excluded too). Read after `CHECKPOINT` on every live server, `sync` and `btrfs subvolume sync`, with the harness's held connection closed: a backend keeps open the WAL segment it last wrote to after a checkpoint has removed it, and btrfs keeps an open file's extents allocated (with `FILE_COPY` this held up to ~30 MB of WAL in the data figure, and growth and freed space disagreed). This covers every method, including space a copy method uses on the source's side.
- *Exclusive bytes*: `btrfs filesystem du` exclusive bytes of the fork's own data files, `pg_wal` excluded. Read at the fork and in series. They see data only, not metadata, while a reflink clone's cost at the fork is mostly metadata; that is why the allocation figure is read at the fork too.

Figures per idle unit: allocation and exclusive bytes at the fork; allocation growth from just before the fork to after a 60 s `pgbench -c4 -j4` write test on the fork; allocation freed when the fork is dropped. Data growth and data space freed must agree within the noise floor, or the checks fail. The reference that separates the fork from the filesystem: the same write test on the never-forked source (`source` rows), and how much its allocation grows. The difference between a fork's growth and the source's growth is what the fork adds; the source's growth is PostgreSQL rewriting pages on btrfs, which keeps a partly overwritten extent allocated until no part of it is referenced. Under load the source is written while the fork exists, so growth and freed space can differ; the difference is reported as `left_on_source` (space forking left behind on the source's side) and is not a failure.

*Noise floor.* Each idle unit takes two allocation readings, and two exclusive-byte readings, with nothing in between (`control` rows). The floor of each quantity (allocated data, allocated metadata, exclusive bytes, Neon storage) is the largest absolute control difference of the subject, and at least 1 MiB. `summary.md` prints it and prints any figure whose absolute value is below it as "below N". A disk figure below minus the floor fails the checks.

**Throughput.** `pgbench -n -c4 -j4 -T60` TPS of the write test on the fork, against the never-forked source in the same starting state.

**Source under load.** `pgbench -c4 -j4 -l` on the source; the fork starts after a 10 s ramp plus 1.5 times the method's idle median, and at least 6 s after the ramp, so that the reference window can be as long as a refusal (PostgreSQL waits 5 s for other sessions to leave before it refuses). From the per-transaction log: transactions completed and the slowest transaction in the fork window, against an equally long window just before it (after the ramp). Whether the fork was allowed (methods 2 and 3 are refused while sessions use the source: PostgreSQL's own message is recorded), how long it took, and whether it is one point in time (the four TPC-B balance sums are equal; method 4b is a non-atomic copy and its result is reported, not gated).

**Series.** Forks made one after another: fan (each from the source) and chain (each from the previous fork). Method 4 runs the fan twice: with every fork's server running, and with each fork's server stopped after its first answer. A series stops at its 100th fork or at a physical limit, and the stop is recorded with its calculation: disk, when `Free (estimated)` of `btrfs filesystem usage -b` is below 1.3 times the source database size (copying methods 1, 2 and 3c) plus a 3 GB reserve; memory, when `MemAvailable` in `/proc/meminfo` is below 700 MB with every fork running. There is no time cap. Each series runs 5 times. The first pass only forks and times; a second pass verifies forks 1, 2, 10 and the last one (in a chain, each against its parent fork), reads exclusive bytes summed over forks 1..k at k = 1, 10, 100 and the last, then drops the forks from the last to the first and reads the allocation at 100, 10, 1 and 0 forks remaining. The sum of exclusive bytes along a chain is a lower bound: a block that fork k shares with fork k+1 but no longer with the source is exclusive to neither and counted in neither.

**Verification.** A fork is complete when the exact row count of every table and the object count of every type equal its parent's. It is independent when a marker row written to the fork is not visible in the parent and the reverse. Idle units verify every fork, loaded units check the point-in-time sums, series verify the forks named above.

**Repetitions.** 5 of every unit and of every series. The checks fail when a metric has fewer than 5 values.

## Checks

`guest/check.py` fails a subject (and `run.sh` rejects it) when: a fork did not answer, under load or not, unless it was refused with PostgreSQL's own message; a write test printed no result; the run stopped (the guest log names the exception type and the lines of guest code it passed through, not its message, which can quote data); a `complete` or `independent` flag is 0, or a `consistent` flag outside method 4b; a series ended by anything other than its 100th fork or a stated physical limit; a metric has fewer than 5 values; a disk figure is below minus the noise floor; or an idle unit's data growth and the data space freed by the drop disagree by more than the floor (metadata growth is reported, not checked: the source's own btrfs trees grow with the writes and a drop does not give that back). `check.py --selftest` shows that each rule catches its bad case. `test.sh` proves the host side. It runs the full-run path of `run.sh` under `/bin/bash` (3.2 on macOS) on a committed copy of this directory, against stand-ins for `limactl` and `pmset` (`test-host/`), without a VM: a full run refuses to start, before the VM is touched, on battery, with an uncommitted change, with another `mf-*` machine running, and when `limactl list` fails; it is rejected, leaving accepted results in place, when another machine runs at a sample during the run or at the end, when a listing fails during the run, when the host slept (no further subject runs), when the sleep log cannot be read, when a result file holds a user name or the battery id, and with every reason when there are several; and all three subjects are accepted otherwise. With the VM (skipped by `test.sh --no-vm`), `--sizes "1gb 10gb"` and `--dump` reach the real guest intact, and a failed guest run leaves accepted results in place.

## Neon (method 5)

Upstream's local compose setup (neon commit `59e393aef35f`, Apache-2.0: `guest/neon/LICENSE`, `NOTICE`, `ORIGIN`, a notice in each changed file), run from images pinned by digest. Its storage lives on the same btrfs disk under `/mnt/data/neon`: pageserver layers, a local directory standing in for remote storage, and three safekeepers. Before each disk reading the pageserver must have flushed and uploaded every timeline involved up to the computes' WAL position (`disk_consistent_lsn` and `remote_consistent_lsn` in the timeline's status). The published pageserver has no checkpoint call (`PUT .../checkpoint` answers 400, "compiled without testing APIs"), so `pageserver.toml` sets `checkpoint_timeout = "1s"` and the reading waits for the flush, up to 600 s before the unit fails. Its disk figures are allocated bytes (`du`) of the branch's own files, reported per component and never summed: local layers, the remote stand-in, safekeepers. Dropping a branch deletes its timeline on the pageserver, waits until the pageserver answers 404 for it, and deletes it on each safekeeper, which otherwise keeps the timeline's WAL. Every unit branches a new source from the golden timeline and scans it, the same starting state as the other methods, and the never-forked Neon source (`neon_source`) is interleaved with the forks. Neon runs on every subject; a subject it could not run is a failed check with the reason. Its host ports that lie in Linux's ephemeral range (the broker, the main and source computes, and 55500-57999 for fork computes) are reserved with `net.ipv4.ip_local_reserved_ports`, so that an outgoing connection cannot hold one when docker binds it; a run that needs more fork ports than that stops.

Commands behind the statements above:
- PostgreSQL 17: `docker manifest inspect ghcr.io/neondatabase/compute-node-v{16,17,18}:latest` finds 16 and 17, not 18. The compute is PostgreSQL 17; all other methods run 18.
- Local remote storage: `docker pull quay.io/minio/minio:RELEASE.2022-10-20T00-55-09Z` (upstream's pin) fails with `401 Unauthorized`, and `docker pull minio/minio:RELEASE.2022-10-20T00-55-09Z` with `pull access denied`.

## Environment

Lima VM `mf-database-fork`: Ubuntu 24.04 arm64, `vz`, 4 CPUs, 4 GiB, a 20 GiB root disk and a 110 GiB sparse raw data disk (`mf-database-fork-data`), no host directory mounted. The data disk is btrfs (single data and metadata profiles) at `/mnt/data`; every method and the source run on it, so the figures are comparable. PostgreSQL 18 from PGDG; Docker from Ubuntu. NTP is off in the VM (`timedatectl set-ntp false`): Lima's host agent steps the guest clock to the host's whenever they differ by more than 100 ms, and with NTP on the guest also follows an NTP server, so the two corrections stepped the clock about every 30 s; with NTP off it follows the host alone. `CLOCK_MONOTONIC` timings are not stepped either way. Every run starts by stopping everything on the data disk, deleting every subvolume and file on it, and recording the result in `disk-after-clean.txt`. Tool versions are in `versions.txt`.

## Run

```
measurements/database-fork/run.sh --quick                     # results-quick/ (not committed)
measurements/database-fork/run.sh --quick --dump FILE         # the quick run with a real dump
measurements/database-fork/run.sh --dump FILE                 # full run: pgbench-1gb, pgbench-10gb, dump
measurements/database-fork/run.sh --sizes 1gb --no-dump       # one subject
measurements/database-fork/test.sh [--no-vm]                 # the host-side proofs
```

`run.sh` creates the VM and data disk when missing and installs what the guest needs, copies `guest/` in, and runs one subject at a time, detached in the VM, polling with a deadline (48 h for a full subject). A full run refuses to start on battery, with uncommitted changes in this directory, while another `mf-*` machine runs, or when `limactl list` or `git status` fails. Interrupting `run.sh` stops the guest run and the VM. For each subject, `run-info.txt` records start and end time, the commit, the number of uncommitted changes in this directory, a hash over the synced guest files, the host, the power source and battery line (without the battery's id) at start and end, `limactl list` at start and end, the sleep-log result, how many times the Lima time sync stepped the guest clock during the run (from the guest agent's journal), and in `vm-samples.txt` which other `mf-*` machines were running, sampled about every 30 s and at the end. A full run is made alone: a sample showing another `mf-*` machine running, or a sample whose listing failed, rejects it. A quick run records the samples and is not rejected for them; its timings are provisional when other machines ran. The host's sleep log (`pmset -g log`) is read every minute during the run and once at the end. A subject's output replaces `results/<subject>/` only when the guest run and its checks passed, the log showed no Sleep entry after the start, every read of the log succeeded, a full run ran alone, and no result file contains the host or guest user name or the battery's id; otherwise it goes to `rejected/` (not committed) and the accepted results stay as they were. The VM is stopped at the end.

## Not covered

- A filesystem that frees blocks one by one (XFS with reflink) would give other after-writes figures than btrfs; not measured.
- What a copy-on-write filesystem costs the source itself, against ext4 or XFS without reflink: write throughput and space of the never-forked source on btrfs are measured, the same on ext4 or XFS is not.
- Neon runs PostgreSQL 17, one pageserver, and a local directory in place of remote storage; network and object-store latency are not in its figures.
- PostgreSQL 16 and 17 for methods 1 to 4.
- One VM with 4 CPUs on a laptop SSD shared with other work.
