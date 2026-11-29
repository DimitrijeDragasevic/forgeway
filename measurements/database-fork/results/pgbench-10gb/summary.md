# pgbench-10gb

Setup: autovacuum = off setting; db_bytes = 10670563855 bytes; tables = 5 count; data_checksums = on setting; server_version = 180007 version; golden_build_s = 33.1 s; neon autovacuum = off setting; neon db_bytes = 10670309376 bytes

Noise floor (largest control difference; a subject with a control above its bound fails): data 0 bytes (bound 16,384), meta 0 bytes (bound 65,536), excl 0 bytes (bound 16,384), neon 0 bytes (bound 16,384)

## Harness overhead: the first-answer poll against the source, no fork

| method | metric | n | median (min to max) |
|---|---|---|---|
| harness (no fork) | time_to_answer_ms | 20 | 1.0 ms (0.9 ms to 1.5 ms) |

## Idle source, checkpointed just before the fork

| method | metric | n | median (min to max) |
|---|---|---|---|
| source, never forked | alloc_data_after_writes_bytes | 5 | 1,897.4 MB (1,232.1 MB to 2,079.4 MB) |
| source, never forked | alloc_meta_after_writes_bytes | 5 | 77.3 MB (50.4 MB to 83.7 MB) |
| source, never forked | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| source, never forked | left_src_other_bytes | 5 | 1,897.3 MB (1,232.0 MB to 2,079.3 MB) |
| source, never forked | left_src_xact_bytes | 5 | 98,304 bytes (65,536 bytes to 163,840 bytes) |
| source, never forked | unacc_change_after_writes_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| source, never forked | wal_writes_bytes | 5 | 2,005.4 MB (1,226.5 MB to 2,219.3 MB) |
| source, never forked | write_tps | 5 | 2,303.77 (1,395.13 to 2,572.41) |
| source, never forked | write_xacts | 5 | 138,236 (83,713 to 154,402) |
| 1 pg_dump | pg_restore | alloc_data_after_writes_bytes | 5 | 12,337.6 MB (12,017.3 MB to 12,657.0 MB) |
| 1 pg_dump | pg_restore | alloc_data_at_fork_bytes | 5 | 10,671.5 MB (10,671.5 MB to 10,671.5 MB) |
| 1 pg_dump | pg_restore | alloc_data_freed_on_drop_bytes | 5 | 12,337.2 MB (12,017.0 MB to 12,656.6 MB) |
| 1 pg_dump | pg_restore | alloc_meta_after_writes_bytes | 5 | 82.2 MB (69.8 MB to 94.7 MB) |
| 1 pg_dump | pg_restore | alloc_meta_at_fork_bytes | 5 | 13.9 MB (13.7 MB to 14.3 MB) |
| 1 pg_dump | pg_restore | alloc_meta_freed_on_drop_bytes | 5 | 65.2 MB (56.2 MB to 74.0 MB) |
| 1 pg_dump | pg_restore | complete | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | excl_after_writes_bytes | 5 | 10,692.0 MB (10,687.4 MB to 10,696.7 MB) |
| 1 pg_dump | pg_restore | excl_at_fork_bytes | 5 | 10,670.6 MB (10,670.6 MB to 10,670.6 MB) |
| 1 pg_dump | pg_restore | fork_files_left | 5 | 0 (0 to 0) |
| 1 pg_dump | pg_restore | independent | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | left_src_other_bytes | 5 | 221,184 bytes (221,184 bytes to 221,184 bytes) |
| 1 pg_dump | pg_restore | left_src_xact_bytes | 5 | 131,072 bytes (49,152 bytes to 253,952 bytes) |
| 1 pg_dump | pg_restore | time_to_answer_ms | 5 | 60.65 s (59.39 s to 61.36 s) |
| 1 pg_dump | pg_restore | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | unacc_change_after_writes_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | unacc_change_at_fork_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | wal_at_fork_bytes | 5 | 17,778.0 MB (17,778.0 MB to 17,778.0 MB) |
| 1 pg_dump | pg_restore | wal_writes_bytes | 5 | 1,737.6 MB (1,361.2 MB to 2,110.2 MB) |
| 1 pg_dump | pg_restore | write_tps | 5 | 1,976.95 (1,546.29 to 2,439.41) |
| 1 pg_dump | pg_restore | write_xacts | 5 | 118,620 (92,802 to 146,374) |
| 2 TEMPLATE WAL_LOG | alloc_data_after_writes_bytes | 5 | 11,653.5 MB (11,554.1 MB to 12,391.5 MB) |
| 2 TEMPLATE WAL_LOG | alloc_data_at_fork_bytes | 5 | 10,670.8 MB (10,670.8 MB to 10,670.8 MB) |
| 2 TEMPLATE WAL_LOG | alloc_data_freed_on_drop_bytes | 5 | 11,653.4 MB (11,553.8 MB to 12,391.1 MB) |
| 2 TEMPLATE WAL_LOG | alloc_meta_after_writes_bytes | 5 | 51.5 MB (48.1 MB to 83.1 MB) |
| 2 TEMPLATE WAL_LOG | alloc_meta_at_fork_bytes | 5 | 12.3 MB (11.7 MB to 12.5 MB) |
| 2 TEMPLATE WAL_LOG | alloc_meta_freed_on_drop_bytes | 5 | 42.4 MB (39.8 MB to 64.5 MB) |
| 2 TEMPLATE WAL_LOG | complete | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | excl_after_writes_bytes | 5 | 10,683.0 MB (10,681.7 MB to 10,693.2 MB) |
| 2 TEMPLATE WAL_LOG | excl_at_fork_bytes | 5 | 10,670.7 MB (10,670.7 MB to 10,670.7 MB) |
| 2 TEMPLATE WAL_LOG | fork_files_left | 5 | 0 (0 to 0) |
| 2 TEMPLATE WAL_LOG | independent | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 2 TEMPLATE WAL_LOG | left_src_other_bytes | 5 | 73,728 bytes (73,728 bytes to 73,728 bytes) |
| 2 TEMPLATE WAL_LOG | left_src_xact_bytes | 5 | 245,760 bytes (24,576 bytes to 270,336 bytes) |
| 2 TEMPLATE WAL_LOG | time_to_answer_ms | 5 | 15.70 s (15.28 s to 16.23 s) |
| 2 TEMPLATE WAL_LOG | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 2 TEMPLATE WAL_LOG | unacc_change_after_writes_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 2 TEMPLATE WAL_LOG | unacc_change_at_fork_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 2 TEMPLATE WAL_LOG | wal_at_fork_bytes | 5 | 10,483.4 MB (10,483.4 MB to 10,483.4 MB) |
| 2 TEMPLATE WAL_LOG | wal_writes_bytes | 5 | 964.1 MB (865.8 MB to 1,801.9 MB) |
| 2 TEMPLATE WAL_LOG | write_tps | 5 | 1,085.4 (966.744 to 2,052.05) |
| 2 TEMPLATE WAL_LOG | write_xacts | 5 | 65,127 (58,009 to 123,122) |
| 3 TEMPLATE FILE_COPY clone | alloc_data_after_writes_bytes | 5 | 1,854.3 MB (1,073.4 MB to 1,905.2 MB) |
| 3 TEMPLATE FILE_COPY clone | alloc_data_at_fork_bytes | 5 | 16,384 bytes (16,384 bytes to 16,384 bytes) |
| 3 TEMPLATE FILE_COPY clone | alloc_data_freed_on_drop_bytes | 5 | 1,854.2 MB (1,073.3 MB to 1,905.0 MB) |
| 3 TEMPLATE FILE_COPY clone | alloc_meta_after_writes_bytes | 5 | 76.7 MB (44.7 MB to 78.9 MB) |
| 3 TEMPLATE FILE_COPY clone | alloc_meta_at_fork_bytes | 5 | 983,040 bytes (950,272 bytes to 983,040 bytes) |
| 3 TEMPLATE FILE_COPY clone | alloc_meta_freed_on_drop_bytes | 5 | 56.8 MB (35.2 MB to 58.9 MB) |
| 3 TEMPLATE FILE_COPY clone | complete | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | excl_after_writes_bytes | 5 | 1,847.3 MB (1,072.3 MB to 1,897.7 MB) |
| 3 TEMPLATE FILE_COPY clone | excl_at_fork_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | fork_files_left | 5 | 0 (0 to 0) |
| 3 TEMPLATE FILE_COPY clone | independent | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | left_src_other_bytes | 5 | 73,728 bytes (73,728 bytes to 73,728 bytes) |
| 3 TEMPLATE FILE_COPY clone | left_src_xact_bytes | 5 | 73,728 bytes (49,152 bytes to 212,992 bytes) |
| 3 TEMPLATE FILE_COPY clone | time_to_answer_ms | 5 | 94.0 ms (88.9 ms to 106.5 ms) |
| 3 TEMPLATE FILE_COPY clone | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | unacc_change_after_writes_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | unacc_change_at_fork_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | wal_at_fork_bytes | 5 | 10,176 bytes (10,176 bytes to 10,176 bytes) |
| 3 TEMPLATE FILE_COPY clone | wal_writes_bytes | 5 | 1,955.9 MB (1,052.2 MB to 2,015.9 MB) |
| 3 TEMPLATE FILE_COPY clone | write_tps | 5 | 2,241.08 (1,195.74 to 2,316.38) |
| 3 TEMPLATE FILE_COPY clone | write_xacts | 5 | 134,472 (71,747 to 138,990) |
| 3c TEMPLATE FILE_COPY copy | alloc_data_after_writes_bytes | 5 | 12,410.6 MB (12,015.5 MB to 12,523.0 MB) |
| 3c TEMPLATE FILE_COPY copy | alloc_data_at_fork_bytes | 5 | 10,670.8 MB (10,670.8 MB to 10,670.8 MB) |
| 3c TEMPLATE FILE_COPY copy | alloc_data_freed_on_drop_bytes | 5 | 12,410.2 MB (12,015.3 MB to 12,522.9 MB) |
| 3c TEMPLATE FILE_COPY copy | alloc_meta_after_writes_bytes | 5 | 84.2 MB (68.6 MB to 89.4 MB) |
| 3c TEMPLATE FILE_COPY copy | alloc_meta_at_fork_bytes | 5 | 12.7 MB (12.4 MB to 12.9 MB) |
| 3c TEMPLATE FILE_COPY copy | alloc_meta_freed_on_drop_bytes | 5 | 66.5 MB (55.6 MB to 70.0 MB) |
| 3c TEMPLATE FILE_COPY copy | complete | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | excl_after_writes_bytes | 5 | 10,693.4 MB (10,687.8 MB to 10,695.1 MB) |
| 3c TEMPLATE FILE_COPY copy | excl_at_fork_bytes | 5 | 10,670.7 MB (10,670.7 MB to 10,670.7 MB) |
| 3c TEMPLATE FILE_COPY copy | fork_files_left | 5 | 0 (0 to 0) |
| 3c TEMPLATE FILE_COPY copy | independent | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3c TEMPLATE FILE_COPY copy | left_src_other_bytes | 5 | 73,728 bytes (73,728 bytes to 73,728 bytes) |
| 3c TEMPLATE FILE_COPY copy | left_src_xact_bytes | 5 | 139,264 bytes (57,344 bytes to 294,912 bytes) |
| 3c TEMPLATE FILE_COPY copy | time_to_answer_ms | 5 | 6.84 s (6.58 s to 7.28 s) |
| 3c TEMPLATE FILE_COPY copy | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3c TEMPLATE FILE_COPY copy | unacc_change_after_writes_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3c TEMPLATE FILE_COPY copy | unacc_change_at_fork_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3c TEMPLATE FILE_COPY copy | wal_at_fork_bytes | 5 | 10,176 bytes (10,176 bytes to 11,112 bytes) |
| 3c TEMPLATE FILE_COPY copy | wal_writes_bytes | 5 | 1,823.3 MB (1,359.1 MB to 1,955.4 MB) |
| 3c TEMPLATE FILE_COPY copy | write_tps | 5 | 2,079.31 (1,541.04 to 2,237.8) |
| 3c TEMPLATE FILE_COPY copy | write_xacts | 5 | 124,769 (92,471 to 134,279) |
| 4 btrfs snapshot | alloc_data_after_writes_bytes | 5 | 1,956.0 MB (998.8 MB to 1,964.0 MB) |
| 4 btrfs snapshot | alloc_data_at_fork_bytes | 5 | 401,408 bytes (401,408 bytes to 401,408 bytes) |
| 4 btrfs snapshot | alloc_data_freed_on_drop_bytes | 5 | 1,956.0 MB (998.7 MB to 1,963.9 MB) |
| 4 btrfs snapshot | alloc_meta_after_writes_bytes | 5 | 81.9 MB (41.1 MB to 82.8 MB) |
| 4 btrfs snapshot | alloc_meta_at_fork_bytes | 5 | 212,992 bytes (212,992 bytes to 212,992 bytes) |
| 4 btrfs snapshot | alloc_meta_freed_on_drop_bytes | 5 | 81.7 MB (41.0 MB to 82.6 MB) |
| 4 btrfs snapshot | complete | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | excl_after_writes_bytes | 5 | 1,947.2 MB (997.6 MB to 1,955.4 MB) |
| 4 btrfs snapshot | excl_at_fork_bytes | 5 | 401,408 bytes (401,408 bytes to 401,408 bytes) |
| 4 btrfs snapshot | fork_files_left | 5 | 0 (0 to 0) |
| 4 btrfs snapshot | independent | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | left_src_other_bytes | 5 | 57,344 bytes (57,344 bytes to 57,344 bytes) |
| 4 btrfs snapshot | left_src_xact_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | time_to_answer_ms | 5 | 33.1 ms (31.8 ms to 41.2 ms) |
| 4 btrfs snapshot | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | unacc_change_after_writes_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | unacc_change_at_fork_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | wal_at_fork_bytes | 5 | 120 bytes (120 bytes to 120 bytes) |
| 4 btrfs snapshot | wal_writes_bytes | 5 | 2,072.7 MB (978.2 MB to 2,084.2 MB) |
| 4 btrfs snapshot | write_tps | 5 | 2,385.39 (1,103.88 to 2,397.99) |
| 4 btrfs snapshot | write_xacts | 5 | 143,130 (66,236 to 143,885) |
| 5 Neon branch | complete | 5 | 1 (1 to 1) |
| 5 Neon branch | independent | 5 | 1 (1 to 1) |
| 5 Neon branch | neon_local_after_writes_bytes | 5 | 742.8 MB (724.4 MB to 753.1 MB) |
| 5 Neon branch | neon_local_at_fork_bytes | 5 | 118,784 bytes (118,784 bytes to 126,976 bytes) |
| 5 Neon branch | neon_local_freed_on_drop_bytes | 5 | 745.1 MB (726.7 MB to 755.3 MB) |
| 5 Neon branch | neon_remote_after_writes_bytes | 5 | 1,162.2 MB (1,148.5 MB to 1,189.1 MB) |
| 5 Neon branch | neon_remote_at_fork_bytes | 5 | 118,784 bytes (118,784 bytes to 126,976 bytes) |
| 5 Neon branch | neon_remote_freed_on_drop_bytes | 5 | 1,162.2 MB (1,148.5 MB to 1,189.1 MB) |
| 5 Neon branch | neon_safekeeper_after_writes_bytes | 5 | 1,408.3 MB (1,395.6 MB to 1,478.9 MB) |
| 5 Neon branch | neon_safekeeper_at_fork_bytes | 5 | 29.6 MB (29.6 MB to 29.6 MB) |
| 5 Neon branch | neon_safekeeper_freed_on_drop_bytes | 5 | 1,408.3 MB (1,395.6 MB to 1,478.9 MB) |
| 5 Neon branch | time_to_answer_ms | 5 | 213.1 ms (209.3 ms to 221.6 ms) |
| 5 Neon branch | wal_at_fork_bytes | 5 | 26,288 bytes (26,288 bytes to 34,064 bytes) |
| 5 Neon branch | wal_writes_bytes | 5 | 459.4 MB (455.2 MB to 482.9 MB) |
| 5 Neon branch | write_tps | 5 | 353.485 (349.949 to 372.078) |
| 5 Neon branch | write_xacts | 5 | 21,209 (20,999 to 22,326) |
| 5 Neon source, never forked | wal_writes_bytes | 5 | 461.0 MB (460.3 MB to 465.2 MB) |
| 5 Neon source, never forked | write_tps | 5 | 354.593 (354.504 to 358.25) |
| 5 Neon source, never forked | write_xacts | 5 | 21,279 (21,272 to 21,495) |

