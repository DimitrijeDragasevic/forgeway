# pgbench-1gb

Setup: autovacuum = off setting; db_bytes = 1074323983 bytes; tables = 5 count; data_checksums = on setting; server_version = 180007 version; golden_build_s = 4.0 s; neon autovacuum = off setting; neon db_bytes = 1074061312 bytes

Noise floor (largest control difference; a subject with a control above its bound fails): data 0 bytes (bound 16,384), meta 16,384 bytes (bound 65,536), excl 0 bytes (bound 16,384), neon 0 bytes (bound 16,384)

## Harness overhead: the first-answer poll against the source, no fork

| method | metric | n | median (min to max) |
|---|---|---|---|
| harness (no fork) | time_to_answer_ms | 20 | 0.9 ms (0.9 ms to 1.1 ms) |

## Idle source, checkpointed just before the fork

| method | metric | n | median (min to max) |
|---|---|---|---|
| source, never forked | alloc_data_after_writes_bytes | 5 | 1,056.0 MB (1,020.3 MB to 1,095.0 MB) |
| source, never forked | alloc_meta_after_writes_bytes | 5 | 39.5 MB (37.1 MB to 42.5 MB) |
| source, never forked | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| source, never forked | left_src_other_bytes | 5 | 1,055.7 MB (1,020.1 MB to 1,094.7 MB) |
| source, never forked | left_src_xact_bytes | 5 | 221,184 bytes (106,496 bytes to 311,296 bytes) |
| source, never forked | unacc_change_after_writes_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| source, never forked | wal_writes_bytes | 5 | 1,080.7 MB (1,042.8 MB to 1,221.2 MB) |
| source, never forked | write_tps | 5 | 4,337.24 (3,860.38 to 4,963.41) |
| source, never forked | write_xacts | 5 | 260,236 (231,640 to 297,813) |
| 1 pg_dump | pg_restore | alloc_data_after_writes_bytes | 5 | 2,123.4 MB (2,116.1 MB to 2,189.0 MB) |
| 1 pg_dump | pg_restore | alloc_data_at_fork_bytes | 5 | 1,074.9 MB (1,074.9 MB to 1,074.9 MB) |
| 1 pg_dump | pg_restore | alloc_data_freed_on_drop_bytes | 5 | 2,122.9 MB (2,115.6 MB to 2,188.5 MB) |
| 1 pg_dump | pg_restore | alloc_meta_after_writes_bytes | 5 | 39.9 MB (38.3 MB to 44.6 MB) |
| 1 pg_dump | pg_restore | alloc_meta_at_fork_bytes | 5 | 1.5 MB (1.4 MB to 1.6 MB) |
| 1 pg_dump | pg_restore | alloc_meta_freed_on_drop_bytes | 5 | 21.5 MB (20.8 MB to 22.9 MB) |
| 1 pg_dump | pg_restore | complete | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | excl_after_writes_bytes | 5 | 1,101.2 MB (1,100.4 MB to 1,104.9 MB) |
| 1 pg_dump | pg_restore | excl_at_fork_bytes | 5 | 1,074.7 MB (1,074.7 MB to 1,074.7 MB) |
| 1 pg_dump | pg_restore | fork_files_left | 5 | 0 (0 to 0) |
| 1 pg_dump | pg_restore | independent | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | left_src_other_bytes | 5 | 221,184 bytes (221,184 bytes to 221,184 bytes) |
| 1 pg_dump | pg_restore | left_src_xact_bytes | 5 | 286,720 bytes (98,304 bytes to 294,912 bytes) |
| 1 pg_dump | pg_restore | time_to_answer_ms | 5 | 4.65 s (4.61 s to 4.74 s) |
| 1 pg_dump | pg_restore | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | unacc_change_after_writes_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | unacc_change_at_fork_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | wal_at_fork_bytes | 5 | 873.3 MB (873.3 MB to 873.3 MB) |
| 1 pg_dump | pg_restore | wal_writes_bytes | 5 | 1,071.1 MB (1,054.6 MB to 1,325.8 MB) |
| 1 pg_dump | pg_restore | write_tps | 5 | 4,237.02 (4,019.21 to 5,199.27) |
| 1 pg_dump | pg_restore | write_xacts | 5 | 254,248 (241,165 to 311,963) |
| 2 TEMPLATE WAL_LOG | alloc_data_after_writes_bytes | 5 | 2,113.6 MB (2,014.4 MB to 2,137.5 MB) |
| 2 TEMPLATE WAL_LOG | alloc_data_at_fork_bytes | 5 | 1,074.5 MB (1,074.5 MB to 1,074.5 MB) |
| 2 TEMPLATE WAL_LOG | alloc_data_freed_on_drop_bytes | 5 | 2,113.4 MB (2,014.1 MB to 2,137.2 MB) |
| 2 TEMPLATE WAL_LOG | alloc_meta_after_writes_bytes | 5 | 40.0 MB (34.4 MB to 40.7 MB) |
| 2 TEMPLATE WAL_LOG | alloc_meta_at_fork_bytes | 5 | 1.5 MB (1.4 MB to 1.7 MB) |
| 2 TEMPLATE WAL_LOG | alloc_meta_freed_on_drop_bytes | 5 | 20.5 MB (17.8 MB to 21.0 MB) |
| 2 TEMPLATE WAL_LOG | complete | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | excl_after_writes_bytes | 5 | 1,101.8 MB (1,096.7 MB to 1,103.7 MB) |
| 2 TEMPLATE WAL_LOG | excl_at_fork_bytes | 5 | 1,074.5 MB (1,074.5 MB to 1,074.5 MB) |
| 2 TEMPLATE WAL_LOG | fork_files_left | 5 | 0 (0 to 0) |
| 2 TEMPLATE WAL_LOG | independent | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 2 TEMPLATE WAL_LOG | left_src_other_bytes | 5 | 73,728 bytes (73,728 bytes to 73,728 bytes) |
| 2 TEMPLATE WAL_LOG | left_src_xact_bytes | 5 | 270,336 bytes (81,920 bytes to 319,488 bytes) |
| 2 TEMPLATE WAL_LOG | time_to_answer_ms | 5 | 1.25 s (1.22 s to 1.28 s) |
| 2 TEMPLATE WAL_LOG | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 2 TEMPLATE WAL_LOG | unacc_change_after_writes_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 2 TEMPLATE WAL_LOG | unacc_change_at_fork_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 2 TEMPLATE WAL_LOG | wal_at_fork_bytes | 5 | 1,052.5 MB (1,052.5 MB to 1,052.5 MB) |
| 2 TEMPLATE WAL_LOG | wal_writes_bytes | 5 | 1,079.2 MB (968.5 MB to 1,112.5 MB) |
| 2 TEMPLATE WAL_LOG | write_tps | 5 | 4,331.14 (3,123.04 to 4,816.12) |
| 2 TEMPLATE WAL_LOG | write_xacts | 5 | 259,875 (187,396 to 288,973) |
| 3 TEMPLATE FILE_COPY clone | alloc_data_after_writes_bytes | 5 | 1,029.3 MB (885.8 MB to 1,076.8 MB) |
| 3 TEMPLATE FILE_COPY clone | alloc_data_at_fork_bytes | 5 | 16,384 bytes (16,384 bytes to 16,384 bytes) |
| 3 TEMPLATE FILE_COPY clone | alloc_data_freed_on_drop_bytes | 5 | 1,029.0 MB (885.6 MB to 1,076.6 MB) |
| 3 TEMPLATE FILE_COPY clone | alloc_meta_after_writes_bytes | 5 | 37.1 MB (29.3 MB to 40.3 MB) |
| 3 TEMPLATE FILE_COPY clone | alloc_meta_at_fork_bytes | 5 | 245,760 bytes (212,992 bytes to 262,144 bytes) |
| 3 TEMPLATE FILE_COPY clone | alloc_meta_freed_on_drop_bytes | 5 | 20.0 MB (15.7 MB to 21.9 MB) |
| 3 TEMPLATE FILE_COPY clone | complete | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | excl_after_writes_bytes | 5 | 980.3 MB (864.5 MB to 1,023.2 MB) |
| 3 TEMPLATE FILE_COPY clone | excl_at_fork_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | fork_files_left | 5 | 0 (0 to 0) |
| 3 TEMPLATE FILE_COPY clone | independent | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | left_src_other_bytes | 5 | 73,728 bytes (73,728 bytes to 73,728 bytes) |
| 3 TEMPLATE FILE_COPY clone | left_src_xact_bytes | 5 | 163,840 bytes (147,456 bytes to 237,568 bytes) |
| 3 TEMPLATE FILE_COPY clone | time_to_answer_ms | 5 | 66.7 ms (61.8 ms to 72.4 ms) |
| 3 TEMPLATE FILE_COPY clone | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | unacc_change_after_writes_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | unacc_change_at_fork_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | wal_at_fork_bytes | 5 | 10,176 bytes (10,176 bytes to 10,176 bytes) |
| 3 TEMPLATE FILE_COPY clone | wal_writes_bytes | 5 | 1,046.8 MB (903.9 MB to 1,107.3 MB) |
| 3 TEMPLATE FILE_COPY clone | write_tps | 5 | 3,907.7 (2,636.59 to 4,717.28) |
| 3 TEMPLATE FILE_COPY clone | write_xacts | 5 | 234,476 (158,194 to 283,044) |
| 3c TEMPLATE FILE_COPY copy | alloc_data_after_writes_bytes | 5 | 1,970.4 MB (1,871.5 MB to 2,042.6 MB) |
| 3c TEMPLATE FILE_COPY copy | alloc_data_at_fork_bytes | 5 | 1,074.5 MB (1,074.5 MB to 1,074.5 MB) |
| 3c TEMPLATE FILE_COPY copy | alloc_data_freed_on_drop_bytes | 5 | 1,970.3 MB (1,871.3 MB to 2,042.2 MB) |
| 3c TEMPLATE FILE_COPY copy | alloc_meta_after_writes_bytes | 5 | 35.9 MB (29.2 MB to 39.5 MB) |
| 3c TEMPLATE FILE_COPY copy | alloc_meta_at_fork_bytes | 5 | 1.4 MB (1.4 MB to 1.4 MB) |
| 3c TEMPLATE FILE_COPY copy | alloc_meta_freed_on_drop_bytes | 5 | 19.3 MB (15.4 MB to 20.8 MB) |
| 3c TEMPLATE FILE_COPY copy | complete | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | excl_after_writes_bytes | 5 | 1,097.8 MB (1,093.9 MB to 1,101.7 MB) |
| 3c TEMPLATE FILE_COPY copy | excl_at_fork_bytes | 5 | 1,074.5 MB (1,074.5 MB to 1,074.5 MB) |
| 3c TEMPLATE FILE_COPY copy | fork_files_left | 5 | 0 (0 to 0) |
| 3c TEMPLATE FILE_COPY copy | independent | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3c TEMPLATE FILE_COPY copy | left_src_other_bytes | 5 | 73,728 bytes (73,728 bytes to 73,728 bytes) |
| 3c TEMPLATE FILE_COPY copy | left_src_xact_bytes | 5 | 262,144 bytes (81,920 bytes to 311,296 bytes) |
| 3c TEMPLATE FILE_COPY copy | time_to_answer_ms | 5 | 593.6 ms (580.6 ms to 611.9 ms) |
| 3c TEMPLATE FILE_COPY copy | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3c TEMPLATE FILE_COPY copy | unacc_change_after_writes_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3c TEMPLATE FILE_COPY copy | unacc_change_at_fork_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3c TEMPLATE FILE_COPY copy | wal_at_fork_bytes | 5 | 10,176 bytes (10,176 bytes to 10,176 bytes) |
| 3c TEMPLATE FILE_COPY copy | wal_writes_bytes | 5 | 994.3 MB (892.9 MB to 1,076.7 MB) |
| 3c TEMPLATE FILE_COPY copy | write_tps | 5 | 3,368.07 (2,567.35 to 4,294.97) |
| 3c TEMPLATE FILE_COPY copy | write_xacts | 5 | 202,085 (154,038 to 257,707) |
| 4 btrfs snapshot | alloc_data_after_writes_bytes | 5 | 1,063.5 MB (1,041.6 MB to 1,096.5 MB) |
| 4 btrfs snapshot | alloc_data_at_fork_bytes | 5 | 401,408 bytes (401,408 bytes to 401,408 bytes) |
| 4 btrfs snapshot | alloc_data_freed_on_drop_bytes | 5 | 1,063.4 MB (1,041.5 MB to 1,096.5 MB) |
| 4 btrfs snapshot | alloc_meta_after_writes_bytes | 5 | 40.6 MB (38.8 MB to 44.2 MB) |
| 4 btrfs snapshot | alloc_meta_at_fork_bytes | 5 | 212,992 bytes (212,992 bytes to 262,144 bytes) |
| 4 btrfs snapshot | alloc_meta_freed_on_drop_bytes | 5 | 40.5 MB (38.7 MB to 44.1 MB) |
| 4 btrfs snapshot | complete | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | excl_after_writes_bytes | 5 | 1,009.9 MB (993.1 MB to 1,034.6 MB) |
| 4 btrfs snapshot | excl_at_fork_bytes | 5 | 401,408 bytes (401,408 bytes to 401,408 bytes) |
| 4 btrfs snapshot | fork_files_left | 5 | 0 (0 to 0) |
| 4 btrfs snapshot | independent | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | left_src_other_bytes | 5 | 57,344 bytes (57,344 bytes to 57,344 bytes) |
| 4 btrfs snapshot | left_src_xact_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | time_to_answer_ms | 5 | 29.1 ms (28.6 ms to 29.7 ms) |
| 4 btrfs snapshot | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | unacc_change_after_writes_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | unacc_change_at_fork_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | wal_at_fork_bytes | 5 | 120 bytes (120 bytes to 120 bytes) |
| 4 btrfs snapshot | wal_writes_bytes | 5 | 1,087.4 MB (1,063.6 MB to 1,248.3 MB) |
| 4 btrfs snapshot | write_tps | 5 | 4,434.88 (4,112.58 to 5,023.49) |
| 4 btrfs snapshot | write_xacts | 5 | 266,112 (246,756 to 301,420) |
| 5 Neon branch | complete | 5 | 1 (1 to 1) |
| 5 Neon branch | independent | 5 | 1 (1 to 1) |
| 5 Neon branch | neon_local_after_writes_bytes | 5 | 316.7 MB (311.5 MB to 316.9 MB) |
| 5 Neon branch | neon_local_at_fork_bytes | 5 | 118,784 bytes (110,592 bytes to 118,784 bytes) |
| 5 Neon branch | neon_local_freed_on_drop_bytes | 5 | 316.7 MB (311.5 MB to 316.9 MB) |
| 5 Neon branch | neon_remote_after_writes_bytes | 5 | 627.9 MB (617.9 MB to 628.6 MB) |
| 5 Neon branch | neon_remote_at_fork_bytes | 5 | 118,784 bytes (110,592 bytes to 118,784 bytes) |
| 5 Neon branch | neon_remote_freed_on_drop_bytes | 5 | 627.9 MB (617.9 MB to 628.6 MB) |
| 5 Neon branch | neon_safekeeper_after_writes_bytes | 5 | 956.1 MB (940.9 MB to 956.7 MB) |
| 5 Neon branch | neon_safekeeper_at_fork_bytes | 5 | 36.6 MB (36.6 MB to 36.6 MB) |
| 5 Neon branch | neon_safekeeper_freed_on_drop_bytes | 5 | 956.1 MB (940.9 MB to 956.7 MB) |
| 5 Neon branch | time_to_answer_ms | 5 | 226.8 ms (223.3 ms to 287.8 ms) |
| 5 Neon branch | wal_at_fork_bytes | 5 | 34,104 bytes (23,248 bytes to 34,104 bytes) |
| 5 Neon branch | wal_writes_bytes | 5 | 306.4 MB (301.3 MB to 306.6 MB) |
| 5 Neon branch | write_tps | 5 | 422.883 (414.291 to 425.024) |
| 5 Neon branch | write_xacts | 5 | 25,373 (24,858 to 25,502) |
| 5 Neon source, never forked | wal_writes_bytes | 5 | 304.0 MB (256.6 MB to 306.5 MB) |
| 5 Neon source, never forked | write_tps | 5 | 421.378 (336.151 to 422.78) |
| 5 Neon source, never forked | write_xacts | 5 | 25,283 (20,168 to 25,367) |

