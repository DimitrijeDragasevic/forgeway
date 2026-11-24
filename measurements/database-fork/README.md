# database-fork

Question: how long from "fork this database" until the fork answers a query, how much extra disk does it use, and how do both change with the size of the data and the number of forks that already exist?

Status: the harness is complete and its `--quick` run passes. **No full run has been accepted yet, so `results/` does not exist and this README has no results table.** The table is added from `results/summary.md` when a full run has completed on a host that stayed awake and on mains power. Specification: `docs/plans/fork-replay-measurements.md`, slice 1.

## What is measured

Subject: PostgreSQL 18 (PGDG, arm64) loaded with `pgbench` data: scale 68 (about 1 GB, default) and scale 680 (about 10 GB, `--sizes "1gb 10gb"`).

| Method | Fork command |
|---|---|
| 1 | `createdb` + `pg_dump -Fc \| pg_restore` |
| 2 | `CREATE DATABASE ... TEMPLATE ... STRATEGY WAL_LOG` |
| 3 | `CREATE DATABASE ... TEMPLATE ... STRATEGY FILE_COPY` with `file_copy_method=clone` (btrfs reflink) |
| 3c | the same with `file_copy_method=copy`, a control for what the clone changes |
| 4 | `btrfs subvolume snapshot` of the live data directory, delete `postmaster.pid`, start a second server |
| 4b | `cp --reflink=always` of the live data directory (non-atomic), only in the load test |
| 5 | Neon from its published arm64 images: pageserver timeline branch plus a compute container on it |

For every method and size:

- **Time to first answer.** The clock starts before the fork command and stops at the first successful `SELECT aid FROM pgbench_accounts WHERE aid = 1` that returns the row. The same loop is used for every method.
- **Independence.** A marker row written to the fork is not visible in its source and the reverse; the fork holds every row. A failed check fails the run (`guest/check.py`).
- **Extra disk** at the fork and after 60 s of `pgbench -c4 -j4` writes on it. Sources: btrfs's own used-bytes counter (`btrfs filesystem usage`), minus the source's `pg_wal` pool, which is recycled and would swamp small forks; and, for the fork's own files, `btrfs filesystem du` total, exclusive and shared bytes. WAL written is reported separately. Neon has no shared-block accounting at the filesystem level: its figure is `du` of the pageserver directory and the three safekeepers, and the root filesystem delta is in the note column of the raw file.
- **Write throughput** of that `pgbench` run on the fresh fork against the source started from the same state.
- **Series.** 1st, 10th and 100th fork, as a fan (all from the source) and as a chain (each from the previous). Cheap methods run to 100. Copying methods (1, 2) stop at a 300 s cap or when the disk cannot hold another copy; the stopping reason is in the table. `--long` removes the time cap. Each series is a single sequence, so its spread is over the forks in a window, not over repeated sequences.
- **Fork while the source is being written to** (`pgbench -c4` running): whether the fork is allowed, how long it takes, and whether it is a consistent point in time (the four TPC-B balance sums are equal).

Every unit of work is repeated 5 times and reported as median, minimum and maximum. Repetitions are interleaved: repetition r runs every method and the source baseline once, starting one position further along than repetition r-1, after an unrecorded warm-up pass.

## Environment

Lima VM `mf-database-fork`: Ubuntu 24.04 arm64, `vz`, 4 CPUs, 4 GiB, 20 GiB root disk plus a 110 GiB sparse raw data disk attached as a second disk. No host directory is mounted. The data disk is formatted **btrfs** (single data and metadata profiles) and mounted at `/mnt/data`; all methods run on it, so the numbers are comparable. XFS with reflink was not used: btrfs gives atomic snapshots and the sharing accounting needed above. Versions of every tool, the host model, macOS and Lima versions and the host power source are written to `results/versions.txt`.

## Run

```
measurements/database-fork/run.sh --quick     # about 10 minutes, 320 MB, 1 repetition, results-quick/ (not committed)
measurements/database-fork/run.sh             # full run at 1 GB, results/
measurements/database-fork/run.sh --sizes "1gb 10gb"   # adds 10 GB (several hours)
```

`run.sh` creates the VM and disk when missing, installs PostgreSQL 18 and btrfs tools in it, copies `guest/` in, runs it detached, and brings the output back into a temporary directory. The output replaces `results/` only if `pmset -g log` shows no Sleep entry during the run (a paused VM invalidates timings; units that overlap a pause are also detected inside the VM and repeated). The VM is stopped at the end.

## What each method needs from the source (observed in the quick run, to be confirmed by the full run)

- 1: nothing; works with sessions connected and gives a consistent snapshot.
- 2 and 3: no other session connected to the source database. PostgreSQL waits 5 s and then refuses: `source database "bench" is being accessed by other users`.
- 4: the whole data directory, WAL included, on a snapshot-capable filesystem. The fork starts through crash recovery; `postmaster.pid` must be removed from the copy.
- 5: a source that already runs on Neon storage; the data is not forked from a plain PostgreSQL.

## Not covered

PostgreSQL 17 is what Neon's compute image offers; the other methods run 18. Neon runs with its pageserver remote storage on a local directory (MinIO images are no longer published) and one pageserver. Single VM, 4 CPUs, a laptop SSD shared with other work. No XFS comparison. Series are single sequences. Timings taken while other slices ran are provisional.