## Idle source with unflushed changes, no session connected

| method | metric | n | median (min to max) |
|---|---|---|---|
| 1 pg_dump | pg_restore | complete | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | independent | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | time_to_answer_ms | 5 | 62.11 s (61.17 s to 62.98 s) |
| 1 pg_dump | pg_restore | wal_at_fork_bytes | 5 | 17,969.8 MB (17,838.2 MB to 17,984.1 MB) |
| 2 TEMPLATE WAL_LOG | complete | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | independent | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | time_to_answer_ms | 5 | 18.18 s (17.92 s to 18.79 s) |
| 2 TEMPLATE WAL_LOG | wal_at_fork_bytes | 5 | 10,488.5 MB (10,488.0 MB to 10,488.8 MB) |
| 3 TEMPLATE FILE_COPY clone | complete | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | independent | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | time_to_answer_ms | 5 | 807.5 ms (434.2 ms to 862.9 ms) |
| 3 TEMPLATE FILE_COPY clone | wal_at_fork_bytes | 5 | 10,176 bytes (10,176 bytes to 10,200 bytes) |
| 3c TEMPLATE FILE_COPY copy | complete | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | independent | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | time_to_answer_ms | 5 | 7.95 s (7.62 s to 8.12 s) |
| 3c TEMPLATE FILE_COPY copy | wal_at_fork_bytes | 5 | 10,200 bytes (10,176 bytes to 10,232 bytes) |
| 4 btrfs snapshot | complete | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | independent | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | time_to_answer_ms | 5 | 1.06 s (435.5 ms to 1.39 s) |
| 4 btrfs snapshot | wal_at_fork_bytes | 5 | 120 bytes (120 bytes to 120 bytes) |
| 5 Neon branch | complete | 5 | 1 (1 to 1) |
| 5 Neon branch | independent | 5 | 1 (1 to 1) |
| 5 Neon branch | time_to_answer_ms | 5 | 305.8 ms (275.0 ms to 329.5 ms) |
| 5 Neon branch | wal_at_fork_bytes | 5 | 50,008 bytes (41,288 bytes to 88,744 bytes) |