## Idle source with unflushed changes, no session connected

| method | metric | n | median (min to max) |
|---|---|---|---|
| 1 pg_dump | pg_restore | complete | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | independent | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | time_to_answer_ms | 5 | 6.20 s (6.15 s to 6.37 s) |
| 1 pg_dump | pg_restore | wal_at_fork_bytes | 5 | 1,696.8 MB (1,689.4 MB to 1,738.2 MB) |
| 2 TEMPLATE WAL_LOG | complete | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | independent | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | time_to_answer_ms | 5 | 1.80 s (1.77 s to 2.32 s) |
| 2 TEMPLATE WAL_LOG | wal_at_fork_bytes | 5 | 1,061.4 MB (1,060.5 MB to 1,061.8 MB) |
| 3 TEMPLATE FILE_COPY clone | complete | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | independent | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | time_to_answer_ms | 5 | 629.6 ms (501.6 ms to 664.4 ms) |
| 3 TEMPLATE FILE_COPY clone | wal_at_fork_bytes | 5 | 10,176 bytes (10,176 bytes to 10,200 bytes) |
| 3c TEMPLATE FILE_COPY copy | complete | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | independent | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | time_to_answer_ms | 5 | 1.25 s (1.02 s to 1.37 s) |
| 3c TEMPLATE FILE_COPY copy | wal_at_fork_bytes | 5 | 10,176 bytes (10,176 bytes to 10,200 bytes) |
| 4 btrfs snapshot | complete | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | independent | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | time_to_answer_ms | 5 | 1.18 s (1.07 s to 1.48 s) |
| 4 btrfs snapshot | wal_at_fork_bytes | 5 | 120 bytes (120 bytes to 120 bytes) |
| 5 Neon branch | complete | 5 | 1 (1 to 1) |
| 5 Neon branch | independent | 5 | 1 (1 to 1) |
| 5 Neon branch | time_to_answer_ms | 5 | 277.0 ms (250.2 ms to 287.9 ms) |
| 5 Neon branch | wal_at_fork_bytes | 5 | 39,008 bytes (34,104 bytes to 51,144 bytes) |

## Control: source not scanned before the fork (one repetition)

| method | metric | n | median (min to max) |
|---|---|---|---|
| 1 pg_dump | pg_restore | complete | 1 | 1 |
| 1 pg_dump | pg_restore | independent | 1 | 1 |
| 1 pg_dump | pg_restore | time_to_answer_ms | 1 | 4.62 s |
| 1 pg_dump | pg_restore | wal_at_fork_bytes | 1 | 873.3 MB |
| 2 TEMPLATE WAL_LOG | complete | 1 | 1 |
| 2 TEMPLATE WAL_LOG | independent | 1 | 1 |
| 2 TEMPLATE WAL_LOG | time_to_answer_ms | 1 | 1.17 s |
| 2 TEMPLATE WAL_LOG | wal_at_fork_bytes | 1 | 1,052.5 MB |
| 3 TEMPLATE FILE_COPY clone | complete | 1 | 1 |
| 3 TEMPLATE FILE_COPY clone | independent | 1 | 1 |
| 3 TEMPLATE FILE_COPY clone | time_to_answer_ms | 1 | 63.9 ms |
| 3 TEMPLATE FILE_COPY clone | wal_at_fork_bytes | 1 | 10,176 bytes |
| 3c TEMPLATE FILE_COPY copy | complete | 1 | 1 |
| 3c TEMPLATE FILE_COPY copy | independent | 1 | 1 |
| 3c TEMPLATE FILE_COPY copy | time_to_answer_ms | 1 | 565.4 ms |
| 3c TEMPLATE FILE_COPY copy | wal_at_fork_bytes | 1 | 10,176 bytes |
| 4 btrfs snapshot | complete | 1 | 1 |
| 4 btrfs snapshot | independent | 1 | 1 |
| 4 btrfs snapshot | time_to_answer_ms | 1 | 29.8 ms |
| 4 btrfs snapshot | wal_at_fork_bytes | 1 | 120 bytes |

## Controls: two readings with nothing in between

