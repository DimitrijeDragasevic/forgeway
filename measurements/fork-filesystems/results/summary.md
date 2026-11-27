# fork-filesystems: pgbench-1gb

Median (min-max, n) per configuration. Allocated figures are the measured filesystem's allocated blocks from before the fork, WAL excluded (it is on its own filesystem). On ZFS each allocated figure is, unit by unit, the sum of three parts with rows of their own: the datasets' used, the pool's own metadata and the blocks charged to no dataset. The pool's metadata moves between readings (its control bound is 2,097,152 bytes; this run's largest control move of it was 589,824), so one unit's figure can be off by such a move; a ZFS cost is read from the "by parts" rows, the sums of the three parts' medians (README.md "Which figure each claim uses"). README.md "Figures" defines each.

Every unit's write test is the same work: pgbench -t 30000 for each of 4 clients, 120000 transactions in all.

| figure | xfs | zfs8k | zfs128k | btrfs_snap | btrfs_reflink |
|---|---|---|---|---|---|
| fork: time to first answer (ms) | 83.3 (74.4-91.9, n=5) | 66.4 (61.8-70.5, n=5) | 60.5 (58.4-75.4, n=5) | 41.4 (34.8-46.0, n=5) | 304.9 (271.1-325.0, n=5) |
| fork: allocated at the fork (MiB) | 1.1 (1.1-1.1, n=5) | 0.8 (0.7-0.9, n=5) | 1.0 (1.0-1.1, n=5) | 0.6 (0.6-0.6, n=5) | 1.0 (1.0-1.0, n=5) |
| ZFS fork: datasets' used at the fork (KiB) | - | 664 (640-672, n=5) | 844 (828-844, n=5) | - | - |
| ZFS fork: pool's own metadata at the fork (KiB) | - | 60 (-84-132, n=5) | 96 (92-164, n=5) | - | - |
| ZFS fork: blocks charged to no dataset at the fork (KiB) | - | 128 (128-128, n=5) | 128 (128-128, n=5) | - | - |
| fork: allocated after the writes (MiB) | 738.4 (737.2-739.0, n=5) | 747.8 (747.0-748.9, n=5) | 1035.0 (1034.9-1035.2, n=5) | 752.6 (752.2-754.4, n=5) | 753.6 (752.3-755.4, n=5) |
| ZFS fork: datasets' used after the writes (MiB) | - | 745.6 (744.9-746.6, n=5) | 1034.7 (1034.7-1034.7, n=5) | - | - |
| ZFS fork: pool's own metadata after the writes (KiB) | - | 2276 (1452-2436, n=5) | 288 (212-464, n=5) | - | - |
| ZFS fork: blocks charged to no dataset after the writes (KiB) | - | 12 (12-12, n=5) | 12 (12-12, n=5) | - | - |
| source never forked: allocated after the same writes (MiB) | 15.8 (15.8-15.8, n=5) | 17.1 (16.9-17.3, n=5) | 15.2 (14.5-16.2, n=5) | 751.4 (751.3-753.4, n=5) | 750.9 (748.8-752.2, n=5) |
| ZFS source never forked: datasets' used after the same writes (MiB) | - | 15.9 (15.9-16.0, n=5) | 15.8 (15.8-15.9, n=5) | - | - |
| ZFS source never forked: pool's own metadata after the same writes (KiB) | - | 1164 (1032-1404, n=5) | -624 (-1344-396, n=5) | - | - |
| ZFS source never forked: blocks charged to no dataset after the same writes (KiB) | - | 0 (0-0, n=5) | 0 (0-0, n=5) | - | - |
| fork: exclusive bytes after the writes (MiB) | 735.7 (734.6-736.3, n=5) | 745.5 (744.8-746.5, n=5) | 1034.6 (1034.6-1034.6, n=5) | 735.2 (734.9-736.7, n=5) | 735.5 (734.8-737.0, n=5) |
| fork: freed by its drop (MiB) | 738.4 (737.2-739.0, n=5) | 747.7 (747.1-749.8, n=5) | 1035.1 (1035.0-1035.1, n=5) | 752.6 (752.2-754.4, n=5) | 753.6 (752.3-755.4, n=5) |
| ZFS fork: datasets' used freed by its drop (MiB) | - | 745.6 (744.9-746.6, n=5) | 1034.7 (1034.7-1034.7, n=5) | - | - |
| ZFS fork: pool's own metadata freed by its drop (KiB) | - | 2096 (2064-3252, n=5) | 260 (228-308, n=5) | - | - |
| ZFS fork: blocks charged to no dataset freed by its drop (KiB) | - | 128 (128-128, n=5) | 128 (128-128, n=5) | - | - |
| fork: allocated after the drop less before the fork (KiB) | 8 (8-8, n=5) | 72 (-1456-228, n=5) | -48 (-156-104, n=5) | 24 (24-40, n=5) | 24 (-24-24, n=5) |
| ZFS fork: datasets' used after the drop less before the fork (KiB) | - | 8 (8-16, n=5) | 8 (8-16, n=5) | - | - |
| ZFS fork: pool's own metadata after the drop less before the fork (KiB) | - | 180 (-1356-336, n=5) | 60 (-48-204, n=5) | - | - |
| ZFS fork: blocks charged to no dataset after the drop less before the fork (KiB) | - | -116 (-116--116, n=5) | -116 (-116--116, n=5) | - | - |
| fork: WAL filesystem allocated after the writes (MiB) | 759.9 (758.6-760.5, n=5) | 759.2 (758.8-760.4, n=5) | 759.6 (758.9-760.8, n=5) | 759.4 (759.0-760.9, n=5) | 759.7 (759.0-761.3, n=5) |
| fork: write test (tps) | 3510.5 (2241.4-4345.0, n=5) | 4585.5 (3700.9-5015.1, n=5) | 3785.4 (2846.6-5295.1, n=5) | 3630.2 (3416.4-4134.0, n=5) | 4009.4 (3536.5-4880.4, n=5) |
| source: write test (tps) | 5526.9 (4986.4-7102.7, n=5) | 6184.4 (5385.5-6964.6, n=5) | 4853.5 (4308.7-6591.8, n=5) | 5369.6 (5150.2-7747.1, n=5) | 6567.6 (4694.0-6937.2, n=5) |
| fork: write test, transactions (count) | 120000 (120000-120000, n=5) | 120000 (120000-120000, n=5) | 120000 (120000-120000, n=5) | 120000 (120000-120000, n=5) | 120000 (120000-120000, n=5) |
| source: write test, transactions (count) | 120000 (120000-120000, n=5) | 120000 (120000-120000, n=5) | 120000 (120000-120000, n=5) | 120000 (120000-120000, n=5) | 120000 (120000-120000, n=5) |
| fork: write test, elapsed (s) | 34.2 (27.6-53.5, n=5) | 26.2 (23.9-32.4, n=5) | 31.7 (22.7-42.2, n=5) | 33.1 (29.0-35.1, n=5) | 29.9 (24.6-33.9, n=5) |
| source: write test, elapsed (s) | 21.7 (16.9-24.1, n=5) | 19.4 (17.2-22.3, n=5) | 24.7 (18.2-27.9, n=5) | 22.4 (15.5-23.3, n=5) | 18.3 (17.3-25.6, n=5) |
| fork: WAL written by the write test (MiB) | 759.9 (758.6-760.4, n=5) | 759.2 (758.7-760.3, n=5) | 759.6 (758.8-760.8, n=5) | 759.4 (759.0-760.9, n=5) | 759.7 (759.0-761.2, n=5) |
| source: WAL written by the write test (MiB) | 759.2 (758.4-759.6, n=5) | 759.1 (758.7-760.2, n=5) | 759.7 (759.4-760.5, n=5) | 759.7 (759.1-760.3, n=5) | 759.3 (758.6-761.2, n=5) |
| fork's cost beyond the same writes on a source never forked: difference of the medians (MiB) | 722.7 | 730.7 | 1019.7 | 1.2 | 2.7 |
| ZFS fork: at the fork, by parts: the medians of its three parts' rows, summed (KiB) | - | 852 | 1068 | - | - |
| ZFS fork: after the writes, by parts: the medians of its three parts' rows, summed (MiB) | - | 747.8 | 1035.0 | - | - |
| ZFS source never forked: after the same writes, by parts: the medians of its three parts' rows, summed (MiB) | - | 17.1 | 15.2 | - | - |
| ZFS fork's cost beyond the same writes on a source never forked, by parts: difference of the sums (MiB) | - | 730.7 | 1019.7 | - | - |
| fork: write tests with WAL at or above the checkpoint trigger | 0 of 5 | 0 of 5 | 0 of 5 | 0 of 5 | 0 of 5 |
| source: write tests with WAL at or above the checkpoint trigger | 0 of 5 | 0 of 5 | 0 of 5 | 0 of 5 | 0 of 5 |

btrfs_snap and btrfs_reflink are database-fork's two Btrfs cluster methods, measured here with the same write test as the others; database-fork's own Btrfs figures were taken with a timed write test and are not directly comparable (README.md "Comparing the filesystems").

Checkpoint trigger: 1040 MiB of WAL in a write test, from max_wal_size 2048 MiB and checkpoint_completion_target 0.9; a write test at or above it fails the run, since it may have had a checkpoint (README.md "Method").

Checks: all passed