## Control: source not scanned before the fork (one repetition)

| method | metric | n | median (min to max) |
|---|---|---|---|
| 1 pg_dump | pg_restore | complete | 1 | 1 |
| 1 pg_dump | pg_restore | independent | 1 | 1 |
| 1 pg_dump | pg_restore | time_to_answer_ms | 1 | 58.04 s |
| 1 pg_dump | pg_restore | wal_at_fork_bytes | 1 | 17,778.0 MB |
| 2 TEMPLATE WAL_LOG | complete | 1 | 1 |
| 2 TEMPLATE WAL_LOG | independent | 1 | 1 |
| 2 TEMPLATE WAL_LOG | time_to_answer_ms | 1 | 15.34 s |
| 2 TEMPLATE WAL_LOG | wal_at_fork_bytes | 1 | 10,483.4 MB |
| 3 TEMPLATE FILE_COPY clone | complete | 1 | 1 |
| 3 TEMPLATE FILE_COPY clone | independent | 1 | 1 |
| 3 TEMPLATE FILE_COPY clone | time_to_answer_ms | 1 | 171.2 ms |
| 3 TEMPLATE FILE_COPY clone | wal_at_fork_bytes | 1 | 10,176 bytes |
| 3c TEMPLATE FILE_COPY copy | complete | 1 | 1 |
| 3c TEMPLATE FILE_COPY copy | independent | 1 | 1 |
| 3c TEMPLATE FILE_COPY copy | time_to_answer_ms | 1 | 8.88 s |
| 3c TEMPLATE FILE_COPY copy | wal_at_fork_bytes | 1 | 10,176 bytes |
| 4 btrfs snapshot | complete | 1 | 1 |
| 4 btrfs snapshot | independent | 1 | 1 |
| 4 btrfs snapshot | time_to_answer_ms | 1 | 43.7 ms |
| 4 btrfs snapshot | wal_at_fork_bytes | 1 | 120 bytes |

## Controls: two readings with nothing in between

| method | metric | n | median (min to max) |
|---|---|---|---|
| source, never forked | alloc_data_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| source, never forked | alloc_meta_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| source, never forked | unacc_change_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | alloc_data_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | alloc_meta_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | control_excl_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | unacc_change_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 2 TEMPLATE WAL_LOG | alloc_data_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 2 TEMPLATE WAL_LOG | alloc_meta_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 2 TEMPLATE WAL_LOG | control_excl_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 2 TEMPLATE WAL_LOG | unacc_change_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | alloc_data_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | alloc_meta_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | control_excl_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | unacc_change_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3c TEMPLATE FILE_COPY copy | alloc_data_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3c TEMPLATE FILE_COPY copy | alloc_meta_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3c TEMPLATE FILE_COPY copy | control_excl_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3c TEMPLATE FILE_COPY copy | unacc_change_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | alloc_data_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | alloc_meta_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | control_excl_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | unacc_change_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 5 Neon branch | neon_local_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 5 Neon branch | neon_remote_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 5 Neon branch | neon_safekeeper_control_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |

## Source under load (pgbench -c4 -j4 running during the fork)

| method | metric | n | median (min to max) |
|---|---|---|---|
| 1 pg_dump | pg_restore | alloc_data_after_load_bytes | 5 | 15,176.6 MB (14,858.5 MB to 16,308.9 MB) |
| 1 pg_dump | pg_restore | alloc_data_freed_on_drop_bytes | 5 | 10,682.8 MB (10,676.8 MB to 10,684.0 MB) |
| 1 pg_dump | pg_restore | alloc_data_left_on_source_bytes | 5 | 4,499.8 MB (4,176.5 MB to 5,626.1 MB) |
| 1 pg_dump | pg_restore | alloc_meta_after_load_bytes | 5 | 173.5 MB (158.5 MB to 201.0 MB) |
| 1 pg_dump | pg_restore | alloc_meta_freed_on_drop_bytes | 5 | 14.0 MB (13.7 MB to 14.3 MB) |
| 1 pg_dump | pg_restore | alloc_meta_left_on_source_bytes | 5 | 159.4 MB (144.8 MB to 186.8 MB) |
| 1 pg_dump | pg_restore | consistent | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | left_src_other_bytes | 5 | 4,499.5 MB (4,176.2 MB to 5,625.7 MB) |
| 1 pg_dump | pg_restore | left_src_xact_bytes | 5 | 344,064 bytes (270,336 bytes to 385,024 bytes) |
| 1 pg_dump | pg_restore | src_max_latency_ref_ms | 5 | 123.3 ms (106.2 ms to 177.3 ms) |
| 1 pg_dump | pg_restore | src_max_latency_window_ms | 5 | 319.5 ms (253.0 ms to 359.2 ms) |
| 1 pg_dump | pg_restore | src_ref_window_ms | 5 | 65.15 s (62.68 s to 66.79 s) |
| 1 pg_dump | pg_restore | src_tps_ref | 5 | 1,941.1 (811.2 to 2,120.1) |
| 1 pg_dump | pg_restore | src_tps_window | 5 | 317.6 (289 to 389.5) |
| 1 pg_dump | pg_restore | src_window_ms | 5 | 65.15 s (62.68 s to 66.79 s) |
| 1 pg_dump | pg_restore | time_to_answer_ms | 5 | 65.15 s (62.68 s to 66.79 s) |
| 1 pg_dump | pg_restore | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | wal_fork_start_to_load_end_bytes | 5 | 23,281.6 MB (21,932.4 MB to 24,764.9 MB) |
| 2 TEMPLATE WAL_LOG | refused | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | src_max_latency_ref_ms | 5 | 17.1 ms (11.8 ms to 121.1 ms) |
| 2 TEMPLATE WAL_LOG | src_max_latency_window_ms | 5 | 12.6 ms (11.5 ms to 31.0 ms) |
| 2 TEMPLATE WAL_LOG | src_ref_window_ms | 5 | 5.01 s (5.01 s to 5.02 s) |
| 2 TEMPLATE WAL_LOG | src_tps_ref | 5 | 982 (823.4 to 2,261.6) |
| 2 TEMPLATE WAL_LOG | src_tps_window | 5 | 846.4 (822.1 to 2,339.7) |
| 2 TEMPLATE WAL_LOG | src_window_ms | 5 | 5.01 s (5.01 s to 5.02 s) |
| 3 TEMPLATE FILE_COPY clone | refused | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | src_max_latency_ref_ms | 5 | 13.2 ms (6.1 ms to 111.7 ms) |
| 3 TEMPLATE FILE_COPY clone | src_max_latency_window_ms | 5 | 44.4 ms (13.9 ms to 56.1 ms) |
| 3 TEMPLATE FILE_COPY clone | src_ref_window_ms | 5 | 5.01 s (5.01 s to 5.02 s) |
| 3 TEMPLATE FILE_COPY clone | src_tps_ref | 5 | 1,097.9 (747.2 to 2,055.6) |
| 3 TEMPLATE FILE_COPY clone | src_tps_window | 5 | 1,510 (757.4 to 2,109.5) |
| 3 TEMPLATE FILE_COPY clone | src_window_ms | 5 | 5.01 s (5.01 s to 5.02 s) |
| 4 btrfs snapshot | alloc_data_after_load_bytes | 5 | 735.2 MB (662.3 MB to 1,822.0 MB) |
| 4 btrfs snapshot | alloc_data_freed_on_drop_bytes | 5 | 217.9 MB (209.7 MB to 626.9 MB) |
| 4 btrfs snapshot | alloc_data_left_on_source_bytes | 5 | 517.3 MB (452.6 MB to 1,195.2 MB) |
| 4 btrfs snapshot | alloc_meta_after_load_bytes | 5 | 22.6 MB (20.8 MB to 69.0 MB) |
| 4 btrfs snapshot | alloc_meta_freed_on_drop_bytes | 5 | 7.6 MB (6.9 MB to 20.3 MB) |
| 4 btrfs snapshot | alloc_meta_left_on_source_bytes | 5 | 15.0 MB (13.5 MB to 48.7 MB) |
| 4 btrfs snapshot | consistent | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | left_src_other_bytes | 5 | 517.2 MB (452.5 MB to 1,195.1 MB) |
| 4 btrfs snapshot | left_src_xact_bytes | 5 | 114,688 bytes (57,344 bytes to 139,264 bytes) |
| 4 btrfs snapshot | src_max_latency_ref_ms | 5 | 8.8 ms (7.4 ms to 27.2 ms) |
| 4 btrfs snapshot | src_max_latency_window_ms | 5 | 55.2 ms (47.9 ms to 91.0 ms) |
| 4 btrfs snapshot | src_ref_window_ms | 5 | 1.04 s (824.1 ms to 2.05 s) |
| 4 btrfs snapshot | src_tps_ref | 5 | 865.5 (747.9 to 2,431.1) |
| 4 btrfs snapshot | src_tps_window | 5 | 573.8 (440.1 to 1,110.1) |
| 4 btrfs snapshot | src_window_ms | 5 | 1.04 s (824.1 ms to 2.05 s) |
| 4 btrfs snapshot | time_to_answer_ms | 5 | 1.04 s (824.1 ms to 2.05 s) |
| 4 btrfs snapshot | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | wal_fork_start_to_load_end_bytes | 5 | 295.1 MB (239.2 MB to 575.1 MB) |
| 4b cp --reflink, live | alloc_data_after_load_bytes | 5 | 684.5 MB (651.5 MB to 1,785.6 MB) |
| 4b cp --reflink, live | alloc_data_freed_on_drop_bytes | 5 | 219.5 MB (209.7 MB to 607.8 MB) |
| 4b cp --reflink, live | alloc_data_left_on_source_bytes | 5 | 469.0 MB (441.8 MB to 1,177.8 MB) |
| 4b cp --reflink, live | alloc_meta_after_load_bytes | 5 | 21.8 MB (20.2 MB to 69.1 MB) |
| 4b cp --reflink, live | alloc_meta_freed_on_drop_bytes | 5 | 8.0 MB (7.5 MB to 19.6 MB) |
| 4b cp --reflink, live | alloc_meta_left_on_source_bytes | 5 | 14.0 MB (12.7 MB to 49.5 MB) |
| 4b cp --reflink, live | consistent | 5 | 1 (1 to 1) |
| 4b cp --reflink, live | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4b cp --reflink, live | left_src_other_bytes | 5 | 468.9 MB (441.7 MB to 1,177.7 MB) |
| 4b cp --reflink, live | left_src_xact_bytes | 5 | 106,496 bytes (24,576 bytes to 114,688 bytes) |
| 4b cp --reflink, live | src_max_latency_ref_ms | 5 | 11.9 ms (6.1 ms to 16.6 ms) |
| 4b cp --reflink, live | src_max_latency_window_ms | 5 | 55.0 ms (27.1 ms to 114.3 ms) |
| 4b cp --reflink, live | src_ref_window_ms | 5 | 4.25 s (2.93 s to 4.60 s) |
| 4b cp --reflink, live | src_tps_ref | 5 | 849.6 (796 to 2,400.5) |
| 4b cp --reflink, live | src_tps_window | 5 | 654.8 (590 to 1,321.8) |
| 4b cp --reflink, live | src_window_ms | 5 | 4.25 s (2.93 s to 4.60 s) |
| 4b cp --reflink, live | time_to_answer_ms | 5 | 4.25 s (2.93 s to 4.60 s) |
| 4b cp --reflink, live | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4b cp --reflink, live | wal_fork_start_to_load_end_bytes | 5 | 249.7 MB (228.7 MB to 587.5 MB) |
| 5 Neon branch | consistent | 5 | 1 (1 to 1) |
| 5 Neon branch | src_max_latency_ref_ms | 5 | 19.2 ms (18.0 ms to 22.8 ms) |
| 5 Neon branch | src_max_latency_window_ms | 5 | 33.0 ms (19.5 ms to 47.6 ms) |
| 5 Neon branch | src_ref_window_ms | 5 | 331.0 ms (291.9 ms to 367.1 ms) |
| 5 Neon branch | src_tps_ref | 5 | 419.5 (401.8 to 460.6) |
| 5 Neon branch | src_tps_window | 5 | 340.4 (329.4 to 362.3) |
| 5 Neon branch | src_window_ms | 5 | 331.0 ms (291.9 ms to 367.1 ms) |
| 5 Neon branch | time_to_answer_ms | 5 | 331.0 ms (291.9 ms to 367.1 ms) |
| 5 Neon branch | wal_fork_start_to_load_end_bytes | 5 | 164.0 MB (162.8 MB to 165.1 MB) |