| method | metric | n | median (min to max) |
|---|---|---|---|
| source, never forked | alloc_data_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| source, never forked | alloc_meta_control_bytes | 5 | below 16,384 bytes (below 16,384 bytes to below 16,384 bytes) |
| source, never forked | unacc_change_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | alloc_data_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | alloc_meta_control_bytes | 5 | below 16,384 bytes (-16,384 bytes to below 16,384 bytes) |
| 1 pg_dump | pg_restore | control_excl_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | unacc_change_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 2 TEMPLATE WAL_LOG | alloc_data_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 2 TEMPLATE WAL_LOG | alloc_meta_control_bytes | 5 | below 16,384 bytes (below 16,384 bytes to below 16,384 bytes) |
| 2 TEMPLATE WAL_LOG | control_excl_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 2 TEMPLATE WAL_LOG | unacc_change_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | alloc_data_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | alloc_meta_control_bytes | 5 | below 16,384 bytes (below 16,384 bytes to below 16,384 bytes) |
| 3 TEMPLATE FILE_COPY clone | control_excl_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | unacc_change_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3c TEMPLATE FILE_COPY copy | alloc_data_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3c TEMPLATE FILE_COPY copy | alloc_meta_control_bytes | 5 | below 16,384 bytes (below 16,384 bytes to below 16,384 bytes) |
| 3c TEMPLATE FILE_COPY copy | control_excl_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3c TEMPLATE FILE_COPY copy | unacc_change_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | alloc_data_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | alloc_meta_control_bytes | 5 | below 16,384 bytes (below 16,384 bytes to below 16,384 bytes) |
| 4 btrfs snapshot | control_excl_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | unacc_change_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 5 Neon branch | neon_local_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 5 Neon branch | neon_remote_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 5 Neon branch | neon_safekeeper_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |

## Source under load (pgbench -c4 -j4 running during the fork)

| method | metric | n | median (min to max) |
|---|---|---|---|
| 1 pg_dump | pg_restore | alloc_data_after_load_bytes | 5 | 2,210.7 MB (2,205.4 MB to 2,220.5 MB) |
| 1 pg_dump | pg_restore | alloc_data_freed_on_drop_bytes | 5 | 1,079.9 MB (1,079.8 MB to 1,080.0 MB) |
| 1 pg_dump | pg_restore | alloc_data_left_on_source_bytes | 5 | 1,130.7 MB (1,125.7 MB to 1,140.6 MB) |
| 1 pg_dump | pg_restore | alloc_meta_after_load_bytes | 5 | 33.3 MB (33.1 MB to 34.3 MB) |
| 1 pg_dump | pg_restore | alloc_meta_freed_on_drop_bytes | 5 | 1.4 MB (1.3 MB to 1.5 MB) |
| 1 pg_dump | pg_restore | alloc_meta_left_on_source_bytes | 5 | 31.9 MB (31.7 MB to 32.8 MB) |
| 1 pg_dump | pg_restore | consistent | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | left_src_other_bytes | 5 | 1,130.6 MB (1,125.4 MB to 1,140.5 MB) |
| 1 pg_dump | pg_restore | left_src_xact_bytes | 5 | 90,112 bytes (73,728 bytes to 303,104 bytes) |
| 1 pg_dump | pg_restore | src_max_latency_ref_ms | 5 | 53.4 ms (13.6 ms to 67.6 ms) |
| 1 pg_dump | pg_restore | src_max_latency_window_ms | 5 | 195.6 ms (146.1 ms to 248.3 ms) |
| 1 pg_dump | pg_restore | src_ref_window_ms | 5 | 5.76 s (5.63 s to 6.13 s) |
| 1 pg_dump | pg_restore | src_tps_ref | 5 | 4,751.2 (4,299.1 to 4,983.5) |
| 1 pg_dump | pg_restore | src_tps_window | 5 | 1,703.7 (930.1 to 1,752.9) |
| 1 pg_dump | pg_restore | src_window_ms | 5 | 5.76 s (5.63 s to 6.13 s) |
| 1 pg_dump | pg_restore | time_to_answer_ms | 5 | 5.76 s (5.63 s to 6.13 s) |
| 1 pg_dump | pg_restore | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | wal_fork_start_to_load_end_bytes | 5 | 2,385.3 MB (2,357.7 MB to 2,401.1 MB) |
| 2 TEMPLATE WAL_LOG | refused | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | src_max_latency_ref_ms | 5 | 21.7 ms (5.6 ms to 50.4 ms) |
| 2 TEMPLATE WAL_LOG | src_max_latency_window_ms | 5 | 53.1 ms (7.2 ms to 55.1 ms) |
| 2 TEMPLATE WAL_LOG | src_ref_window_ms | 5 | 5.01 s (5.00 s to 5.01 s) |
| 2 TEMPLATE WAL_LOG | src_tps_ref | 5 | 4,973 (3,753.3 to 4,987.9) |
| 2 TEMPLATE WAL_LOG | src_tps_window | 5 | 3,927 (3,622.7 to 4,955.8) |
| 2 TEMPLATE WAL_LOG | src_window_ms | 5 | 5.01 s (5.00 s to 5.01 s) |
| 3 TEMPLATE FILE_COPY clone | refused | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | src_max_latency_ref_ms | 5 | 18.5 ms (3.2 ms to 27.0 ms) |
| 3 TEMPLATE FILE_COPY clone | src_max_latency_window_ms | 5 | 43.3 ms (27.5 ms to 61.1 ms) |
| 3 TEMPLATE FILE_COPY clone | src_ref_window_ms | 5 | 5.01 s (5.00 s to 5.01 s) |
| 3 TEMPLATE FILE_COPY clone | src_tps_ref | 5 | 4,930 (3,831.4 to 5,093.5) |
| 3 TEMPLATE FILE_COPY clone | src_tps_window | 5 | 3,942.2 (3,885.6 to 5,027.3) |
| 3 TEMPLATE FILE_COPY clone | src_window_ms | 5 | 5.01 s (5.00 s to 5.01 s) |
| 4 btrfs snapshot | alloc_data_after_load_bytes | 5 | 1,543.4 MB (1,365.4 MB to 1,570.7 MB) |
| 4 btrfs snapshot | alloc_data_freed_on_drop_bytes | 5 | 630.9 MB (543.7 MB to 645.6 MB) |
| 4 btrfs snapshot | alloc_data_left_on_source_bytes | 5 | 911.5 MB (821.7 MB to 925.1 MB) |
| 4 btrfs snapshot | alloc_meta_after_load_bytes | 5 | 40.4 MB (36.5 MB to 41.4 MB) |
| 4 btrfs snapshot | alloc_meta_freed_on_drop_bytes | 5 | 8.8 MB (8.3 MB to 8.9 MB) |
| 4 btrfs snapshot | alloc_meta_left_on_source_bytes | 5 | 32.0 MB (27.6 MB to 32.7 MB) |
| 4 btrfs snapshot | consistent | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | left_src_other_bytes | 5 | 911.3 MB (821.6 MB to 924.9 MB) |
| 4 btrfs snapshot | left_src_xact_bytes | 5 | 204,800 bytes (40,960 bytes to 221,184 bytes) |
| 4 btrfs snapshot | src_max_latency_ref_ms | 5 | 24.6 ms (4.0 ms to 25.7 ms) |
| 4 btrfs snapshot | src_max_latency_window_ms | 5 | 62.5 ms (51.1 ms to 88.2 ms) |
| 4 btrfs snapshot | src_ref_window_ms | 5 | 2.03 s (1.34 s to 2.22 s) |
| 4 btrfs snapshot | src_tps_ref | 5 | 4,184.9 (3,878.7 to 5,087.8) |
| 4 btrfs snapshot | src_tps_window | 5 | 1,879.4 (1,165.3 to 2,336) |
| 4 btrfs snapshot | src_window_ms | 5 | 2.03 s (1.34 s to 2.22 s) |
| 4 btrfs snapshot | time_to_answer_ms | 5 | 2.03 s (1.34 s to 2.22 s) |
| 4 btrfs snapshot | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | wal_fork_start_to_load_end_bytes | 5 | 294.4 MB (273.0 MB to 301.1 MB) |
| 4b cp --reflink, live | alloc_data_after_load_bytes | 5 | 1,503.3 MB (1,431.7 MB to 1,578.3 MB) |
| 4b cp --reflink, live | alloc_data_freed_on_drop_bytes | 5 | 631.6 MB (592.4 MB to 651.5 MB) |
| 4b cp --reflink, live | alloc_data_left_on_source_bytes | 5 | 871.7 MB (839.2 MB to 926.8 MB) |
| 4b cp --reflink, live | alloc_meta_after_load_bytes | 5 | 41.8 MB (40.1 MB to 45.3 MB) |
| 4b cp --reflink, live | alloc_meta_freed_on_drop_bytes | 5 | 11.3 MB (11.0 MB to 11.4 MB) |
| 4b cp --reflink, live | alloc_meta_left_on_source_bytes | 5 | 30.5 MB (28.7 MB to 34.2 MB) |
| 4b cp --reflink, live | consistent | 5 | 1 (1 to 1) |
| 4b cp --reflink, live | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4b cp --reflink, live | left_src_other_bytes | 5 | 871.6 MB (839.2 MB to 926.5 MB) |
| 4b cp --reflink, live | left_src_xact_bytes | 5 | 122,880 bytes (65,536 bytes to 212,992 bytes) |
| 4b cp --reflink, live | src_max_latency_ref_ms | 5 | 17.9 ms (4.1 ms to 27.5 ms) |
| 4b cp --reflink, live | src_max_latency_window_ms | 5 | 110.7 ms (83.7 ms to 114.1 ms) |
| 4b cp --reflink, live | src_ref_window_ms | 5 | 2.94 s (2.70 s to 3.15 s) |
| 4b cp --reflink, live | src_tps_ref | 5 | 4,686.2 (3,667.5 to 5,159.3) |
| 4b cp --reflink, live | src_tps_window | 5 | 1,950.6 (1,785.6 to 2,542.9) |
| 4b cp --reflink, live | src_window_ms | 5 | 2.94 s (2.70 s to 3.15 s) |
| 4b cp --reflink, live | time_to_answer_ms | 5 | 2.94 s (2.70 s to 3.15 s) |
| 4b cp --reflink, live | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4b cp --reflink, live | wal_fork_start_to_load_end_bytes | 5 | 253.9 MB (248.5 MB to 293.6 MB) |
| 5 Neon branch | consistent | 5 | 1 (1 to 1) |
| 5 Neon branch | src_max_latency_ref_ms | 5 | 20.2 ms (16.8 ms to 23.1 ms) |
| 5 Neon branch | src_max_latency_window_ms | 5 | 36.3 ms (27.7 ms to 40.7 ms) |
| 5 Neon branch | src_ref_window_ms | 5 | 316.6 ms (290.6 ms to 353.4 ms) |
| 5 Neon branch | src_tps_ref | 5 | 435.9 (403.1 to 455.9) |
| 5 Neon branch | src_tps_window | 5 | 423.3 (375.9 to 449.9) |
| 5 Neon branch | src_window_ms | 5 | 316.6 ms (290.6 ms to 353.4 ms) |
| 5 Neon branch | time_to_answer_ms | 5 | 316.6 ms (290.6 ms to 353.4 ms) |
| 5 Neon branch | wal_fork_start_to_load_end_bytes | 5 | 103.5 MB (101.8 MB to 105.1 MB) |

