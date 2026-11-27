# fork-filesystems: pgbench-1gb

Median (min-max, n) per configuration. Allocated figures are the measured filesystem's allocated blocks from before the fork, WAL excluded (it is on its own filesystem). README.md "Figures" defines each.

Every unit's write test is the same work: pgbench -t 30000 for each of 4 clients, 120000 transactions in all.

| figure | xfs | zfs8k | zfs128k | btrfs_snap | btrfs_reflink |
|---|---|---|---|---|---|
| fork: time to first answer (ms) | 82.2 (81.0-86.8, n=5) | 63.3 (59.6-66.1, n=5) | 58.8 (56.4-62.5, n=5) | 38.2 (34.0-50.0, n=5) | 295.2 (264.2-311.4, n=5) |
| fork: allocated at the fork (MiB) | 1.1 (1.1-1.1, n=5) | 0.9 (0.2-0.9, n=5) | 1.1 (1.0-1.1, n=5) | 0.6 (0.6-0.6, n=5) | 1.0 (1.0-1.0, n=5) |
| fork: allocated after the writes (MiB) | 738.5 (737.3-738.9, n=5) | 747.8 (747.6-748.7, n=5) | 1035.1 (1035.1-1035.3, n=5) | 752.7 (752.2-753.6, n=5) | 753.5 (752.8-754.8, n=5) |
| source never forked: allocated after the same writes (MiB) | 15.8 (15.8-15.8, n=5) | 17.1 (17.0-17.2, n=5) | 15.1 (14.4-16.3, n=5) | 752.9 (749.4-753.5, n=5) | 751.8 (750.0-753.4, n=5) |
| fork: exclusive bytes after the writes (MiB) | 735.8 (734.7-736.3, n=5) | 745.9 (745.2-746.3, n=5) | 1034.6 (1034.6-1034.7, n=5) | 735.1 (734.6-735.8, n=5) | 735.4 (734.7-736.3, n=5) |
| fork: freed by its drop (MiB) | 738.5 (737.3-738.9, n=5) | 748.2 (747.6-748.6, n=5) | 1035.1 (1035.1-1035.2, n=5) | 752.7 (752.1-753.6, n=5) | 753.5 (752.7-754.8, n=5) |
| fork: WAL filesystem allocated after the writes (MiB) | 759.9 (758.7-760.6, n=5) | 759.8 (759.0-760.1, n=5) | 760.1 (759.0-760.8, n=5) | 759.2 (758.7-760.0, n=5) | 759.5 (758.8-760.4, n=5) |
| fork: write test (tps) | 3190.1 (2688.4-5280.6, n=5) | 3484.4 (2007.4-4430.1, n=5) | 3487.6 (3185.0-3928.0, n=5) | 3842.5 (3227.7-3985.3, n=5) | 3111.1 (2620.5-3751.0, n=5) |
| source: write test (tps) | 5350.7 (3298.5-5986.4, n=5) | 4205.9 (3796.7-5309.3, n=5) | 4364.8 (3987.1-7526.3, n=5) | 6898.3 (6473.0-7999.8, n=5) | 5233.4 (4590.8-7373.2, n=5) |
| fork: write test, transactions (count) | 120000 (120000-120000, n=5) | 120000 (120000-120000, n=5) | 120000 (120000-120000, n=5) | 120000 (120000-120000, n=5) | 120000 (120000-120000, n=5) |
| source: write test, transactions (count) | 120000 (120000-120000, n=5) | 120000 (120000-120000, n=5) | 120000 (120000-120000, n=5) | 120000 (120000-120000, n=5) | 120000 (120000-120000, n=5) |
| fork: write test, elapsed (s) | 37.6 (22.7-44.6, n=5) | 34.4 (27.1-59.8, n=5) | 34.4 (30.6-37.7, n=5) | 31.2 (30.1-37.2, n=5) | 38.6 (32.0-45.8, n=5) |
| source: write test, elapsed (s) | 22.4 (20.1-36.4, n=5) | 28.5 (22.6-31.6, n=5) | 27.5 (16.0-30.1, n=5) | 17.4 (15.0-18.5, n=5) | 22.9 (16.3-26.1, n=5) |
| fork: WAL written by the write test (MiB) | 759.9 (758.7-760.5, n=5) | 759.7 (759.0-760.1, n=5) | 760.0 (758.9-760.8, n=5) | 759.2 (758.7-760.0, n=5) | 759.5 (758.7-760.4, n=5) |
| source: WAL written by the write test (MiB) | 759.6 (759.3-760.3, n=5) | 760.1 (757.9-761.3, n=5) | 760.0 (757.2-760.3, n=5) | 760.3 (758.4-760.5, n=5) | 759.3 (758.8-760.6, n=5) |
| fork's cost beyond the same writes on a source never forked: difference of the medians (MiB) | 722.7 | 730.6 | 1020.0 | -0.2 | 1.7 |
| fork: write tests with WAL at or above the checkpoint trigger | 0 of 5 | 0 of 5 | 0 of 5 | 0 of 5 | 0 of 5 |
| source: write tests with WAL at or above the checkpoint trigger | 0 of 5 | 0 of 5 | 0 of 5 | 0 of 5 | 0 of 5 |

btrfs_snap and btrfs_reflink are database-fork's two Btrfs cluster methods, measured here with the same write test as the others; database-fork's own Btrfs figures were taken with a timed write test and are not directly comparable (README.md "Comparing the filesystems").

Checkpoint trigger: 1040 MiB of WAL in a write test, from max_wal_size 2048 MiB and checkpoint_completion_target 0.9; a write test at or above it fails the run, since it may have had a checkpoint (README.md "Method").

Checks: 1 failed (checks.txt)