## Source under the same load with no fork, windows placed as by the loaded unit of the same repetition

| method | metric | n | median (min to max) |
|---|---|---|---|
| 1 pg_dump | pg_restore | src_max_latency_ref_ms | 5 | 161.2 ms (61.7 ms to 179.6 ms) |
| 1 pg_dump | pg_restore | src_max_latency_window_ms | 5 | 184.4 ms (157.2 ms to 262.2 ms) |
| 1 pg_dump | pg_restore | src_ref_window_ms | 5 | 65.15 s (62.68 s to 66.79 s) |
| 1 pg_dump | pg_restore | src_tps_ref | 5 | 871.9 (795.9 to 2,138.7) |
| 1 pg_dump | pg_restore | src_tps_window | 5 | 884 (628.7 to 1,890.7) |
| 1 pg_dump | pg_restore | src_window_ms | 5 | 65.15 s (62.68 s to 66.79 s) |
| 2 TEMPLATE WAL_LOG | src_max_latency_ref_ms | 5 | 14.9 ms (11.6 ms to 28.0 ms) |
| 2 TEMPLATE WAL_LOG | src_max_latency_window_ms | 5 | 21.1 ms (11.8 ms to 56.6 ms) |
| 2 TEMPLATE WAL_LOG | src_ref_window_ms | 5 | 5.01 s (5.01 s to 5.02 s) |
| 2 TEMPLATE WAL_LOG | src_tps_ref | 5 | 842.8 (714.9 to 2,238.6) |
| 2 TEMPLATE WAL_LOG | src_tps_window | 5 | 830.6 (801.2 to 2,119.6) |
| 2 TEMPLATE WAL_LOG | src_window_ms | 5 | 5.01 s (5.01 s to 5.02 s) |
| 3 TEMPLATE FILE_COPY clone | src_max_latency_ref_ms | 5 | 11.5 ms (11.3 ms to 16.4 ms) |
| 3 TEMPLATE FILE_COPY clone | src_max_latency_window_ms | 5 | 12.1 ms (10.0 ms to 46.4 ms) |
| 3 TEMPLATE FILE_COPY clone | src_ref_window_ms | 5 | 5.01 s (5.01 s to 5.02 s) |
| 3 TEMPLATE FILE_COPY clone | src_tps_ref | 5 | 826.1 (808.5 to 2,310.1) |
| 3 TEMPLATE FILE_COPY clone | src_tps_window | 5 | 832.4 (801.9 to 2,373.3) |
| 3 TEMPLATE FILE_COPY clone | src_window_ms | 5 | 5.01 s (5.01 s to 5.02 s) |
| 4 btrfs snapshot | src_max_latency_ref_ms | 5 | 10.6 ms (8.5 ms to 16.4 ms) |
| 4 btrfs snapshot | src_max_latency_window_ms | 5 | 10.0 ms (6.4 ms to 11.9 ms) |
| 4 btrfs snapshot | src_ref_window_ms | 5 | 1.04 s (824.1 ms to 2.05 s) |
| 4 btrfs snapshot | src_tps_ref | 5 | 833.5 (799 to 2,361.3) |
| 4 btrfs snapshot | src_tps_window | 5 | 853.4 (782.8 to 2,405) |
| 4 btrfs snapshot | src_window_ms | 5 | 1.04 s (824.1 ms to 2.05 s) |
| 4b cp --reflink, live | src_max_latency_ref_ms | 5 | 11.5 ms (11.3 ms to 16.4 ms) |
| 4b cp --reflink, live | src_max_latency_window_ms | 5 | 11.9 ms (10.0 ms to 40.8 ms) |
| 4b cp --reflink, live | src_ref_window_ms | 5 | 4.25 s (2.93 s to 4.60 s) |
| 4b cp --reflink, live | src_tps_ref | 5 | 823.9 (810.4 to 2,354.8) |
| 4b cp --reflink, live | src_tps_window | 5 | 827.6 (800.1 to 2,400.7) |
| 4b cp --reflink, live | src_window_ms | 5 | 4.25 s (2.93 s to 4.60 s) |
| 5 Neon branch | src_max_latency_ref_ms | 5 | 18.0 ms (16.8 ms to 24.3 ms) |
| 5 Neon branch | src_max_latency_window_ms | 5 | 19.3 ms (18.1 ms to 21.3 ms) |
| 5 Neon branch | src_ref_window_ms | 5 | 331.0 ms (291.9 ms to 367.1 ms) |
| 5 Neon branch | src_tps_ref | 5 | 417.7 (389.7 to 435.1) |
| 5 Neon branch | src_tps_window | 5 | 407.8 (403.1 to 415.8) |
| 5 Neon branch | src_window_ms | 5 | 331.0 ms (291.9 ms to 367.1 ms) |