## Source under the same load with no fork, windows placed as by the loaded unit of the same repetition

| method | metric | n | median (min to max) |
|---|---|---|---|
| 1 pg_dump | pg_restore | src_max_latency_ref_ms | 5 | 17.3 ms (9.2 ms to 30.4 ms) |
| 1 pg_dump | pg_restore | src_max_latency_window_ms | 5 | 59.0 ms (8.8 ms to 72.0 ms) |
| 1 pg_dump | pg_restore | src_ref_window_ms | 5 | 5.76 s (5.63 s to 6.13 s) |
| 1 pg_dump | pg_restore | src_tps_ref | 5 | 4,641.3 (1,791.5 to 5,031.4) |
| 1 pg_dump | pg_restore | src_tps_window | 5 | 5,064.4 (1,814.9 to 5,150) |
| 1 pg_dump | pg_restore | src_window_ms | 5 | 5.76 s (5.63 s to 6.13 s) |
| 2 TEMPLATE WAL_LOG | src_max_latency_ref_ms | 5 | 17.3 ms (9.1 ms to 30.4 ms) |
| 2 TEMPLATE WAL_LOG | src_max_latency_window_ms | 5 | 59.0 ms (9.2 ms to 72.0 ms) |
| 2 TEMPLATE WAL_LOG | src_ref_window_ms | 5 | 5.01 s (5.00 s to 5.01 s) |
| 2 TEMPLATE WAL_LOG | src_tps_ref | 5 | 4,655.2 (1,798.8 to 5,037.1) |
| 2 TEMPLATE WAL_LOG | src_tps_window | 5 | 4,909.8 (1,792.2 to 5,134.2) |
| 2 TEMPLATE WAL_LOG | src_window_ms | 5 | 5.01 s (5.00 s to 5.01 s) |
| 3 TEMPLATE FILE_COPY clone | src_max_latency_ref_ms | 5 | 17.3 ms (9.1 ms to 30.4 ms) |
| 3 TEMPLATE FILE_COPY clone | src_max_latency_window_ms | 5 | 59.0 ms (9.2 ms to 72.0 ms) |
| 3 TEMPLATE FILE_COPY clone | src_ref_window_ms | 5 | 5.01 s (5.00 s to 5.01 s) |
| 3 TEMPLATE FILE_COPY clone | src_tps_ref | 5 | 4,655 (1,799.2 to 5,037) |
| 3 TEMPLATE FILE_COPY clone | src_tps_window | 5 | 4,909.6 (1,792.6 to 5,133.9) |
| 3 TEMPLATE FILE_COPY clone | src_window_ms | 5 | 5.01 s (5.00 s to 5.01 s) |
| 4 btrfs snapshot | src_max_latency_ref_ms | 5 | 17.1 ms (8.3 ms to 30.4 ms) |
| 4 btrfs snapshot | src_max_latency_window_ms | 5 | 5.4 ms (3.8 ms to 72.0 ms) |
| 4 btrfs snapshot | src_ref_window_ms | 5 | 2.03 s (1.34 s to 2.22 s) |
| 4 btrfs snapshot | src_tps_ref | 5 | 4,545.3 (1,811.4 to 5,063.1) |
| 4 btrfs snapshot | src_tps_window | 5 | 4,590.2 (1,772.7 to 4,960.2) |
| 4 btrfs snapshot | src_window_ms | 5 | 2.03 s (1.34 s to 2.22 s) |
| 4b cp --reflink, live | src_max_latency_ref_ms | 5 | 17.3 ms (9.0 ms to 30.4 ms) |
| 4b cp --reflink, live | src_max_latency_window_ms | 5 | 59.0 ms (5.4 ms to 72.0 ms) |
| 4b cp --reflink, live | src_ref_window_ms | 5 | 2.94 s (2.70 s to 3.15 s) |
| 4b cp --reflink, live | src_tps_ref | 5 | 4,568.1 (1,810.3 to 5,051.3) |
| 4b cp --reflink, live | src_tps_window | 5 | 4,853.1 (1,786.5 to 4,979.9) |
| 4b cp --reflink, live | src_window_ms | 5 | 2.94 s (2.70 s to 3.15 s) |
| 5 Neon branch | src_max_latency_ref_ms | 5 | 19.2 ms (16.5 ms to 25.2 ms) |
| 5 Neon branch | src_max_latency_window_ms | 5 | 17.8 ms (15.0 ms to 22.1 ms) |
| 5 Neon branch | src_ref_window_ms | 5 | 316.6 ms (290.6 ms to 353.4 ms) |
| 5 Neon branch | src_tps_ref | 5 | 413.8 (409.6 to 427.4) |
| 5 Neon branch | src_tps_window | 5 | 427.2 (400 to 454.3) |
| 5 Neon branch | src_window_ms | 5 | 316.6 ms (290.6 ms to 353.4 ms) |

Readings with removed WAL segments still open (held_wal_segments): 4 of 482 readings; 4 of them counted bytes of them as WAL (held_wal_bytes), largest 16,785,408 bytes. Their metadata is not adjusted: a metadata figure built from such a reading is within +- the sum of its two readings' bounds (held_wal_meta_bound_<figure>_bytes), not exact: 3 figures, largest 98,304 bytes

## Left in the source cluster by an idle unit, beside the transactions of its write test

Allocated after the drop minus before the fork, WAL excluded (left_src_*), with the write test's transactions; median (min to max) over the repetitions, in bytes.

| method | n | transaction status (left_src_xact) | rest of the source (left_src_other) | write-test transactions | transaction status per write-test transaction |
|---|---|---|---|---|---|
| source, never forked | 5 | 221,184 (106,496 to 311,296) | 1,055,670,272 (1,020,108,800 to 1,094,746,112) | 260,236 (231,640 to 297,813) | 0.85 (0.39 to 1.20) |
| 1 pg_dump | pg_restore | 5 | 286,720 (98,304 to 294,912) | 221,184 (221,184 to 221,184) | 254,248 (241,165 to 311,963) | 1.02 (0.37 to 1.16) |
| 2 TEMPLATE WAL_LOG | 5 | 270,336 (81,920 to 319,488) | 73,728 (73,728 to 73,728) | 259,875 (187,396 to 288,973) | 1.09 (0.31 to 1.44) |
| 3 TEMPLATE FILE_COPY clone | 5 | 163,840 (147,456 to 237,568) | 73,728 (73,728 to 73,728) | 234,476 (158,194 to 283,044) | 0.91 (0.55 to 0.99) |
| 3c TEMPLATE FILE_COPY copy | 5 | 262,144 (81,920 to 311,296) | 73,728 (73,728 to 73,728) | 202,085 (154,038 to 257,707) | 1.11 (0.41 to 1.42) |
| 4 btrfs snapshot | 5 | 0 (0 to 0) | 57,344 (57,344 to 57,344) | 266,112 (246,756 to 301,420) | 0.00 (0.00 to 0.00) |

## The source during the fork against the same windows with no fork

Ratio of the fork window to the reference window just before it, median (min to max) over the repetitions; the no-fork column is the spread of the load alone.

| method | throughput, during the fork | throughput, no fork | slowest transaction, during the fork | slowest transaction, no fork |
|---|---|---|---|---|
| 1 pg_dump | pg_restore | 0.341868 (0.216348 to 0.365466) | 1.02315 (0.82451 to 1.11666) | 4.44987 (2.16282 to 18.218) | 2.78056 (0.959774 to 3.41619) |
| 2 TEMPLATE WAL_LOG | 0.887699 (0.763528 to 1.05401) | 1.01928 (0.858782 to 1.05585) | 2.14102 (0.333149 to 4.95616) | 2.78056 (1.00591 to 3.41619) |
| 3 TEMPLATE FILE_COPY clone | 0.9114 (0.774379 to 1.02892) | 1.01924 (0.85884 to 1.05576) | 3.06289 (1.11086 to 12.366) | 2.78056 (1.00591 to 3.41619) |
| 4 btrfs snapshot | 0.442588 (0.300436 to 0.558197) | 0.996744 (0.955699 to 1.09158) | 3.58215 (2.47237 to 14.7865) | 0.360611 (0.176853 to 2.36572) |
| 4b cp --reflink, live | 0.435009 (0.414148 to 0.531861) | 0.986853 (0.949257 to 1.1069) | 6.12076 (4.14869 to 20.4259) | 2.36572 (0.316752 to 3.41619) |
| 5 Neon branch | 1.02576 (0.862354 to 1.10841) | 1.03818 (0.948317 to 1.10913) | 1.76229 (1.32398 to 2.15863) | 0.831625 (0.731047 to 1.34013) |

## Series: forks made one after another (fan: each from the source; chain: each from the previous)