Readings with removed WAL segments still open (held_wal_segments): 16 of 447 readings; 16 of them counted bytes of them as WAL (held_wal_bytes), largest 16,809,984 bytes. Their metadata is not adjusted: a metadata figure built from such a reading is within +- the sum of its two readings' bounds (held_wal_meta_bound_<figure>_bytes), not exact: 12 figures, largest 98,304 bytes

## Left in the source cluster by an idle unit, beside the transactions of its write test

Allocated after the drop minus before the fork, WAL excluded (left_src_*), with the write test's transactions; median (min to max) over the repetitions, in bytes.

| method | n | transaction status (left_src_xact) | rest of the source (left_src_other) | write-test transactions | transaction status per write-test transaction |
|---|---|---|---|---|---|
| source, never forked | 5 | 98,304 (65,536 to 163,840) | 1,897,324,544 (1,231,994,880 to 2,079,268,864) | 138,236 (83,713 to 154,402) | 0.85 (0.47 to 1.66) |
| 1 pg_dump | pg_restore | 5 | 131,072 (49,152 to 253,952) | 221,184 (221,184 to 221,184) | 118,620 (92,802 to 146,374) | 1.41 (0.38 to 2.14) |
| 2 TEMPLATE WAL_LOG | 5 | 245,760 (24,576 to 270,336) | 73,728 (73,728 to 73,728) | 65,127 (58,009 to 123,122) | 2.20 (0.38 to 4.24) |
| 3 TEMPLATE FILE_COPY clone | 5 | 73,728 (49,152 to 212,992) | 73,728 (73,728 to 73,728) | 134,472 (71,747 to 138,990) | 0.59 (0.49 to 1.95) |
| 3c TEMPLATE FILE_COPY copy | 5 | 139,264 (57,344 to 294,912) | 73,728 (73,728 to 73,728) | 124,769 (92,471 to 134,279) | 1.48 (0.43 to 2.28) |
| 4 btrfs snapshot | 5 | 0 (0 to 0) | 57,344 (57,344 to 57,344) | 143,130 (66,236 to 143,885) | 0.00 (0.00 to 0.00) |

## The source during the fork against the same windows with no fork

Ratio of the fork window to the reference window just before it, median (min to max) over the repetitions; the no-fork column is the spread of the load alone.

| method | throughput, during the fork | throughput, no fork | slowest transaction, during the fork | slowest transaction, no fork |
|---|---|---|---|---|
| 1 pg_dump | pg_restore | 0.163619 (0.136314 to 0.406805) | 0.872346 (0.49716 to 1.52173) | 2.38235 (1.51816 to 2.97107) | 1.34623 (1.02645 to 2.54537) |
| 2 TEMPLATE WAL_LOG | 1.02793 (0.821125 to 1.14674) | 0.955505 (0.88012 to 1.16184) | 0.887662 (0.103806 to 1.33394) | 1.49487 (0.962906 to 2.01697) |
| 3 TEMPLATE FILE_COPY clone | 1.03559 (0.965022 to 1.94262) | 0.977453 (0.970706 to 1.34657) | 3.67509 (0.124289 to 7.63711) | 1.03931 (0.863337 to 2.82584) |
| 4 btrfs snapshot | 0.541556 (0.421743 to 0.662969) | 1.01851 (0.939172 to 1.15282) | 5.87264 (3.34889 to 7.78274) | 0.937975 (0.39033 to 1.23493) |
| 4b cp --reflink, live | 0.73564 (0.438534 to 0.776842) | 0.976404 (0.974754 to 1.0728) | 6.88944 (2.3439 to 8.77991) | 1.01821 (0.826863 to 2.48727) |
| 5 Neon branch | 0.814939 (0.715154 to 0.864609) | 0.967131 (0.937026 to 1.04645) | 1.55777 (0.85162 to 2.47111) | 1.05929 (0.751652 to 1.26601) |

## Series: forks made one after another (fan: each from the source; chain: each from the previous)