| method | mode | forks made | stopped by |
|---|---|---|---|
| 1 pg_dump | pg_restore | chain | 100 (99 to 100) | limit: disk: 4022341632 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4396830405 needed (1.3 x 1074484927 database bytes + 3000000000 reserve); planned: all 100 forks made |
| 1 pg_dump | pg_restore | fan | 99 (98 to 100) | limit: disk: 3283316736 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4396830405 needed (1.3 x 1074484927 database bytes + 3000000000 reserve); limit: disk: 4239900672 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4396830405 needed (1.3 x 1074484927 database bytes + 3000000000 reserve); limit: disk: 4302262272 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4396830405 needed (1.3 x 1074484927 database bytes + 3000000000 reserve); planned: all 100 forks made |
| 2 TEMPLATE WAL_LOG | chain | 100 (99 to 100) | limit: disk: 4120096768 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4396830405 needed (1.3 x 1074484927 database bytes + 3000000000 reserve); limit: disk: 4229586944 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4396830405 needed (1.3 x 1074484927 database bytes + 3000000000 reserve); planned: all 100 forks made |
| 2 TEMPLATE WAL_LOG | fan | 100 (100 to 100) | planned: all 100 forks made |
| 3 TEMPLATE FILE_COPY clone | chain | 100 (100 to 100) | planned: all 100 forks made |
| 3 TEMPLATE FILE_COPY clone | fan | 100 (100 to 100) | planned: all 100 forks made |
| 3c TEMPLATE FILE_COPY copy | chain | 100 (100 to 100) | planned: all 100 forks made |
| 3c TEMPLATE FILE_COPY copy | fan | 100 (100 to 100) | planned: all 100 forks made |
| 4 btrfs snapshot | chain | 100 (100 to 100) | planned: all 100 forks made |
| 4 btrfs snapshot | fan_running | 43 (43 to 46) | limit: memory: MemAvailable 1367547904 bytes (/proc/meminfo) < 700000000 floor + 703512576 verify reserve (4 forks to verify with fork 47 x 175878144 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 703512576 bytes (4 x 175878144 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 1403420672 bytes (/proc/meminfo) < 700000000 floor + 738164736 verify reserve (4 forks to verify with fork 46 x 184541184 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 738164736 bytes (4 x 184541184 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 1440563200 bytes (/proc/meminfo) < 700000000 floor + 773013504 verify reserve (4 forks to verify with fork 44 x 193253376 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 773013504 bytes (4 x 193253376 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 1476575232 bytes (/proc/meminfo) < 700000000 floor + 789200896 verify reserve (4 forks to verify with fork 44 x 197300224 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 789200896 bytes (4 x 197300224 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 1485033472 bytes (/proc/meminfo) < 700000000 floor + 819904512 verify reserve (4 forks to verify with fork 44 x 204976128 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 819904512 bytes (4 x 204976128 bytes, the largest fall of MemAvailable while verifying fork 1) |
| 4 btrfs snapshot | fan_stopped | 100 (100 to 100) | planned: all 100 forks made |
| 5 Neon branch | chain | 100 (100 to 100) | planned: all 100 forks made |
| 5 Neon branch | fan_running | 43 (42 to 45) | limit: memory: MemAvailable 730632192 bytes (/proc/meminfo) < 700000000 floor + 68485120 verify reserve (4 forks to verify with fork 46 x 17121280 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 68485120 bytes (4 x 17121280 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 777842688 bytes (/proc/meminfo) < 700000000 floor + 144556032 verify reserve (4 forks to verify with fork 45 x 36139008 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 144556032 bytes (4 x 36139008 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 841506816 bytes (/proc/meminfo) < 700000000 floor + 151633920 verify reserve (4 forks to verify with fork 43 x 37908480 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 151633920 bytes (4 x 37908480 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 844656640 bytes (/proc/meminfo) < 700000000 floor + 146030592 verify reserve (4 forks to verify with fork 44 x 36507648 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 146030592 bytes (4 x 36507648 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 868503552 bytes (/proc/meminfo) < 700000000 floor + 194674688 verify reserve (4 forks to verify with fork 43 x 48668672 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 194674688 bytes (4 x 48668672 bytes, the largest fall of MemAvailable while verifying fork 1) |
| 5 Neon branch | fan_stopped | 100 (100 to 100) | planned: all 100 forks made |

| method | mode | metric | fork k | n | median (min to max) |
|---|---|---|---|---|---|
| 1 pg_dump | pg_restore | chain | alloc_data_remaining_bytes | 1 | 5 | 1,074.7 MB (1,074.7 MB to 1,074.7 MB) |
| 1 pg_dump | pg_restore | chain | alloc_data_remaining_bytes | 10 | 5 | 10,748.6 MB (10,748.4 MB to 10,749.0 MB) |
| 1 pg_dump | pg_restore | chain | alloc_data_remaining_bytes | 99 | 1 | 106,413.0 MB |
| 1 pg_dump | pg_restore | chain | alloc_data_remaining_bytes | 100 | 4 | 107,489.3 MB (107,488.5 MB to 107,492.1 MB) |
| 1 pg_dump | pg_restore | chain | alloc_meta_remaining_bytes | 1 | 5 | 1.4 MB (1.4 MB to 1.5 MB) |
| 1 pg_dump | pg_restore | chain | alloc_meta_remaining_bytes | 10 | 5 | 17.6 MB (17.5 MB to 17.7 MB) |
| 1 pg_dump | pg_restore | chain | alloc_meta_remaining_bytes | 99 | 1 | 166.2 MB |
| 1 pg_dump | pg_restore | chain | alloc_meta_remaining_bytes | 100 | 4 | 167.0 MB (166.4 MB to 167.4 MB) |
| 1 pg_dump | pg_restore | chain | complete | 1 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | complete | 2 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | complete | 10 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | complete | 99 | 1 | 1 |
| 1 pg_dump | pg_restore | chain | complete | 100 | 4 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | excl_total_bytes | 1 | 5 | 1,074.7 MB (1,074.7 MB to 1,074.7 MB) |
| 1 pg_dump | pg_restore | chain | excl_total_bytes | 10 | 5 | 10,746.5 MB (10,746.5 MB to 10,746.5 MB) |
| 1 pg_dump | pg_restore | chain | excl_total_bytes | 99 | 1 | 106,390.5 MB |
| 1 pg_dump | pg_restore | chain | excl_total_bytes | 100 | 4 | 107,465.2 MB (107,465.2 MB to 107,465.2 MB) |
| 1 pg_dump | pg_restore | chain | independent | 1 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | independent | 2 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | independent | 10 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | independent | 99 | 1 | 1 |
| 1 pg_dump | pg_restore | chain | independent | 100 | 4 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | time_to_answer_ms | 1 | 5 | 4.67 s (4.46 s to 4.76 s) |
| 1 pg_dump | pg_restore | chain | time_to_answer_ms | 2 | 5 | 5.47 s (5.03 s to 5.76 s) |
| 1 pg_dump | pg_restore | chain | time_to_answer_ms | 10 | 5 | 5.36 s (5.12 s to 5.52 s) |
| 1 pg_dump | pg_restore | chain | time_to_answer_ms | 100 | 4 | 5.67 s (5.64 s to 6.18 s) |
| 1 pg_dump | pg_restore | fan | alloc_data_remaining_bytes | 1 | 5 | 1,074.7 MB (1,074.7 MB to 1,074.7 MB) |
| 1 pg_dump | pg_restore | fan | alloc_data_remaining_bytes | 10 | 5 | 10,748.3 MB (10,748.3 MB to 10,748.8 MB) |
| 1 pg_dump | pg_restore | fan | alloc_data_remaining_bytes | 98 | 1 | 105,342.6 MB |
| 1 pg_dump | pg_restore | fan | alloc_data_remaining_bytes | 99 | 2 | 106,415.0 MB (106,413.6 MB to 106,416.3 MB) |
| 1 pg_dump | pg_restore | fan | alloc_data_remaining_bytes | 100 | 2 | 107,490.5 MB (107,488.3 MB to 107,492.7 MB) |
| 1 pg_dump | pg_restore | fan | alloc_meta_remaining_bytes | 1 | 5 | 1.4 MB (1.4 MB to 1.5 MB) |
| 1 pg_dump | pg_restore | fan | alloc_meta_remaining_bytes | 10 | 5 | 17.5 MB (17.2 MB to 17.8 MB) |
| 1 pg_dump | pg_restore | fan | alloc_meta_remaining_bytes | 98 | 1 | 164.5 MB |
| 1 pg_dump | pg_restore | fan | alloc_meta_remaining_bytes | 99 | 2 | 165.9 MB (165.6 MB to 166.2 MB) |
| 1 pg_dump | pg_restore | fan | alloc_meta_remaining_bytes | 100 | 2 | 166.7 MB (166.5 MB to 166.8 MB) |
| 1 pg_dump | pg_restore | fan | complete | 1 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | complete | 2 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | complete | 10 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | complete | 98 | 1 | 1 |
| 1 pg_dump | pg_restore | fan | complete | 99 | 2 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | complete | 100 | 2 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | excl_total_bytes | 1 | 5 | 1,074.7 MB (1,074.7 MB to 1,074.7 MB) |
| 1 pg_dump | pg_restore | fan | excl_total_bytes | 10 | 5 | 10,746.5 MB (10,746.5 MB to 10,746.5 MB) |
| 1 pg_dump | pg_restore | fan | excl_total_bytes | 98 | 1 | 105,315.8 MB |
| 1 pg_dump | pg_restore | fan | excl_total_bytes | 99 | 2 | 106,390.5 MB (106,390.5 MB to 106,390.5 MB) |
| 1 pg_dump | pg_restore | fan | excl_total_bytes | 100 | 2 | 107,465.1 MB (107,465.1 MB to 107,465.1 MB) |
| 1 pg_dump | pg_restore | fan | independent | 1 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | independent | 2 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | independent | 10 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | independent | 98 | 1 | 1 |
| 1 pg_dump | pg_restore | fan | independent | 99 | 2 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | independent | 100 | 2 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | time_to_answer_ms | 1 | 5 | 4.54 s (4.45 s to 4.86 s) |
| 1 pg_dump | pg_restore | fan | time_to_answer_ms | 2 | 5 | 5.06 s (5.06 s to 5.25 s) |
| 1 pg_dump | pg_restore | fan | time_to_answer_ms | 10 | 5 | 5.27 s (5.21 s to 5.43 s) |
| 1 pg_dump | pg_restore | fan | time_to_answer_ms | 100 | 2 | 5.51 s (5.35 s to 5.67 s) |
| 2 TEMPLATE WAL_LOG | chain | alloc_data_remaining_bytes | 1 | 5 | 1,074.6 MB (1,074.6 MB to 1,074.6 MB) |
| 2 TEMPLATE WAL_LOG | chain | alloc_data_remaining_bytes | 10 | 5 | 10,745.2 MB (10,745.2 MB to 10,745.2 MB) |
| 2 TEMPLATE WAL_LOG | chain | alloc_data_remaining_bytes | 99 | 2 | 106,376.0 MB (106,375.9 MB to 106,376.1 MB) |
| 2 TEMPLATE WAL_LOG | chain | alloc_data_remaining_bytes | 100 | 3 | 107,450.5 MB (107,450.5 MB to 107,450.6 MB) |
| 2 TEMPLATE WAL_LOG | chain | alloc_meta_remaining_bytes | 1 | 5 | 1.4 MB (1.4 MB to 1.5 MB) |
| 2 TEMPLATE WAL_LOG | chain | alloc_meta_remaining_bytes | 10 | 5 | 15.2 MB (14.9 MB to 15.3 MB) |
| 2 TEMPLATE WAL_LOG | chain | alloc_meta_remaining_bytes | 99 | 2 | 144.0 MB (143.3 MB to 144.7 MB) |
| 2 TEMPLATE WAL_LOG | chain | alloc_meta_remaining_bytes | 100 | 3 | 145.9 MB (145.8 MB to 145.9 MB) |
| 2 TEMPLATE WAL_LOG | chain | complete | 1 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | complete | 2 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | complete | 10 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | complete | 99 | 2 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | complete | 100 | 3 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | excl_total_bytes | 1 | 5 | 1,074.5 MB (1,074.5 MB to 1,074.5 MB) |
| 2 TEMPLATE WAL_LOG | chain | excl_total_bytes | 10 | 5 | 10,745.0 MB (10,745.0 MB to 10,745.0 MB) |
| 2 TEMPLATE WAL_LOG | chain | excl_total_bytes | 99 | 2 | 106,375.1 MB (106,375.1 MB to 106,375.1 MB) |
| 2 TEMPLATE WAL_LOG | chain | excl_total_bytes | 100 | 3 | 107,449.6 MB (107,449.6 MB to 107,449.6 MB) |
| 2 TEMPLATE WAL_LOG | chain | independent | 1 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | independent | 2 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | independent | 10 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | independent | 99 | 2 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | independent | 100 | 3 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | time_to_answer_ms | 1 | 5 | 1.28 s (1.26 s to 1.33 s) |
| 2 TEMPLATE WAL_LOG | chain | time_to_answer_ms | 2 | 5 | 1.82 s (1.73 s to 1.84 s) |
| 2 TEMPLATE WAL_LOG | chain | time_to_answer_ms | 10 | 5 | 1.70 s (1.66 s to 1.84 s) |
| 2 TEMPLATE WAL_LOG | chain | time_to_answer_ms | 100 | 3 | 2.00 s (1.85 s to 2.16 s) |
| 2 TEMPLATE WAL_LOG | fan | alloc_data_remaining_bytes | 1 | 5 | 1,074.6 MB (1,074.6 MB to 1,074.6 MB) |
| 2 TEMPLATE WAL_LOG | fan | alloc_data_remaining_bytes | 10 | 5 | 10,745.1 MB (10,745.1 MB to 10,745.2 MB) |
| 2 TEMPLATE WAL_LOG | fan | alloc_data_remaining_bytes | 100 | 5 | 107,450.4 MB (107,450.3 MB to 107,450.5 MB) |
| 2 TEMPLATE WAL_LOG | fan | alloc_meta_remaining_bytes | 1 | 5 | 1.4 MB (1.4 MB to 1.5 MB) |
| 2 TEMPLATE WAL_LOG | fan | alloc_meta_remaining_bytes | 10 | 5 | 14.9 MB (14.7 MB to 15.3 MB) |
| 2 TEMPLATE WAL_LOG | fan | alloc_meta_remaining_bytes | 100 | 5 | 145.1 MB (144.4 MB to 145.4 MB) |
| 2 TEMPLATE WAL_LOG | fan | complete | 1 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | complete | 2 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | complete | 10 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | complete | 100 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | excl_total_bytes | 1 | 5 | 1,074.5 MB (1,074.5 MB to 1,074.5 MB) |
| 2 TEMPLATE WAL_LOG | fan | excl_total_bytes | 10 | 5 | 10,745.0 MB (10,745.0 MB to 10,745.0 MB) |
| 2 TEMPLATE WAL_LOG | fan | excl_total_bytes | 100 | 5 | 107,449.6 MB (107,449.6 MB to 107,449.6 MB) |
| 2 TEMPLATE WAL_LOG | fan | independent | 1 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | independent | 2 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | independent | 10 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | independent | 100 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | time_to_answer_ms | 1 | 5 | 1.31 s (1.30 s to 1.34 s) |
| 2 TEMPLATE WAL_LOG | fan | time_to_answer_ms | 2 | 5 | 1.81 s (1.78 s to 1.94 s) |
| 2 TEMPLATE WAL_LOG | fan | time_to_answer_ms | 10 | 5 | 1.66 s (1.53 s to 1.75 s) |
| 2 TEMPLATE WAL_LOG | fan | time_to_answer_ms | 100 | 5 | 1.59 s (1.50 s to 1.63 s) |
| 3 TEMPLATE FILE_COPY clone | chain | alloc_data_remaining_bytes | 1 | 5 | 57,344 bytes (57,344 bytes to 57,344 bytes) |
| 3 TEMPLATE FILE_COPY clone | chain | alloc_data_remaining_bytes | 10 | 5 | 229,376 bytes (229,376 bytes to 229,376 bytes) |
| 3 TEMPLATE FILE_COPY clone | chain | alloc_data_remaining_bytes | 100 | 5 | 344,064 bytes (344,064 bytes to 344,064 bytes) |
| 3 TEMPLATE FILE_COPY clone | chain | alloc_meta_remaining_bytes | 1 | 5 | 229,376 bytes (229,376 bytes to 245,760 bytes) |
| 3 TEMPLATE FILE_COPY clone | chain | alloc_meta_remaining_bytes | 10 | 5 | 2.3 MB (2.3 MB to 2.3 MB) |
| 3 TEMPLATE FILE_COPY clone | chain | alloc_meta_remaining_bytes | 100 | 5 | 24.2 MB (24.2 MB to 24.2 MB) |
| 3 TEMPLATE FILE_COPY clone | chain | complete | 1 | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | chain | complete | 2 | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | chain | complete | 10 | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | chain | complete | 100 | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | chain | excl_total_bytes | 1 | 5 | 57,344 bytes (57,344 bytes to 57,344 bytes) |
| 3 TEMPLATE FILE_COPY clone | chain | excl_total_bytes | 10 | 5 | 229,376 bytes (229,376 bytes to 229,376 bytes) |
| 3 TEMPLATE FILE_COPY clone | chain | excl_total_bytes | 100 | 5 | 344,064 bytes (344,064 bytes to 344,064 bytes) |
| 3 TEMPLATE FILE_COPY clone | chain | independent | 1 | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | chain | independent | 2 | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | chain | independent | 10 | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | chain | independent | 100 | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | chain | time_to_answer_ms | 1 | 5 | 65.7 ms (59.6 ms to 67.8 ms) |
| 3 TEMPLATE FILE_COPY clone | chain | time_to_answer_ms | 2 | 5 | 61.4 ms (56.4 ms to 65.1 ms) |
| 3 TEMPLATE FILE_COPY clone | chain | time_to_answer_ms | 10 | 5 | 61.5 ms (57.9 ms to 62.4 ms) |
| 3 TEMPLATE FILE_COPY clone | chain | time_to_answer_ms | 100 | 5 | 74.2 ms (62.1 ms to 86.2 ms) |
| 3 TEMPLATE FILE_COPY clone | fan | alloc_data_remaining_bytes | 1 | 5 | 57,344 bytes (57,344 bytes to 57,344 bytes) |
| 3 TEMPLATE FILE_COPY clone | fan | alloc_data_remaining_bytes | 10 | 5 | 172,032 bytes (172,032 bytes to 172,032 bytes) |
| 3 TEMPLATE FILE_COPY clone | fan | alloc_data_remaining_bytes | 100 | 5 | 229,376 bytes (229,376 bytes to 229,376 bytes) |
| 3 TEMPLATE FILE_COPY clone | fan | alloc_meta_remaining_bytes | 1 | 5 | 245,760 bytes (229,376 bytes to 262,144 bytes) |
| 3 TEMPLATE FILE_COPY clone | fan | alloc_meta_remaining_bytes | 10 | 5 | 2.3 MB (2.3 MB to 2.3 MB) |
| 3 TEMPLATE FILE_COPY clone | fan | alloc_meta_remaining_bytes | 100 | 5 | 24.2 MB (24.1 MB to 24.4 MB) |
| 3 TEMPLATE FILE_COPY clone | fan | complete | 1 | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | fan | complete | 2 | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | fan | complete | 10 | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | fan | complete | 100 | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | fan | excl_total_bytes | 1 | 5 | 57,344 bytes (57,344 bytes to 57,344 bytes) |
| 3 TEMPLATE FILE_COPY clone | fan | excl_total_bytes | 10 | 5 | 172,032 bytes (172,032 bytes to 172,032 bytes) |
| 3 TEMPLATE FILE_COPY clone | fan | excl_total_bytes | 100 | 5 | 229,376 bytes (229,376 bytes to 229,376 bytes) |
| 3 TEMPLATE FILE_COPY clone | fan | independent | 1 | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | fan | independent | 2 | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | fan | independent | 10 | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | fan | independent | 100 | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | fan | time_to_answer_ms | 1 | 5 | 67.5 ms (59.6 ms to 69.6 ms) |
| 3 TEMPLATE FILE_COPY clone | fan | time_to_answer_ms | 2 | 5 | 68.2 ms (61.4 ms to 73.5 ms) |
| 3 TEMPLATE FILE_COPY clone | fan | time_to_answer_ms | 10 | 5 | 68.2 ms (61.3 ms to 83.0 ms) |
| 3 TEMPLATE FILE_COPY clone | fan | time_to_answer_ms | 100 | 5 | 90.0 ms (85.3 ms to 106.9 ms) |
| 3c TEMPLATE FILE_COPY copy | chain | alloc_data_remaining_bytes | 1 | 5 | 1,074.6 MB (1,074.6 MB to 1,074.6 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | alloc_data_remaining_bytes | 10 | 5 | 10,745.2 MB (10,745.2 MB to 10,745.2 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | alloc_data_remaining_bytes | 100 | 5 | 107,449.9 MB (107,449.9 MB to 107,449.9 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | alloc_meta_remaining_bytes | 1 | 5 | 1.5 MB (1.4 MB to 1.5 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | alloc_meta_remaining_bytes | 10 | 5 | 14.2 MB (14.2 MB to 14.3 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | alloc_meta_remaining_bytes | 100 | 5 | 141.6 MB (141.3 MB to 142.5 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | complete | 1 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | complete | 2 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | complete | 10 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | complete | 100 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | excl_total_bytes | 1 | 5 | 1,074.5 MB (1,074.5 MB to 1,074.5 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | excl_total_bytes | 10 | 5 | 10,745.0 MB (10,745.0 MB to 10,745.0 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | excl_total_bytes | 100 | 5 | 107,449.6 MB (107,449.6 MB to 107,449.6 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | independent | 1 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | independent | 2 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | independent | 10 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | independent | 100 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | time_to_answer_ms | 1 | 5 | 571.9 ms (557.1 ms to 608.2 ms) |
| 3c TEMPLATE FILE_COPY copy | chain | time_to_answer_ms | 2 | 5 | 495.6 ms (492.0 ms to 520.0 ms) |
| 3c TEMPLATE FILE_COPY copy | chain | time_to_answer_ms | 10 | 5 | 453.8 ms (444.8 ms to 607.4 ms) |
| 3c TEMPLATE FILE_COPY copy | chain | time_to_answer_ms | 100 | 5 | 667.0 ms (643.0 ms to 714.7 ms) |
| 3c TEMPLATE FILE_COPY copy | fan | alloc_data_remaining_bytes | 1 | 5 | 1,074.6 MB (1,074.6 MB to 1,074.6 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | alloc_data_remaining_bytes | 10 | 5 | 10,745.1 MB (10,745.1 MB to 10,745.1 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | alloc_data_remaining_bytes | 100 | 5 | 107,449.8 MB (107,449.8 MB to 107,449.8 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | alloc_meta_remaining_bytes | 1 | 5 | 1.5 MB (1.4 MB to 1.5 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | alloc_meta_remaining_bytes | 10 | 5 | 14.3 MB (14.1 MB to 14.4 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | alloc_meta_remaining_bytes | 100 | 5 | 141.8 MB (141.0 MB to 143.4 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | complete | 1 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | complete | 2 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | complete | 10 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | complete | 100 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | excl_total_bytes | 1 | 5 | 1,074.5 MB (1,074.5 MB to 1,074.5 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | excl_total_bytes | 10 | 5 | 10,745.0 MB (10,745.0 MB to 10,745.0 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | excl_total_bytes | 100 | 5 | 107,449.6 MB (107,449.6 MB to 107,449.6 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | independent | 1 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | independent | 2 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | independent | 10 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | independent | 100 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | time_to_answer_ms | 1 | 5 | 636.5 ms (558.3 ms to 684.6 ms) |
| 3c TEMPLATE FILE_COPY copy | fan | time_to_answer_ms | 2 | 5 | 514.6 ms (494.5 ms to 598.5 ms) |
| 3c TEMPLATE FILE_COPY copy | fan | time_to_answer_ms | 10 | 5 | 557.7 ms (531.2 ms to 700.3 ms) |
| 3c TEMPLATE FILE_COPY copy | fan | time_to_answer_ms | 100 | 5 | 727.5 ms (624.5 ms to 732.2 ms) |
| 4 btrfs snapshot | chain | alloc_data_remaining_bytes | 1 | 5 | 364,544 bytes (364,544 bytes to 364,544 bytes) |
| 4 btrfs snapshot | chain | alloc_data_remaining_bytes | 10 | 5 | 3.3 MB (3.3 MB to 3.3 MB) |
| 4 btrfs snapshot | chain | alloc_data_remaining_bytes | 100 | 5 | 30.4 MB (30.4 MB to 30.4 MB) |
| 4 btrfs snapshot | chain | alloc_meta_remaining_bytes | 1 | 5 | 229,376 bytes (212,992 bytes to 262,144 bytes) |
| 4 btrfs snapshot | chain | alloc_meta_remaining_bytes | 10 | 5 | 1.7 MB (1.7 MB to 1.9 MB) |
| 4 btrfs snapshot | chain | alloc_meta_remaining_bytes | 100 | 5 | 16.7 MB (16.0 MB to 17.2 MB) |
| 4 btrfs snapshot | chain | complete | 1 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | chain | complete | 2 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | chain | complete | 10 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | chain | complete | 100 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | chain | excl_total_bytes | 1 | 5 | 364,544 bytes (364,544 bytes to 364,544 bytes) |
| 4 btrfs snapshot | chain | excl_total_bytes | 10 | 5 | 3.3 MB (3.3 MB to 3.3 MB) |
| 4 btrfs snapshot | chain | excl_total_bytes | 100 | 5 | 30.4 MB (30.4 MB to 30.4 MB) |
| 4 btrfs snapshot | chain | independent | 1 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | chain | independent | 2 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | chain | independent | 10 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | chain | independent | 100 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | chain | time_to_answer_ms | 1 | 5 | 30.4 ms (29.9 ms to 30.7 ms) |
| 4 btrfs snapshot | chain | time_to_answer_ms | 2 | 5 | 30.0 ms (29.4 ms to 31.5 ms) |
| 4 btrfs snapshot | chain | time_to_answer_ms | 10 | 5 | 29.8 ms (28.5 ms to 30.9 ms) |
| 4 btrfs snapshot | chain | time_to_answer_ms | 100 | 5 | 31.5 ms (30.0 ms to 34.0 ms) |
| 4 btrfs snapshot | fan_running | alloc_data_remaining_bytes | 1 | 5 | 458,752 bytes (458,752 bytes to 458,752 bytes) |
| 4 btrfs snapshot | fan_running | alloc_data_remaining_bytes | 10 | 5 | 4.5 MB (4.4 MB to 4.5 MB) |
| 4 btrfs snapshot | fan_running | alloc_data_remaining_bytes | 43 | 3 | 19.4 MB (19.3 MB to 19.4 MB) |
| 4 btrfs snapshot | fan_running | alloc_data_remaining_bytes | 45 | 1 | 20.3 MB |
| 4 btrfs snapshot | fan_running | alloc_data_remaining_bytes | 46 | 1 | 20.7 MB |
| 4 btrfs snapshot | fan_running | alloc_meta_remaining_bytes | 1 | 5 | 278,528 bytes (212,992 bytes to 311,296 bytes) |
| 4 btrfs snapshot | fan_running | alloc_meta_remaining_bytes | 10 | 5 | 2.4 MB (2.2 MB to 2.6 MB) |
| 4 btrfs snapshot | fan_running | alloc_meta_remaining_bytes | 43 | 3 | 10.1 MB (9.8 MB to 11.7 MB) |
| 4 btrfs snapshot | fan_running | alloc_meta_remaining_bytes | 45 | 1 | 11.4 MB |
| 4 btrfs snapshot | fan_running | alloc_meta_remaining_bytes | 46 | 1 | 11.4 MB |
| 4 btrfs snapshot | fan_running | complete | 1 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_running | complete | 2 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_running | complete | 10 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_running | complete | 43 | 3 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_running | complete | 45 | 1 | 1 |
| 4 btrfs snapshot | fan_running | complete | 46 | 1 | 1 |
| 4 btrfs snapshot | fan_running | excl_total_bytes | 1 | 5 | 458,752 bytes (458,752 bytes to 458,752 bytes) |
| 4 btrfs snapshot | fan_running | excl_total_bytes | 10 | 5 | 4.5 MB (4.4 MB to 4.5 MB) |
| 4 btrfs snapshot | fan_running | excl_total_bytes | 43 | 3 | 19.4 MB (19.3 MB to 19.4 MB) |
| 4 btrfs snapshot | fan_running | excl_total_bytes | 45 | 1 | 20.3 MB |
| 4 btrfs snapshot | fan_running | excl_total_bytes | 46 | 1 | 20.7 MB |
| 4 btrfs snapshot | fan_running | independent | 1 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_running | independent | 2 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_running | independent | 10 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_running | independent | 43 | 3 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_running | independent | 45 | 1 | 1 |
| 4 btrfs snapshot | fan_running | independent | 46 | 1 | 1 |
| 4 btrfs snapshot | fan_running | mem_available_after_verify_bytes | 43 | 3 | 977.5 MB (967.2 MB to 998.0 MB) |
| 4 btrfs snapshot | fan_running | mem_available_after_verify_bytes | 45 | 1 | 874.4 MB |
| 4 btrfs snapshot | fan_running | mem_available_after_verify_bytes | 46 | 1 | 847.5 MB |
| 4 btrfs snapshot | fan_running | time_to_answer_ms | 1 | 5 | 31.6 ms (30.3 ms to 83.6 ms) |
| 4 btrfs snapshot | fan_running | time_to_answer_ms | 2 | 5 | 30.7 ms (29.6 ms to 36.6 ms) |
| 4 btrfs snapshot | fan_running | time_to_answer_ms | 10 | 5 | 30.5 ms (30.1 ms to 32.1 ms) |
| 4 btrfs snapshot | fan_running | time_to_answer_ms | 46 | 1 | 30.8 ms |
| 4 btrfs snapshot | fan_running | verify_mem_drop_bytes | 1 | 5 | 193.3 MB (175.9 MB to 205.0 MB) |
| 4 btrfs snapshot | fan_stopped | alloc_data_remaining_bytes | 1 | 5 | 364,544 bytes (364,544 bytes to 364,544 bytes) |
| 4 btrfs snapshot | fan_stopped | alloc_data_remaining_bytes | 10 | 5 | 3.2 MB (3.2 MB to 3.2 MB) |
| 4 btrfs snapshot | fan_stopped | alloc_data_remaining_bytes | 100 | 5 | 30.2 MB (30.2 MB to 30.2 MB) |
| 4 btrfs snapshot | fan_stopped | alloc_meta_remaining_bytes | 1 | 5 | 229,376 bytes (212,992 bytes to 245,760 bytes) |
| 4 btrfs snapshot | fan_stopped | alloc_meta_remaining_bytes | 10 | 5 | 2.1 MB (2.0 MB to 2.2 MB) |
| 4 btrfs snapshot | fan_stopped | alloc_meta_remaining_bytes | 100 | 5 | 21.3 MB (21.2 MB to 21.9 MB) |
| 4 btrfs snapshot | fan_stopped | complete | 1 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_stopped | complete | 2 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_stopped | complete | 10 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_stopped | complete | 100 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_stopped | excl_total_bytes | 1 | 5 | 364,544 bytes (364,544 bytes to 364,544 bytes) |
| 4 btrfs snapshot | fan_stopped | excl_total_bytes | 10 | 5 | 3.2 MB (3.2 MB to 3.2 MB) |
| 4 btrfs snapshot | fan_stopped | excl_total_bytes | 100 | 5 | 30.2 MB (30.2 MB to 30.2 MB) |
| 4 btrfs snapshot | fan_stopped | independent | 1 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_stopped | independent | 2 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_stopped | independent | 10 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_stopped | independent | 100 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_stopped | time_to_answer_ms | 1 | 5 | 30.4 ms (29.8 ms to 31.0 ms) |
| 4 btrfs snapshot | fan_stopped | time_to_answer_ms | 2 | 5 | 29.8 ms (29.5 ms to 30.6 ms) |
| 4 btrfs snapshot | fan_stopped | time_to_answer_ms | 10 | 5 | 29.5 ms (28.3 ms to 30.8 ms) |
| 4 btrfs snapshot | fan_stopped | time_to_answer_ms | 100 | 5 | 31.9 ms (31.2 ms to 33.4 ms) |
| 5 Neon branch | chain | complete | 1 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | complete | 2 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | complete | 10 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | complete | 100 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | independent | 1 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | independent | 2 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | independent | 10 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | independent | 100 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | neon_local_total_bytes | 1 | 5 | 405,504 bytes (405,504 bytes to 438,272 bytes) |
| 5 Neon branch | chain | neon_local_total_bytes | 10 | 5 | 2.0 MB (2.0 MB to 2.1 MB) |
| 5 Neon branch | chain | neon_local_total_bytes | 100 | 5 | 7.6 MB (7.6 MB to 7.7 MB) |
| 5 Neon branch | chain | neon_remote_total_bytes | 1 | 5 | 405,504 bytes (405,504 bytes to 438,272 bytes) |
| 5 Neon branch | chain | neon_remote_total_bytes | 10 | 5 | 2.0 MB (2.0 MB to 2.1 MB) |
| 5 Neon branch | chain | neon_remote_total_bytes | 100 | 5 | 7.6 MB (7.6 MB to 7.7 MB) |
| 5 Neon branch | chain | neon_safekeeper_total_bytes | 1 | 5 | 37.0 MB (37.0 MB to 37.0 MB) |
| 5 Neon branch | chain | neon_safekeeper_total_bytes | 10 | 5 | 371.7 MB (371.6 MB to 371.9 MB) |
| 5 Neon branch | chain | neon_safekeeper_total_bytes | 100 | 5 | 4,030.9 MB (4,030.2 MB to 4,034.2 MB) |
| 5 Neon branch | chain | time_to_answer_ms | 1 | 5 | 221.0 ms (217.9 ms to 235.2 ms) |
| 5 Neon branch | chain | time_to_answer_ms | 2 | 5 | 228.9 ms (215.6 ms to 232.8 ms) |
| 5 Neon branch | chain | time_to_answer_ms | 10 | 5 | 206.8 ms (204.3 ms to 220.7 ms) |
| 5 Neon branch | chain | time_to_answer_ms | 100 | 5 | 309.7 ms (305.7 ms to 358.1 ms) |
| 5 Neon branch | fan_running | complete | 1 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_running | complete | 2 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_running | complete | 10 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_running | complete | 42 | 2 | 1 (1 to 1) |
| 5 Neon branch | fan_running | complete | 43 | 1 | 1 |
| 5 Neon branch | fan_running | complete | 44 | 1 | 1 |
| 5 Neon branch | fan_running | complete | 45 | 1 | 1 |
| 5 Neon branch | fan_running | independent | 1 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_running | independent | 2 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_running | independent | 10 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_running | independent | 42 | 2 | 1 (1 to 1) |
| 5 Neon branch | fan_running | independent | 43 | 1 | 1 |
| 5 Neon branch | fan_running | independent | 44 | 1 | 1 |
| 5 Neon branch | fan_running | independent | 45 | 1 | 1 |
| 5 Neon branch | fan_running | mem_available_after_verify_bytes | 42 | 2 | 910.6 MB (897.9 MB to 923.3 MB) |
| 5 Neon branch | fan_running | mem_available_after_verify_bytes | 43 | 1 | 867.2 MB |
| 5 Neon branch | fan_running | mem_available_after_verify_bytes | 44 | 1 | 756.7 MB |
| 5 Neon branch | fan_running | mem_available_after_verify_bytes | 45 | 1 | 754.2 MB |
| 5 Neon branch | fan_running | neon_local_total_bytes | 1 | 5 | 315,392 bytes (307,200 bytes to 315,392 bytes) |
| 5 Neon branch | fan_running | neon_local_total_bytes | 10 | 5 | 1.9 MB (1.8 MB to 2.1 MB) |
| 5 Neon branch | fan_running | neon_local_total_bytes | 42 | 2 | 6.2 MB (6.2 MB to 6.2 MB) |
| 5 Neon branch | fan_running | neon_local_total_bytes | 43 | 1 | 6.4 MB |
| 5 Neon branch | fan_running | neon_local_total_bytes | 44 | 1 | 6.1 MB |
| 5 Neon branch | fan_running | neon_local_total_bytes | 45 | 1 | 6.9 MB |
| 5 Neon branch | fan_running | neon_remote_total_bytes | 1 | 5 | 315,392 bytes (307,200 bytes to 315,392 bytes) |
| 5 Neon branch | fan_running | neon_remote_total_bytes | 10 | 5 | 1.9 MB (1.8 MB to 2.1 MB) |
| 5 Neon branch | fan_running | neon_remote_total_bytes | 42 | 2 | 6.2 MB (6.2 MB to 6.2 MB) |
| 5 Neon branch | fan_running | neon_remote_total_bytes | 43 | 1 | 6.4 MB |
| 5 Neon branch | fan_running | neon_remote_total_bytes | 44 | 1 | 6.1 MB |
| 5 Neon branch | fan_running | neon_remote_total_bytes | 45 | 1 | 6.9 MB |
| 5 Neon branch | fan_running | neon_safekeeper_total_bytes | 1 | 5 | 36.9 MB (36.9 MB to 36.9 MB) |
| 5 Neon branch | fan_running | neon_safekeeper_total_bytes | 10 | 5 | 369.3 MB (369.3 MB to 369.3 MB) |
| 5 Neon branch | fan_running | neon_safekeeper_total_bytes | 42 | 2 | 1,550.3 MB (1,550.3 MB to 1,550.3 MB) |
| 5 Neon branch | fan_running | neon_safekeeper_total_bytes | 43 | 1 | 1,587.2 MB |
| 5 Neon branch | fan_running | neon_safekeeper_total_bytes | 44 | 1 | 1,624.1 MB |
| 5 Neon branch | fan_running | neon_safekeeper_total_bytes | 45 | 1 | 1,661.0 MB |
| 5 Neon branch | fan_running | time_to_answer_ms | 1 | 5 | 217.0 ms (204.0 ms to 220.0 ms) |
| 5 Neon branch | fan_running | time_to_answer_ms | 2 | 5 | 220.8 ms (214.9 ms to 226.3 ms) |
| 5 Neon branch | fan_running | time_to_answer_ms | 10 | 5 | 232.3 ms (225.1 ms to 240.3 ms) |
| 5 Neon branch | fan_running | time_to_answer_ms | 45 | 1 | 240.1 ms |
| 5 Neon branch | fan_running | verify_mem_drop_bytes | 1 | 5 | 36.5 MB (17.1 MB to 48.7 MB) |
| 5 Neon branch | fan_stopped | complete | 1 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | complete | 2 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | complete | 10 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | complete | 100 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | independent | 1 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | independent | 2 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | independent | 10 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | independent | 100 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | neon_local_total_bytes | 1 | 5 | 282,624 bytes (274,432 bytes to 282,624 bytes) |
| 5 Neon branch | fan_stopped | neon_local_total_bytes | 10 | 5 | 868,352 bytes (835,584 bytes to 868,352 bytes) |
| 5 Neon branch | fan_stopped | neon_local_total_bytes | 100 | 5 | 1.5 MB (1.4 MB to 1.6 MB) |
| 5 Neon branch | fan_stopped | neon_remote_total_bytes | 1 | 5 | 282,624 bytes (274,432 bytes to 282,624 bytes) |
| 5 Neon branch | fan_stopped | neon_remote_total_bytes | 10 | 5 | 868,352 bytes (835,584 bytes to 868,352 bytes) |
| 5 Neon branch | fan_stopped | neon_remote_total_bytes | 100 | 5 | 1.5 MB (1.4 MB to 1.6 MB) |
| 5 Neon branch | fan_stopped | neon_safekeeper_total_bytes | 1 | 5 | 36.9 MB (36.9 MB to 36.9 MB) |
| 5 Neon branch | fan_stopped | neon_safekeeper_total_bytes | 10 | 5 | 366.4 MB (366.4 MB to 366.4 MB) |
| 5 Neon branch | fan_stopped | neon_safekeeper_total_bytes | 100 | 5 | 3,654.7 MB (3,630.4 MB to 3,654.7 MB) |
| 5 Neon branch | fan_stopped | time_to_answer_ms | 1 | 5 | 224.1 ms (204.9 ms to 226.2 ms) |
| 5 Neon branch | fan_stopped | time_to_answer_ms | 2 | 5 | 211.7 ms (204.9 ms to 257.7 ms) |
| 5 Neon branch | fan_stopped | time_to_answer_ms | 10 | 5 | 200.4 ms (193.2 ms to 215.3 ms) |
| 5 Neon branch | fan_stopped | time_to_answer_ms | 100 | 5 | 216.5 ms (197.0 ms to 218.1 ms) |

Load ended before the fork answered: 0 of 20 answers under load (1 pg_dump | pg_restore 0, 4 btrfs snapshot 0, 4b cp --reflink, live 0, 5 Neon branch 0)

Kernel oom-kills in the guest during the run (journalctl -k): 0

Units repeated because the guest clock stepped inside them (first attempts under <experiment>_repeated): 0

## Failures, refusals and notes

- file_clone loaded refused: source database "bench" is being accessed by other users (There are 4 other sessions using the database.)
- wal_log loaded refused: source database "bench" is being accessed by other users (There are 4 other sessions using the database.)