| method | mode | forks made | stopped by |
|---|---|---|---|
| 1 pg_dump | pg_restore | chain | 7 (7 to 7) | limit: disk: 13117513728 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve); limit: disk: 13147385856 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve); limit: disk: 13225701376 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve); limit: disk: 13407465472 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve); limit: disk: 13850988544 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve) |
| 1 pg_dump | pg_restore | fan | 7 (7 to 7) | limit: disk: 13343784960 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve); limit: disk: 13626568704 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve); limit: disk: 13799587840 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve); limit: disk: 14220587008 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve); limit: disk: 14789984256 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve) |
| 2 TEMPLATE WAL_LOG | chain | 8 (7 to 8) | limit: disk: 15972601856 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve); limit: disk: 16384593920 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve); limit: disk: 4551520256 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve); limit: disk: 4817825792 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve); limit: disk: 5673562112 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve) |
| 2 TEMPLATE WAL_LOG | fan | 7 (7 to 8) | limit: disk: 15587897344 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve); limit: disk: 16498151424 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve); limit: disk: 16698028032 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve); limit: disk: 4833275904 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve); limit: disk: 5589774336 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve) |
| 3 TEMPLATE FILE_COPY clone | chain | 100 (100 to 100) | planned: all 100 forks made |
| 3 TEMPLATE FILE_COPY clone | fan | 100 (100 to 100) | planned: all 100 forks made |
| 3c TEMPLATE FILE_COPY copy | chain | 7 (7 to 7) | limit: disk: 14489358336 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve) |
| 3c TEMPLATE FILE_COPY copy | fan | 7 (7 to 7) | limit: disk: 14490406912 bytes free (btrfs filesystem usage -b, Free (estimated)) < 16871942238 needed (1.3 x 10670724799 database bytes + 3000000000 reserve) |
| 4 btrfs snapshot | chain | 100 (100 to 100) | planned: all 100 forks made |
| 4 btrfs snapshot | fan_running | 2 (2 to 2) | limit: memory: MemAvailable 2391371776 bytes (/proc/meminfo) < 700000000 floor + 1783554048 verify reserve (3 forks to verify with fork 3 x 594518016 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 2 of 2 forks verified, reserve 1189036032 bytes (2 x 594518016 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 2402578432 bytes (/proc/meminfo) < 700000000 floor + 1927004160 verify reserve (3 forks to verify with fork 3 x 642334720 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 2 of 2 forks verified, reserve 1284669440 bytes (2 x 642334720 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 2414256128 bytes (/proc/meminfo) < 700000000 floor + 1903398912 verify reserve (3 forks to verify with fork 3 x 634466304 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 2 of 2 forks verified, reserve 1268932608 bytes (2 x 634466304 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 2433056768 bytes (/proc/meminfo) < 700000000 floor + 1925074944 verify reserve (3 forks to verify with fork 3 x 641691648 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 2 of 2 forks verified, reserve 1283383296 bytes (2 x 641691648 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 2441093120 bytes (/proc/meminfo) < 700000000 floor + 1996468224 verify reserve (3 forks to verify with fork 3 x 665489408 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 2 of 2 forks verified, reserve 1330978816 bytes (2 x 665489408 bytes, the largest fall of MemAvailable while verifying fork 1) |
| 4 btrfs snapshot | fan_stopped | 100 (100 to 100) | planned: all 100 forks made |
| 5 Neon branch | chain | 100 (100 to 100) | planned: all 100 forks made |
| 5 Neon branch | fan_running | 41 (41 to 44) | limit: memory: MemAvailable 802525184 bytes (/proc/meminfo) < 700000000 floor + 140148736 verify reserve (4 forks to verify with fork 45 x 35037184 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 140148736 bytes (4 x 35037184 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 808382464 bytes (/proc/meminfo) < 700000000 floor + 185647104 verify reserve (4 forks to verify with fork 44 x 46411776 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 185647104 bytes (4 x 46411776 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 890925056 bytes (/proc/meminfo) < 700000000 floor + 191774720 verify reserve (4 forks to verify with fork 42 x 47943680 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 191774720 bytes (4 x 47943680 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 936710144 bytes (/proc/meminfo) < 700000000 floor + 243220480 verify reserve (4 forks to verify with fork 42 x 60805120 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 243220480 bytes (4 x 60805120 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 952786944 bytes (/proc/meminfo) < 700000000 floor + 278609920 verify reserve (4 forks to verify with fork 42 x 69652480 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 278609920 bytes (4 x 69652480 bytes, the largest fall of MemAvailable while verifying fork 1) |
| 5 Neon branch | fan_stopped | 100 (100 to 100) | planned: all 100 forks made |

| method | mode | metric | fork k | n | median (min to max) |
|---|---|---|---|---|---|
| 1 pg_dump | pg_restore | chain | alloc_data_remaining_bytes | 1 | 5 | 10,671.3 MB (10,671.3 MB to 10,671.3 MB) |
| 1 pg_dump | pg_restore | chain | alloc_data_remaining_bytes | 7 | 5 | 74,699.1 MB (74,699.1 MB to 74,699.1 MB) |
| 1 pg_dump | pg_restore | chain | alloc_meta_remaining_bytes | 1 | 5 | 13.6 MB (13.3 MB to 13.9 MB) |
| 1 pg_dump | pg_restore | chain | alloc_meta_remaining_bytes | 7 | 5 | 93.1 MB (92.5 MB to 93.5 MB) |
| 1 pg_dump | pg_restore | chain | complete | 1 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | complete | 2 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | complete | 7 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | excl_total_bytes | 1 | 5 | 10,670.6 MB (10,670.6 MB to 10,670.6 MB) |
| 1 pg_dump | pg_restore | chain | excl_total_bytes | 7 | 5 | 74,694.4 MB (74,694.4 MB to 74,694.4 MB) |
| 1 pg_dump | pg_restore | chain | independent | 1 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | independent | 2 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | independent | 7 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | time_to_answer_ms | 1 | 5 | 60.24 s (60.13 s to 62.10 s) |
| 1 pg_dump | pg_restore | chain | time_to_answer_ms | 2 | 5 | 59.49 s (59.12 s to 60.72 s) |
| 1 pg_dump | pg_restore | chain | time_to_answer_ms | 7 | 5 | 63.38 s (62.86 s to 64.61 s) |
| 1 pg_dump | pg_restore | fan | alloc_data_remaining_bytes | 1 | 5 | 10,671.3 MB (10,671.3 MB to 10,671.3 MB) |
| 1 pg_dump | pg_restore | fan | alloc_data_remaining_bytes | 7 | 5 | 74,698.9 MB (74,698.9 MB to 74,699.0 MB) |
| 1 pg_dump | pg_restore | fan | alloc_meta_remaining_bytes | 1 | 5 | 13.6 MB (13.5 MB to 13.9 MB) |
| 1 pg_dump | pg_restore | fan | alloc_meta_remaining_bytes | 7 | 5 | 93.6 MB (92.3 MB to 94.2 MB) |
| 1 pg_dump | pg_restore | fan | complete | 1 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | complete | 2 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | complete | 7 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | excl_total_bytes | 1 | 5 | 10,670.6 MB (10,670.6 MB to 10,670.6 MB) |
| 1 pg_dump | pg_restore | fan | excl_total_bytes | 7 | 5 | 74,694.4 MB (74,694.4 MB to 74,694.4 MB) |
| 1 pg_dump | pg_restore | fan | independent | 1 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | independent | 2 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | independent | 7 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | time_to_answer_ms | 1 | 5 | 60.44 s (59.37 s to 60.67 s) |
| 1 pg_dump | pg_restore | fan | time_to_answer_ms | 2 | 5 | 59.74 s (59.19 s to 61.40 s) |
| 1 pg_dump | pg_restore | fan | time_to_answer_ms | 7 | 5 | 62.87 s (62.72 s to 64.33 s) |
| 2 TEMPLATE WAL_LOG | chain | alloc_data_remaining_bytes | 1 | 5 | 10,670.8 MB (10,670.8 MB to 10,670.8 MB) |
| 2 TEMPLATE WAL_LOG | chain | alloc_data_remaining_bytes | 7 | 2 | 74,695.4 MB (74,695.4 MB to 74,695.4 MB) |
| 2 TEMPLATE WAL_LOG | chain | alloc_data_remaining_bytes | 8 | 3 | 85,366.1 MB (85,366.1 MB to 85,366.1 MB) |
| 2 TEMPLATE WAL_LOG | chain | alloc_meta_remaining_bytes | 1 | 5 | 12.4 MB (12.2 MB to 12.6 MB) |
| 2 TEMPLATE WAL_LOG | chain | alloc_meta_remaining_bytes | 7 | 2 | 85.3 MB (85.2 MB to 85.5 MB) |
| 2 TEMPLATE WAL_LOG | chain | alloc_meta_remaining_bytes | 8 | 3 | 97.1 MB (97.0 MB to 98.3 MB) |
| 2 TEMPLATE WAL_LOG | chain | complete | 1 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | complete | 2 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | complete | 7 | 2 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | complete | 8 | 3 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | excl_total_bytes | 1 | 5 | 10,670.7 MB (10,670.7 MB to 10,670.7 MB) |
| 2 TEMPLATE WAL_LOG | chain | excl_total_bytes | 7 | 2 | 74,695.2 MB (74,695.2 MB to 74,695.2 MB) |
| 2 TEMPLATE WAL_LOG | chain | excl_total_bytes | 8 | 3 | 85,365.9 MB (85,365.9 MB to 85,365.9 MB) |
| 2 TEMPLATE WAL_LOG | chain | independent | 1 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | independent | 2 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | independent | 7 | 2 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | independent | 8 | 3 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | time_to_answer_ms | 1 | 5 | 16.92 s (16.71 s to 17.17 s) |
| 2 TEMPLATE WAL_LOG | chain | time_to_answer_ms | 2 | 5 | 16.81 s (16.24 s to 17.07 s) |
| 2 TEMPLATE WAL_LOG | chain | time_to_answer_ms | 8 | 3 | 17.74 s (17.70 s to 18.07 s) |
| 2 TEMPLATE WAL_LOG | fan | alloc_data_remaining_bytes | 1 | 5 | 10,670.8 MB (10,670.8 MB to 10,670.8 MB) |
| 2 TEMPLATE WAL_LOG | fan | alloc_data_remaining_bytes | 7 | 3 | 74,695.3 MB (74,695.3 MB to 74,695.3 MB) |
| 2 TEMPLATE WAL_LOG | fan | alloc_data_remaining_bytes | 8 | 2 | 85,366.1 MB (85,366.1 MB to 85,366.1 MB) |
| 2 TEMPLATE WAL_LOG | fan | alloc_meta_remaining_bytes | 1 | 5 | 12.5 MB (12.4 MB to 12.7 MB) |
| 2 TEMPLATE WAL_LOG | fan | alloc_meta_remaining_bytes | 7 | 3 | 85.0 MB (85.0 MB to 85.9 MB) |
| 2 TEMPLATE WAL_LOG | fan | alloc_meta_remaining_bytes | 8 | 2 | 98.7 MB (98.7 MB to 98.7 MB) |
| 2 TEMPLATE WAL_LOG | fan | complete | 1 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | complete | 2 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | complete | 7 | 3 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | complete | 8 | 2 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | excl_total_bytes | 1 | 5 | 10,670.7 MB (10,670.7 MB to 10,670.7 MB) |
| 2 TEMPLATE WAL_LOG | fan | excl_total_bytes | 7 | 3 | 74,695.2 MB (74,695.2 MB to 74,695.2 MB) |
| 2 TEMPLATE WAL_LOG | fan | excl_total_bytes | 8 | 2 | 85,365.9 MB (85,365.9 MB to 85,365.9 MB) |
| 2 TEMPLATE WAL_LOG | fan | independent | 1 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | independent | 2 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | independent | 7 | 3 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | independent | 8 | 2 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | time_to_answer_ms | 1 | 5 | 17.89 s (17.59 s to 18.03 s) |
| 2 TEMPLATE WAL_LOG | fan | time_to_answer_ms | 2 | 5 | 16.30 s (15.53 s to 16.76 s) |
| 2 TEMPLATE WAL_LOG | fan | time_to_answer_ms | 8 | 2 | 16.85 s (16.83 s to 16.87 s) |
| 3 TEMPLATE FILE_COPY clone | chain | alloc_data_remaining_bytes | 1 | 5 | 57,344 bytes (57,344 bytes to 57,344 bytes) |
| 3 TEMPLATE FILE_COPY clone | chain | alloc_data_remaining_bytes | 10 | 5 | 229,376 bytes (229,376 bytes to 229,376 bytes) |
| 3 TEMPLATE FILE_COPY clone | chain | alloc_data_remaining_bytes | 100 | 5 | 344,064 bytes (344,064 bytes to 344,064 bytes) |
| 3 TEMPLATE FILE_COPY clone | chain | alloc_meta_remaining_bytes | 1 | 5 | 983,040 bytes (966,656 bytes to 1.0 MB) |
| 3 TEMPLATE FILE_COPY clone | chain | alloc_meta_remaining_bytes | 10 | 5 | 9.6 MB (9.6 MB to 9.7 MB) |
| 3 TEMPLATE FILE_COPY clone | chain | alloc_meta_remaining_bytes | 100 | 5 | 97.6 MB (97.4 MB to 97.8 MB) |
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
| 3 TEMPLATE FILE_COPY clone | chain | time_to_answer_ms | 1 | 5 | 86.1 ms (85.1 ms to 97.3 ms) |
| 3 TEMPLATE FILE_COPY clone | chain | time_to_answer_ms | 2 | 5 | 88.6 ms (88.2 ms to 93.1 ms) |
| 3 TEMPLATE FILE_COPY clone | chain | time_to_answer_ms | 10 | 5 | 96.7 ms (90.7 ms to 106.3 ms) |
| 3 TEMPLATE FILE_COPY clone | chain | time_to_answer_ms | 100 | 5 | 98.6 ms (93.4 ms to 104.5 ms) |
| 3 TEMPLATE FILE_COPY clone | fan | alloc_data_remaining_bytes | 1 | 5 | 57,344 bytes (57,344 bytes to 57,344 bytes) |
| 3 TEMPLATE FILE_COPY clone | fan | alloc_data_remaining_bytes | 10 | 5 | 172,032 bytes (172,032 bytes to 172,032 bytes) |
| 3 TEMPLATE FILE_COPY clone | fan | alloc_data_remaining_bytes | 100 | 5 | 229,376 bytes (229,376 bytes to 229,376 bytes) |
| 3 TEMPLATE FILE_COPY clone | fan | alloc_meta_remaining_bytes | 1 | 5 | 966,656 bytes (950,272 bytes to 1.0 MB) |
| 3 TEMPLATE FILE_COPY clone | fan | alloc_meta_remaining_bytes | 10 | 5 | 9.7 MB (9.6 MB to 9.7 MB) |
| 3 TEMPLATE FILE_COPY clone | fan | alloc_meta_remaining_bytes | 100 | 5 | 97.8 MB (97.6 MB to 98.0 MB) |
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
| 3 TEMPLATE FILE_COPY clone | fan | time_to_answer_ms | 1 | 5 | 92.1 ms (89.5 ms to 160.1 ms) |
| 3 TEMPLATE FILE_COPY clone | fan | time_to_answer_ms | 2 | 5 | 90.1 ms (86.4 ms to 161.8 ms) |
| 3 TEMPLATE FILE_COPY clone | fan | time_to_answer_ms | 10 | 5 | 105.0 ms (91.7 ms to 106.8 ms) |
| 3 TEMPLATE FILE_COPY clone | fan | time_to_answer_ms | 100 | 5 | 99.2 ms (88.3 ms to 104.3 ms) |
| 3c TEMPLATE FILE_COPY copy | chain | alloc_data_remaining_bytes | 1 | 5 | 10,670.8 MB (10,670.8 MB to 10,670.8 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | alloc_data_remaining_bytes | 7 | 5 | 74,695.4 MB (74,695.4 MB to 74,695.4 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | alloc_meta_remaining_bytes | 1 | 5 | 12.6 MB (12.5 MB to 12.8 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | alloc_meta_remaining_bytes | 7 | 5 | 95.6 MB (95.1 MB to 97.2 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | complete | 1 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | complete | 2 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | complete | 7 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | excl_total_bytes | 1 | 5 | 10,670.7 MB (10,670.7 MB to 10,670.7 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | excl_total_bytes | 7 | 5 | 74,695.2 MB (74,695.2 MB to 74,695.2 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | independent | 1 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | independent | 2 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | independent | 7 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | time_to_answer_ms | 1 | 5 | 5.71 s (5.24 s to 6.54 s) |
| 3c TEMPLATE FILE_COPY copy | chain | time_to_answer_ms | 2 | 5 | 7.49 s (5.94 s to 9.64 s) |
| 3c TEMPLATE FILE_COPY copy | chain | time_to_answer_ms | 7 | 5 | 6.53 s (6.22 s to 6.73 s) |
| 3c TEMPLATE FILE_COPY copy | fan | alloc_data_remaining_bytes | 1 | 5 | 10,670.8 MB (10,670.8 MB to 10,670.8 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | alloc_data_remaining_bytes | 7 | 5 | 74,695.3 MB (74,695.3 MB to 74,695.3 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | alloc_meta_remaining_bytes | 1 | 5 | 13.0 MB (12.7 MB to 13.1 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | alloc_meta_remaining_bytes | 7 | 5 | 90.0 MB (89.8 MB to 90.2 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | complete | 1 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | complete | 2 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | complete | 7 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | excl_total_bytes | 1 | 5 | 10,670.7 MB (10,670.7 MB to 10,670.7 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | excl_total_bytes | 7 | 5 | 74,695.2 MB (74,695.2 MB to 74,695.2 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | independent | 1 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | independent | 2 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | independent | 7 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | time_to_answer_ms | 1 | 5 | 6.22 s (6.07 s to 6.59 s) |
| 3c TEMPLATE FILE_COPY copy | fan | time_to_answer_ms | 2 | 5 | 6.05 s (5.93 s to 6.24 s) |
| 3c TEMPLATE FILE_COPY copy | fan | time_to_answer_ms | 7 | 5 | 5.67 s (5.48 s to 5.84 s) |
| 4 btrfs snapshot | chain | alloc_data_remaining_bytes | 1 | 5 | 364,544 bytes (364,544 bytes to 364,544 bytes) |
| 4 btrfs snapshot | chain | alloc_data_remaining_bytes | 10 | 5 | 3.3 MB (3.3 MB to 3.3 MB) |
| 4 btrfs snapshot | chain | alloc_data_remaining_bytes | 100 | 5 | 30.4 MB (30.4 MB to 30.4 MB) |
| 4 btrfs snapshot | chain | alloc_meta_remaining_bytes | 1 | 5 | 245,760 bytes (229,376 bytes to 245,760 bytes) |
| 4 btrfs snapshot | chain | alloc_meta_remaining_bytes | 10 | 5 | 1.8 MB (1.6 MB to 1.8 MB) |
| 4 btrfs snapshot | chain | alloc_meta_remaining_bytes | 100 | 5 | 16.3 MB (16.1 MB to 17.2 MB) |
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
| 4 btrfs snapshot | chain | time_to_answer_ms | 1 | 5 | 38.1 ms (35.1 ms to 44.3 ms) |
| 4 btrfs snapshot | chain | time_to_answer_ms | 2 | 5 | 41.2 ms (31.4 ms to 60.6 ms) |
| 4 btrfs snapshot | chain | time_to_answer_ms | 10 | 5 | 32.0 ms (31.5 ms to 33.9 ms) |
| 4 btrfs snapshot | chain | time_to_answer_ms | 100 | 5 | 32.8 ms (31.8 ms to 34.0 ms) |
| 4 btrfs snapshot | fan_running | alloc_data_remaining_bytes | 1 | 5 | 458,752 bytes (458,752 bytes to 458,752 bytes) |
| 4 btrfs snapshot | fan_running | alloc_data_remaining_bytes | 2 | 5 | 917,504 bytes (917,504 bytes to 917,504 bytes) |
| 4 btrfs snapshot | fan_running | alloc_meta_remaining_bytes | 1 | 5 | 229,376 bytes (212,992 bytes to 278,528 bytes) |
| 4 btrfs snapshot | fan_running | alloc_meta_remaining_bytes | 2 | 5 | 458,752 bytes (425,984 bytes to 540,672 bytes) |
| 4 btrfs snapshot | fan_running | complete | 1 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_running | complete | 2 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_running | excl_total_bytes | 1 | 5 | 458,752 bytes (458,752 bytes to 458,752 bytes) |
| 4 btrfs snapshot | fan_running | excl_total_bytes | 2 | 5 | 917,504 bytes (917,504 bytes to 917,504 bytes) |
| 4 btrfs snapshot | fan_running | independent | 1 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_running | independent | 2 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_running | mem_available_after_verify_bytes | 2 | 5 | 1,857.8 MB (1,838.4 MB to 1,893.5 MB) |
| 4 btrfs snapshot | fan_running | time_to_answer_ms | 1 | 5 | 37.3 ms (32.4 ms to 40.9 ms) |
| 4 btrfs snapshot | fan_running | time_to_answer_ms | 2 | 5 | 37.0 ms (35.8 ms to 43.3 ms) |
| 4 btrfs snapshot | fan_running | verify_mem_drop_bytes | 1 | 5 | 641.7 MB (594.5 MB to 665.5 MB) |
| 4 btrfs snapshot | fan_stopped | alloc_data_remaining_bytes | 1 | 5 | 364,544 bytes (364,544 bytes to 364,544 bytes) |
| 4 btrfs snapshot | fan_stopped | alloc_data_remaining_bytes | 10 | 5 | 3.2 MB (3.2 MB to 3.2 MB) |
| 4 btrfs snapshot | fan_stopped | alloc_data_remaining_bytes | 100 | 5 | 30.2 MB (30.2 MB to 30.2 MB) |
| 4 btrfs snapshot | fan_stopped | alloc_meta_remaining_bytes | 1 | 5 | 245,760 bytes (212,992 bytes to 262,144 bytes) |
| 4 btrfs snapshot | fan_stopped | alloc_meta_remaining_bytes | 10 | 5 | 2.1 MB (2.1 MB to 2.4 MB) |
| 4 btrfs snapshot | fan_stopped | alloc_meta_remaining_bytes | 100 | 5 | 21.4 MB (21.1 MB to 23.4 MB) |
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
| 4 btrfs snapshot | fan_stopped | time_to_answer_ms | 1 | 5 | 33.8 ms (32.0 ms to 35.1 ms) |
| 4 btrfs snapshot | fan_stopped | time_to_answer_ms | 2 | 5 | 30.5 ms (29.4 ms to 32.6 ms) |
| 4 btrfs snapshot | fan_stopped | time_to_answer_ms | 10 | 5 | 32.2 ms (30.3 ms to 33.8 ms) |
| 4 btrfs snapshot | fan_stopped | time_to_answer_ms | 100 | 5 | 34.6 ms (31.3 ms to 37.5 ms) |
| 5 Neon branch | chain | complete | 1 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | complete | 2 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | complete | 10 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | complete | 100 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | independent | 1 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | independent | 2 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | independent | 10 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | independent | 100 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | neon_local_total_bytes | 1 | 5 | 405,504 bytes (405,504 bytes to 405,504 bytes) |
| 5 Neon branch | chain | neon_local_total_bytes | 10 | 5 | 2.1 MB (2.1 MB to 2.1 MB) |
| 5 Neon branch | chain | neon_local_total_bytes | 100 | 5 | 7.6 MB (7.6 MB to 7.7 MB) |
| 5 Neon branch | chain | neon_remote_total_bytes | 1 | 5 | 405,504 bytes (405,504 bytes to 405,504 bytes) |
| 5 Neon branch | chain | neon_remote_total_bytes | 10 | 5 | 2.1 MB (2.1 MB to 2.1 MB) |
| 5 Neon branch | chain | neon_remote_total_bytes | 100 | 5 | 7.6 MB (7.6 MB to 7.7 MB) |
| 5 Neon branch | chain | neon_safekeeper_total_bytes | 1 | 5 | 29.9 MB (29.9 MB to 29.9 MB) |
| 5 Neon branch | chain | neon_safekeeper_total_bytes | 10 | 5 | 301.5 MB (301.4 MB to 301.5 MB) |
| 5 Neon branch | chain | neon_safekeeper_total_bytes | 100 | 5 | 3,322.9 MB (3,322.9 MB to 3,324.7 MB) |
| 5 Neon branch | chain | time_to_answer_ms | 1 | 5 | 222.3 ms (211.9 ms to 247.2 ms) |
| 5 Neon branch | chain | time_to_answer_ms | 2 | 5 | 232.7 ms (218.9 ms to 259.5 ms) |
| 5 Neon branch | chain | time_to_answer_ms | 10 | 5 | 214.1 ms (200.1 ms to 223.0 ms) |
| 5 Neon branch | chain | time_to_answer_ms | 100 | 5 | 350.7 ms (291.8 ms to 360.9 ms) |
| 5 Neon branch | fan_running | complete | 1 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_running | complete | 2 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_running | complete | 10 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_running | complete | 41 | 3 | 1 (1 to 1) |
| 5 Neon branch | fan_running | complete | 43 | 1 | 1 |
| 5 Neon branch | fan_running | complete | 44 | 1 | 1 |
| 5 Neon branch | fan_running | independent | 1 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_running | independent | 2 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_running | independent | 10 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_running | independent | 41 | 3 | 1 (1 to 1) |
| 5 Neon branch | fan_running | independent | 43 | 1 | 1 |
| 5 Neon branch | fan_running | independent | 44 | 1 | 1 |
| 5 Neon branch | fan_running | mem_available_after_verify_bytes | 41 | 3 | 1,006.4 MB (991.0 MB to 1,016.0 MB) |
| 5 Neon branch | fan_running | mem_available_after_verify_bytes | 43 | 1 | 866.8 MB |
| 5 Neon branch | fan_running | mem_available_after_verify_bytes | 44 | 1 | 827.5 MB |
| 5 Neon branch | fan_running | neon_local_total_bytes | 1 | 5 | 315,392 bytes (315,392 bytes to 315,392 bytes) |
| 5 Neon branch | fan_running | neon_local_total_bytes | 10 | 5 | 1.9 MB (1.9 MB to 1.9 MB) |
| 5 Neon branch | fan_running | neon_local_total_bytes | 41 | 3 | 6.7 MB (6.7 MB to 6.8 MB) |
| 5 Neon branch | fan_running | neon_local_total_bytes | 43 | 1 | 7.1 MB |
| 5 Neon branch | fan_running | neon_local_total_bytes | 44 | 1 | 7.2 MB |
| 5 Neon branch | fan_running | neon_remote_total_bytes | 1 | 5 | 315,392 bytes (315,392 bytes to 315,392 bytes) |
| 5 Neon branch | fan_running | neon_remote_total_bytes | 10 | 5 | 1.9 MB (1.9 MB to 1.9 MB) |
| 5 Neon branch | fan_running | neon_remote_total_bytes | 41 | 3 | 6.7 MB (6.7 MB to 6.8 MB) |
| 5 Neon branch | fan_running | neon_remote_total_bytes | 43 | 1 | 7.1 MB |
| 5 Neon branch | fan_running | neon_remote_total_bytes | 44 | 1 | 7.2 MB |
| 5 Neon branch | fan_running | neon_safekeeper_total_bytes | 1 | 5 | 29.8 MB (29.8 MB to 29.8 MB) |
| 5 Neon branch | fan_running | neon_safekeeper_total_bytes | 10 | 5 | 298.9 MB (298.9 MB to 299.2 MB) |
| 5 Neon branch | fan_running | neon_safekeeper_total_bytes | 41 | 3 | 1,225.1 MB (1,225.1 MB to 1,226.1 MB) |
| 5 Neon branch | fan_running | neon_safekeeper_total_bytes | 43 | 1 | 1,284.8 MB |
| 5 Neon branch | fan_running | neon_safekeeper_total_bytes | 44 | 1 | 1,314.7 MB |
| 5 Neon branch | fan_running | time_to_answer_ms | 1 | 5 | 216.9 ms (213.8 ms to 217.9 ms) |
| 5 Neon branch | fan_running | time_to_answer_ms | 2 | 5 | 207.1 ms (200.2 ms to 222.6 ms) |
| 5 Neon branch | fan_running | time_to_answer_ms | 10 | 5 | 229.0 ms (219.4 ms to 255.2 ms) |
| 5 Neon branch | fan_running | time_to_answer_ms | 44 | 1 | 258.4 ms |
| 5 Neon branch | fan_running | verify_mem_drop_bytes | 1 | 5 | 47.9 MB (35.0 MB to 69.7 MB) |
| 5 Neon branch | fan_stopped | complete | 1 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | complete | 2 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | complete | 10 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | complete | 100 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | independent | 1 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | independent | 2 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | independent | 10 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | independent | 100 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | neon_local_total_bytes | 1 | 5 | 307,200 bytes (299,008 bytes to 307,200 bytes) |
| 5 Neon branch | fan_stopped | neon_local_total_bytes | 10 | 5 | 933,888 bytes (917,504 bytes to 942,080 bytes) |
| 5 Neon branch | fan_stopped | neon_local_total_bytes | 100 | 5 | 1.6 MB (1.5 MB to 1.6 MB) |
| 5 Neon branch | fan_stopped | neon_remote_total_bytes | 1 | 5 | 307,200 bytes (299,008 bytes to 307,200 bytes) |
| 5 Neon branch | fan_stopped | neon_remote_total_bytes | 10 | 5 | 933,888 bytes (917,504 bytes to 942,080 bytes) |
| 5 Neon branch | fan_stopped | neon_remote_total_bytes | 100 | 5 | 1.6 MB (1.5 MB to 1.6 MB) |
| 5 Neon branch | fan_stopped | neon_safekeeper_total_bytes | 1 | 5 | 29.8 MB (29.8 MB to 29.8 MB) |
| 5 Neon branch | fan_stopped | neon_safekeeper_total_bytes | 10 | 5 | 296.2 MB (296.2 MB to 296.3 MB) |
| 5 Neon branch | fan_stopped | neon_safekeeper_total_bytes | 100 | 5 | 2,954.1 MB (2,944.2 MB to 2,954.2 MB) |
| 5 Neon branch | fan_stopped | time_to_answer_ms | 1 | 5 | 218.9 ms (209.5 ms to 224.7 ms) |
| 5 Neon branch | fan_stopped | time_to_answer_ms | 2 | 5 | 211.6 ms (203.2 ms to 280.1 ms) |
| 5 Neon branch | fan_stopped | time_to_answer_ms | 10 | 5 | 211.8 ms (197.8 ms to 220.4 ms) |
| 5 Neon branch | fan_stopped | time_to_answer_ms | 100 | 5 | 216.6 ms (198.2 ms to 223.9 ms) |

Load ended before the fork answered: 0 of 20 answers under load (1 pg_dump | pg_restore 0, 4 btrfs snapshot 0, 4b cp --reflink, live 0, 5 Neon branch 0)

Kernel oom-kills in the guest during the run (journalctl -k): 0

Units repeated because the guest clock stepped inside them (first attempts under <experiment>_repeated): 0

## Failures, refusals and notes

- file_clone loaded refused: source database "bench" is being accessed by other users (There are 4 other sessions using the database.)
- wal_log loaded refused: source database "bench" is being accessed by other users (There are 4 other sessions using the database.)
