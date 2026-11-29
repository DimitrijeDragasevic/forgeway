# dump

Setup: restore_errors = 0 count; catalog_names = 1556 count; toc_table = 56 count; restored_table = 56 count; toc_view = 1 count; restored_view = 1 count; toc_materialized_view = 0 count; restored_materialized_view = 0 count; toc_sequence = 3 count; restored_sequence = 3 count; toc_index = 73 count; restored_index = 73 count; toc_constraint = 69 count; restored_constraint = 69 count; toc_fk_constraint = 67 count; restored_fk_constraint = 67 count; toc_trigger = 23 count; restored_trigger = 23 count; toc_function = 21 count; restored_function = 21 count; toc_extension = 1 count; restored_extension = 1 count; complete = 1 flag; pgbench_scale_added = 10 scale; autovacuum = off setting; db_bytes = 1359902399 bytes; tables = 61 count; data_checksums = on setting; server_version = 180007 version; golden_build_s = 9.5 s; neon restore_errors = 0 count; neon autovacuum = off setting; neon db_bytes = 1357463552 bytes

Noise floor (largest control difference; a subject with a control above its bound fails): data 0 bytes (bound 16,384), meta 0 bytes (bound 65,536), excl 0 bytes (bound 16,384), neon 0 bytes (bound 16,384)

## Harness overhead: the first-answer poll against the source, no fork

| method | metric | n | median (min to max) |
|---|---|---|---|
| harness (no fork) | time_to_answer_ms | 20 | 1.0 ms (0.9 ms to 1.2 ms) |

## Idle source, checkpointed just before the fork

| method | metric | n | median (min to max) |
|---|---|---|---|
| source, never forked | alloc_data_after_writes_bytes | 5 | 47.3 MB (44.4 MB to 48.6 MB) |
| source, never forked | alloc_meta_after_writes_bytes | 5 | 262,144 bytes (49,152 bytes to 393,216 bytes) |
| source, never forked | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| source, never forked | left_src_other_bytes | 5 | 47.0 MB (44.2 MB to 48.3 MB) |
| source, never forked | left_src_xact_bytes | 5 | 237,568 bytes (221,184 bytes to 253,952 bytes) |
| source, never forked | unacc_change_after_writes_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| source, never forked | wal_writes_bytes | 5 | 284.4 MB (261.2 MB to 286.9 MB) |
| source, never forked | write_tps | 5 | 5,004.87 (4,103.61 to 5,102.04) |
| source, never forked | write_xacts | 5 | 300,301 (246,221 to 306,129) |
| 1 pg_dump | pg_restore | alloc_data_after_writes_bytes | 5 | 1,408.4 MB (1,399.2 MB to 1,408.9 MB) |
| 1 pg_dump | pg_restore | alloc_data_at_fork_bytes | 5 | 1,360.5 MB (1,360.3 MB to 1,360.8 MB) |
| 1 pg_dump | pg_restore | alloc_data_freed_on_drop_bytes | 5 | 1,407.9 MB (1,398.7 MB to 1,408.4 MB) |
| 1 pg_dump | pg_restore | alloc_meta_after_writes_bytes | 5 | 8.2 MB (6.6 MB to 8.5 MB) |
| 1 pg_dump | pg_restore | alloc_meta_at_fork_bytes | 5 | 2.1 MB (2.0 MB to 2.2 MB) |
| 1 pg_dump | pg_restore | alloc_meta_freed_on_drop_bytes | 5 | 2.2 MB (2.0 MB to 2.2 MB) |
| 1 pg_dump | pg_restore | complete | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | excl_after_writes_bytes | 5 | 1,377.2 MB (1,371.1 MB to 1,377.6 MB) |
| 1 pg_dump | pg_restore | excl_at_fork_bytes | 5 | 1,359.3 MB (1,359.3 MB to 1,359.3 MB) |
| 1 pg_dump | pg_restore | fork_files_left | 5 | 0 (0 to 0) |
| 1 pg_dump | pg_restore | independent | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | left_src_other_bytes | 5 | 245,760 bytes (245,760 bytes to 245,760 bytes) |
| 1 pg_dump | pg_restore | left_src_xact_bytes | 5 | 253,952 bytes (106,496 bytes to 270,336 bytes) |
| 1 pg_dump | pg_restore | time_to_answer_ms | 5 | 9.06 s (8.91 s to 9.10 s) |
| 1 pg_dump | pg_restore | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | unacc_change_after_writes_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | unacc_change_at_fork_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | wal_at_fork_bytes | 5 | 1,224.4 MB (1,224.4 MB to 1,224.4 MB) |
| 1 pg_dump | pg_restore | wal_writes_bytes | 5 | 284.3 MB (234.3 MB to 287.6 MB) |
| 1 pg_dump | pg_restore | write_tps | 5 | 5,014.23 (3,067.02 to 5,145.25) |
| 1 pg_dump | pg_restore | write_xacts | 5 | 300,859 (184,026 to 308,716) |
| 2 TEMPLATE WAL_LOG | alloc_data_after_writes_bytes | 5 | 1,389.4 MB (1,384.3 MB to 1,390.9 MB) |
| 2 TEMPLATE WAL_LOG | alloc_data_at_fork_bytes | 5 | 1,359.9 MB (1,359.9 MB to 1,360.0 MB) |
| 2 TEMPLATE WAL_LOG | alloc_data_freed_on_drop_bytes | 5 | 1,389.2 MB (1,383.9 MB to 1,390.6 MB) |
| 2 TEMPLATE WAL_LOG | alloc_meta_after_writes_bytes | 5 | 7.8 MB (7.0 MB to 8.1 MB) |
| 2 TEMPLATE WAL_LOG | alloc_meta_at_fork_bytes | 5 | 2.0 MB (2.0 MB to 2.4 MB) |
| 2 TEMPLATE WAL_LOG | alloc_meta_freed_on_drop_bytes | 5 | 2.1 MB (2.1 MB to 2.2 MB) |
| 2 TEMPLATE WAL_LOG | complete | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | excl_after_writes_bytes | 5 | 1,376.4 MB (1,372.1 MB to 1,377.0 MB) |
| 2 TEMPLATE WAL_LOG | excl_at_fork_bytes | 5 | 1,359.9 MB (1,359.9 MB to 1,359.9 MB) |
| 2 TEMPLATE WAL_LOG | fork_files_left | 5 | 0 (0 to 0) |
| 2 TEMPLATE WAL_LOG | independent | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 2 TEMPLATE WAL_LOG | left_src_other_bytes | 5 | 73,728 bytes (73,728 bytes to 73,728 bytes) |
| 2 TEMPLATE WAL_LOG | left_src_xact_bytes | 5 | 155,648 bytes (114,688 bytes to 286,720 bytes) |
| 2 TEMPLATE WAL_LOG | time_to_answer_ms | 5 | 1.59 s (1.59 s to 1.73 s) |
| 2 TEMPLATE WAL_LOG | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 2 TEMPLATE WAL_LOG | unacc_change_after_writes_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 2 TEMPLATE WAL_LOG | unacc_change_at_fork_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 2 TEMPLATE WAL_LOG | wal_at_fork_bytes | 5 | 1,296.6 MB (1,296.6 MB to 1,296.6 MB) |
| 2 TEMPLATE WAL_LOG | wal_writes_bytes | 5 | 271.9 MB (236.7 MB to 276.6 MB) |
| 2 TEMPLATE WAL_LOG | write_tps | 5 | 4,519.13 (3,147.34 to 4,703.1) |
| 2 TEMPLATE WAL_LOG | write_xacts | 5 | 271,157 (188,848 to 282,194) |
| 3 TEMPLATE FILE_COPY clone | alloc_data_after_writes_bytes | 5 | 179.2 MB (175.8 MB to 182.9 MB) |
| 3 TEMPLATE FILE_COPY clone | alloc_data_at_fork_bytes | 5 | 16,384 bytes (16,384 bytes to 16,384 bytes) |
| 3 TEMPLATE FILE_COPY clone | alloc_data_freed_on_drop_bytes | 5 | 179.0 MB (175.6 MB to 182.5 MB) |
| 3 TEMPLATE FILE_COPY clone | alloc_meta_after_writes_bytes | 5 | 950,272 bytes (606,208 bytes to 1.0 MB) |
| 3 TEMPLATE FILE_COPY clone | alloc_meta_at_fork_bytes | 5 | 458,752 bytes (442,368 bytes to 475,136 bytes) |
| 3 TEMPLATE FILE_COPY clone | alloc_meta_freed_on_drop_bytes | 5 | 704,512 bytes (622,592 bytes to 720,896 bytes) |
| 3 TEMPLATE FILE_COPY clone | complete | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | excl_after_writes_bytes | 5 | 173.2 MB (170.5 MB to 175.1 MB) |
| 3 TEMPLATE FILE_COPY clone | excl_at_fork_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | fork_files_left | 5 | 0 (0 to 0) |
| 3 TEMPLATE FILE_COPY clone | independent | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | left_src_other_bytes | 5 | 73,728 bytes (73,728 bytes to 73,728 bytes) |
| 3 TEMPLATE FILE_COPY clone | left_src_xact_bytes | 5 | 139,264 bytes (106,496 bytes to 262,144 bytes) |
| 3 TEMPLATE FILE_COPY clone | time_to_answer_ms | 5 | 130.6 ms (126.6 ms to 132.6 ms) |
| 3 TEMPLATE FILE_COPY clone | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | unacc_change_after_writes_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | unacc_change_at_fork_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3 TEMPLATE FILE_COPY clone | wal_at_fork_bytes | 5 | 10,176 bytes (10,176 bytes to 10,176 bytes) |
| 3 TEMPLATE FILE_COPY clone | wal_writes_bytes | 5 | 271.4 MB (248.9 MB to 286.8 MB) |
| 3 TEMPLATE FILE_COPY clone | write_tps | 5 | 4,500.86 (3,620.59 to 5,100.77) |
| 3 TEMPLATE FILE_COPY clone | write_xacts | 5 | 270,062 (217,246 to 306,058) |
| 3c TEMPLATE FILE_COPY copy | alloc_data_after_writes_bytes | 5 | 1,395.5 MB (1,391.7 MB to 1,396.0 MB) |
| 3c TEMPLATE FILE_COPY copy | alloc_data_at_fork_bytes | 5 | 1,359.9 MB (1,359.9 MB to 1,359.9 MB) |
| 3c TEMPLATE FILE_COPY copy | alloc_data_freed_on_drop_bytes | 5 | 1,395.2 MB (1,391.3 MB to 1,395.7 MB) |
| 3c TEMPLATE FILE_COPY copy | alloc_meta_after_writes_bytes | 5 | 2.3 MB (2.2 MB to 2.4 MB) |
| 3c TEMPLATE FILE_COPY copy | alloc_meta_at_fork_bytes | 5 | 1.9 MB (1.9 MB to 1.9 MB) |
| 3c TEMPLATE FILE_COPY copy | alloc_meta_freed_on_drop_bytes | 5 | 2.0 MB (2.0 MB to 2.1 MB) |
| 3c TEMPLATE FILE_COPY copy | complete | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | excl_after_writes_bytes | 5 | 1,378.1 MB (1,375.4 MB to 1,378.2 MB) |
| 3c TEMPLATE FILE_COPY copy | excl_at_fork_bytes | 5 | 1,359.9 MB (1,359.9 MB to 1,359.9 MB) |
| 3c TEMPLATE FILE_COPY copy | fork_files_left | 5 | 0 (0 to 0) |
| 3c TEMPLATE FILE_COPY copy | independent | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3c TEMPLATE FILE_COPY copy | left_src_other_bytes | 5 | 73,728 bytes (73,728 bytes to 73,728 bytes) |
| 3c TEMPLATE FILE_COPY copy | left_src_xact_bytes | 5 | 253,952 bytes (106,496 bytes to 294,912 bytes) |
| 3c TEMPLATE FILE_COPY copy | time_to_answer_ms | 5 | 849.0 ms (838.5 ms to 939.7 ms) |
| 3c TEMPLATE FILE_COPY copy | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3c TEMPLATE FILE_COPY copy | unacc_change_after_writes_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3c TEMPLATE FILE_COPY copy | unacc_change_at_fork_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 3c TEMPLATE FILE_COPY copy | wal_at_fork_bytes | 5 | 10,176 bytes (10,176 bytes to 10,176 bytes) |
| 3c TEMPLATE FILE_COPY copy | wal_writes_bytes | 5 | 286.3 MB (264.0 MB to 286.8 MB) |
| 3c TEMPLATE FILE_COPY copy | write_tps | 5 | 5,081.48 (4,212.96 to 5,101.89) |
| 3c TEMPLATE FILE_COPY copy | write_xacts | 5 | 304,884 (252,783 to 306,123) |
| 4 btrfs snapshot | alloc_data_after_writes_bytes | 5 | 182.3 MB (178.6 MB to 183.1 MB) |
| 4 btrfs snapshot | alloc_data_at_fork_bytes | 5 | 401,408 bytes (401,408 bytes to 401,408 bytes) |
| 4 btrfs snapshot | alloc_data_freed_on_drop_bytes | 5 | 182.2 MB (178.6 MB to 183.1 MB) |
| 4 btrfs snapshot | alloc_meta_after_writes_bytes | 5 | 966,656 bytes (737,280 bytes to 1.1 MB) |
| 4 btrfs snapshot | alloc_meta_at_fork_bytes | 5 | 212,992 bytes (196,608 bytes to 229,376 bytes) |
| 4 btrfs snapshot | alloc_meta_freed_on_drop_bytes | 5 | 933,888 bytes (671,744 bytes to 1.0 MB) |
| 4 btrfs snapshot | complete | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | excl_after_writes_bytes | 5 | 175.4 MB (172.2 MB to 175.5 MB) |
| 4 btrfs snapshot | excl_at_fork_bytes | 5 | 401,408 bytes (401,408 bytes to 401,408 bytes) |
| 4 btrfs snapshot | fork_files_left | 5 | 0 (0 to 0) |
| 4 btrfs snapshot | independent | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | left_src_other_bytes | 5 | 57,344 bytes (57,344 bytes to 57,344 bytes) |
| 4 btrfs snapshot | left_src_xact_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | time_to_answer_ms | 5 | 31.5 ms (29.3 ms to 32.4 ms) |
| 4 btrfs snapshot | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | unacc_change_after_writes_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | unacc_change_at_fork_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | wal_at_fork_bytes | 5 | 120 bytes (120 bytes to 120 bytes) |
| 4 btrfs snapshot | wal_writes_bytes | 5 | 284.4 MB (258.4 MB to 285.4 MB) |
| 4 btrfs snapshot | write_tps | 5 | 5,004.75 (3,993.87 to 5,045.18) |
| 4 btrfs snapshot | write_xacts | 5 | 300,290 (239,634 to 302,705) |
| 5 Neon branch | complete | 5 | 1 (1 to 1) |
| 5 Neon branch | independent | 5 | 1 (1 to 1) |
| 5 Neon branch | neon_local_after_writes_bytes | 5 | 139.8 MB (139.5 MB to 140.2 MB) |
| 5 Neon branch | neon_local_at_fork_bytes | 5 | 118,784 bytes (118,784 bytes to 118,784 bytes) |
| 5 Neon branch | neon_local_freed_on_drop_bytes | 5 | 139.8 MB (139.5 MB to 140.2 MB) |
| 5 Neon branch | neon_remote_after_writes_bytes | 5 | 276.5 MB (275.7 MB to 277.5 MB) |
| 5 Neon branch | neon_remote_at_fork_bytes | 5 | 118,784 bytes (118,784 bytes to 118,784 bytes) |
| 5 Neon branch | neon_remote_freed_on_drop_bytes | 5 | 276.5 MB (275.7 MB to 277.5 MB) |
| 5 Neon branch | neon_safekeeper_after_writes_bytes | 5 | 441.8 MB (441.2 MB to 443.0 MB) |
| 5 Neon branch | neon_safekeeper_at_fork_bytes | 5 | 42.9 MB (42.9 MB to 42.9 MB) |
| 5 Neon branch | neon_safekeeper_freed_on_drop_bytes | 5 | 441.8 MB (441.2 MB to 443.0 MB) |
| 5 Neon branch | time_to_answer_ms | 5 | 242.6 ms (230.8 ms to 282.5 ms) |
| 5 Neon branch | wal_at_fork_bytes | 5 | 32,400 bytes (25,272 bytes to 32,400 bytes) |
| 5 Neon branch | wal_writes_bytes | 5 | 132.7 MB (132.5 MB to 133.1 MB) |
| 5 Neon branch | write_tps | 5 | 364.509 (363.053 to 365.995) |
| 5 Neon branch | write_xacts | 5 | 21,872 (21,787 to 21,962) |
| 5 Neon source, never forked | wal_writes_bytes | 5 | 133.1 MB (128.4 MB to 133.5 MB) |
| 5 Neon source, never forked | write_tps | 5 | 364.728 (340.827 to 367.192) |
| 5 Neon source, never forked | write_xacts | 5 | 21,885 (20,451 to 22,034) |

## Idle source with unflushed changes, no session connected

| method | metric | n | median (min to max) |
|---|---|---|---|
| 1 pg_dump | pg_restore | complete | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | independent | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | time_to_answer_ms | 5 | 9.88 s (9.64 s to 10.07 s) |
| 1 pg_dump | pg_restore | wal_at_fork_bytes | 5 | 1,652.2 MB (1,651.9 MB to 1,655.5 MB) |
| 2 TEMPLATE WAL_LOG | complete | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | independent | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | time_to_answer_ms | 5 | 1.68 s (1.62 s to 1.83 s) |
| 2 TEMPLATE WAL_LOG | wal_at_fork_bytes | 5 | 1,301.7 MB (1,301.0 MB to 1,301.8 MB) |
| 3 TEMPLATE FILE_COPY clone | complete | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | independent | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | time_to_answer_ms | 5 | 269.3 ms (238.7 ms to 282.7 ms) |
| 3 TEMPLATE FILE_COPY clone | wal_at_fork_bytes | 5 | 10,176 bytes (10,176 bytes to 10,176 bytes) |
| 3c TEMPLATE FILE_COPY copy | complete | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | independent | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | time_to_answer_ms | 5 | 1.01 s (980.4 ms to 1.08 s) |
| 3c TEMPLATE FILE_COPY copy | wal_at_fork_bytes | 5 | 10,176 bytes (10,176 bytes to 10,200 bytes) |
| 4 btrfs snapshot | complete | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | independent | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | time_to_answer_ms | 5 | 540.7 ms (530.5 ms to 622.0 ms) |
| 4 btrfs snapshot | wal_at_fork_bytes | 5 | 120 bytes (120 bytes to 120 bytes) |
| 5 Neon branch | complete | 5 | 1 (1 to 1) |
| 5 Neon branch | independent | 5 | 1 (1 to 1) |
| 5 Neon branch | time_to_answer_ms | 5 | 264.0 ms (253.2 ms to 479.9 ms) |
| 5 Neon branch | wal_at_fork_bytes | 5 | 32,768 bytes (18,392 bytes to 34,128 bytes) |

## Control: source not scanned before the fork (one repetition)

| method | metric | n | median (min to max) |
|---|---|---|---|
| 1 pg_dump | pg_restore | complete | 1 | 1 |
| 1 pg_dump | pg_restore | independent | 1 | 1 |
| 1 pg_dump | pg_restore | time_to_answer_ms | 1 | 8.98 s |
| 1 pg_dump | pg_restore | wal_at_fork_bytes | 1 | 1,224.4 MB |
| 2 TEMPLATE WAL_LOG | complete | 1 | 1 |
| 2 TEMPLATE WAL_LOG | independent | 1 | 1 |
| 2 TEMPLATE WAL_LOG | time_to_answer_ms | 1 | 1.47 s |
| 2 TEMPLATE WAL_LOG | wal_at_fork_bytes | 1 | 1,296.6 MB |
| 3 TEMPLATE FILE_COPY clone | complete | 1 | 1 |
| 3 TEMPLATE FILE_COPY clone | independent | 1 | 1 |
| 3 TEMPLATE FILE_COPY clone | time_to_answer_ms | 1 | 134.5 ms |
| 3 TEMPLATE FILE_COPY clone | wal_at_fork_bytes | 1 | 10,176 bytes |
| 3c TEMPLATE FILE_COPY copy | complete | 1 | 1 |
| 3c TEMPLATE FILE_COPY copy | independent | 1 | 1 |
| 3c TEMPLATE FILE_COPY copy | time_to_answer_ms | 1 | 823.5 ms |
| 3c TEMPLATE FILE_COPY copy | wal_at_fork_bytes | 1 | 10,176 bytes |
| 4 btrfs snapshot | complete | 1 | 1 |
| 4 btrfs snapshot | independent | 1 | 1 |
| 4 btrfs snapshot | time_to_answer_ms | 1 | 30.4 ms |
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
| 1 pg_dump | pg_restore | alloc_data_after_load_bytes | 5 | 1,433.6 MB (1,421.8 MB to 1,435.0 MB) |
| 1 pg_dump | pg_restore | alloc_data_freed_on_drop_bytes | 5 | 1,369.3 MB (1,366.1 MB to 1,369.8 MB) |
| 1 pg_dump | pg_restore | alloc_data_left_on_source_bytes | 5 | 64.2 MB (55.7 MB to 65.4 MB) |
| 1 pg_dump | pg_restore | alloc_meta_after_load_bytes | 5 | 13.6 MB (10.9 MB to 13.8 MB) |
| 1 pg_dump | pg_restore | alloc_meta_freed_on_drop_bytes | 5 | 1.9 MB (1.8 MB to 2.0 MB) |
| 1 pg_dump | pg_restore | alloc_meta_left_on_source_bytes | 5 | 11.7 MB (8.9 MB to 12.0 MB) |
| 1 pg_dump | pg_restore | consistent | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | left_src_other_bytes | 5 | 64.1 MB (55.5 MB to 65.3 MB) |
| 1 pg_dump | pg_restore | left_src_xact_bytes | 5 | 180,224 bytes (131,072 bytes to 253,952 bytes) |
| 1 pg_dump | pg_restore | src_max_latency_ref_ms | 5 | 17.1 ms (12.6 ms to 119.0 ms) |
| 1 pg_dump | pg_restore | src_max_latency_window_ms | 5 | 124.6 ms (105.7 ms to 143.6 ms) |
| 1 pg_dump | pg_restore | src_ref_window_ms | 5 | 10.35 s (10.24 s to 10.57 s) |
| 1 pg_dump | pg_restore | src_tps_ref | 5 | 4,133.1 (2,305 to 5,037.2) |
| 1 pg_dump | pg_restore | src_tps_window | 5 | 2,728.6 (2,685.5 to 3,122.2) |
| 1 pg_dump | pg_restore | src_window_ms | 5 | 10.35 s (10.24 s to 10.57 s) |
| 1 pg_dump | pg_restore | time_to_answer_ms | 5 | 10.35 s (10.24 s to 10.57 s) |
| 1 pg_dump | pg_restore | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 1 pg_dump | pg_restore | wal_fork_start_to_load_end_bytes | 5 | 1,898.1 MB (1,861.4 MB to 1,903.9 MB) |
| 2 TEMPLATE WAL_LOG | refused | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | src_max_latency_ref_ms | 5 | 5.4 ms (3.4 ms to 10.3 ms) |
| 2 TEMPLATE WAL_LOG | src_max_latency_window_ms | 5 | 9.2 ms (4.1 ms to 75.2 ms) |
| 2 TEMPLATE WAL_LOG | src_ref_window_ms | 5 | 5.01 s (5.00 s to 5.01 s) |
| 2 TEMPLATE WAL_LOG | src_tps_ref | 5 | 4,036.7 (3,251.6 to 5,122.1) |
| 2 TEMPLATE WAL_LOG | src_tps_window | 5 | 4,082.9 (2,512.7 to 5,139.5) |
| 2 TEMPLATE WAL_LOG | src_window_ms | 5 | 5.01 s (5.00 s to 5.01 s) |
| 3 TEMPLATE FILE_COPY clone | refused | 5 | 1 (1 to 1) |
| 3 TEMPLATE FILE_COPY clone | src_max_latency_ref_ms | 5 | 5.4 ms (4.6 ms to 7.8 ms) |
| 3 TEMPLATE FILE_COPY clone | src_max_latency_window_ms | 5 | 7.7 ms (4.5 ms to 129.0 ms) |
| 3 TEMPLATE FILE_COPY clone | src_ref_window_ms | 5 | 5.01 s (5.01 s to 5.02 s) |
| 3 TEMPLATE FILE_COPY clone | src_tps_ref | 5 | 3,929.6 (2,773.5 to 5,027.5) |
| 3 TEMPLATE FILE_COPY clone | src_tps_window | 5 | 3,642.5 (1,925.8 to 5,059.7) |
| 3 TEMPLATE FILE_COPY clone | src_window_ms | 5 | 5.01 s (5.01 s to 5.02 s) |
| 4 btrfs snapshot | alloc_data_after_load_bytes | 5 | 331.0 MB (325.6 MB to 332.0 MB) |
| 4 btrfs snapshot | alloc_data_freed_on_drop_bytes | 5 | 162.5 MB (160.0 MB to 296.6 MB) |
| 4 btrfs snapshot | alloc_data_left_on_source_bytes | 5 | 165.6 MB (35.0 MB to 169.2 MB) |
| 4 btrfs snapshot | alloc_meta_after_load_bytes | 5 | 1.2 MB (868,352 bytes to 1.5 MB) |
| 4 btrfs snapshot | alloc_meta_freed_on_drop_bytes | 5 | 655,360 bytes (540,672 bytes to 753,664 bytes) |
| 4 btrfs snapshot | alloc_meta_left_on_source_bytes | 5 | 491,520 bytes (180,224 bytes to 933,888 bytes) |
| 4 btrfs snapshot | consistent | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | left_src_other_bytes | 5 | 165.3 MB (34.8 MB to 169.0 MB) |
| 4 btrfs snapshot | left_src_xact_bytes | 5 | 212,992 bytes (131,072 bytes to 237,568 bytes) |
| 4 btrfs snapshot | src_max_latency_ref_ms | 5 | 2.9 ms (2.6 ms to 10.5 ms) |
| 4 btrfs snapshot | src_max_latency_window_ms | 5 | 40.4 ms (21.5 ms to 73.2 ms) |
| 4 btrfs snapshot | src_ref_window_ms | 5 | 622.9 ms (551.5 ms to 657.1 ms) |
| 4 btrfs snapshot | src_tps_ref | 5 | 5,162 (1,760.7 to 5,684.8) |
| 4 btrfs snapshot | src_tps_window | 5 | 3,191.6 (2,690 to 3,221.9) |
| 4 btrfs snapshot | src_window_ms | 5 | 622.9 ms (551.5 ms to 657.1 ms) |
| 4 btrfs snapshot | time_to_answer_ms | 5 | 622.9 ms (551.5 ms to 657.1 ms) |
| 4 btrfs snapshot | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4 btrfs snapshot | wal_fork_start_to_load_end_bytes | 5 | 42.6 MB (26.1 MB to 44.9 MB) |
| 4b cp --reflink, live | alloc_data_after_load_bytes | 5 | 332.1 MB (330.1 MB to 335.5 MB) |
| 4b cp --reflink, live | alloc_data_freed_on_drop_bytes | 5 | 296.8 MB (166.6 MB to 300.9 MB) |
| 4b cp --reflink, live | alloc_data_left_on_source_bytes | 5 | 34.6 MB (33.3 MB to 167.6 MB) |
| 4b cp --reflink, live | alloc_meta_after_load_bytes | 5 | 1.7 MB (1.6 MB to 1.9 MB) |
| 4b cp --reflink, live | alloc_meta_freed_on_drop_bytes | 5 | 1.2 MB (1.1 MB to 1.3 MB) |
| 4b cp --reflink, live | alloc_meta_left_on_source_bytes | 5 | 393,216 bytes (262,144 bytes to 720,896 bytes) |
| 4b cp --reflink, live | consistent | 5 | 1 (1 to 1) |
| 4b cp --reflink, live | left_elsewhere_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4b cp --reflink, live | left_src_other_bytes | 5 | 34.4 MB (33.2 MB to 167.5 MB) |
| 4b cp --reflink, live | left_src_xact_bytes | 5 | 212,992 bytes (122,880 bytes to 229,376 bytes) |
| 4b cp --reflink, live | src_max_latency_ref_ms | 5 | 3.0 ms (2.9 ms to 24.2 ms) |
| 4b cp --reflink, live | src_max_latency_window_ms | 5 | 64.6 ms (63.2 ms to 69.7 ms) |
| 4b cp --reflink, live | src_ref_window_ms | 5 | 1.39 s (1.39 s to 2.00 s) |
| 4b cp --reflink, live | src_tps_ref | 5 | 5,045 (4,965.1 to 5,182.1) |
| 4b cp --reflink, live | src_tps_window | 5 | 3,110.5 (2,108 to 3,251.9) |
| 4b cp --reflink, live | src_window_ms | 5 | 1.39 s (1.39 s to 2.00 s) |
| 4b cp --reflink, live | time_to_answer_ms | 5 | 1.39 s (1.39 s to 2.00 s) |
| 4b cp --reflink, live | unacc_change_after_drop_bytes | 5 | 0 bytes (0 bytes to 0 bytes) |
| 4b cp --reflink, live | wal_fork_start_to_load_end_bytes | 5 | 40.8 MB (32.5 MB to 44.3 MB) |
| 5 Neon branch | consistent | 5 | 1 (1 to 1) |
| 5 Neon branch | src_max_latency_ref_ms | 5 | 25.0 ms (22.8 ms to 26.4 ms) |
| 5 Neon branch | src_max_latency_window_ms | 5 | 34.5 ms (29.1 ms to 40.6 ms) |
| 5 Neon branch | src_ref_window_ms | 5 | 328.6 ms (312.4 ms to 367.9 ms) |
| 5 Neon branch | src_tps_ref | 5 | 359.3 (339.4 to 389.1) |
| 5 Neon branch | src_tps_window | 5 | 392.1 (358.7 to 419.4) |
| 5 Neon branch | src_window_ms | 5 | 328.6 ms (312.4 ms to 367.9 ms) |
| 5 Neon branch | time_to_answer_ms | 5 | 328.6 ms (312.4 ms to 367.9 ms) |
| 5 Neon branch | wal_fork_start_to_load_end_bytes | 5 | 40.5 MB (39.7 MB to 41.1 MB) |

## Source under the same load with no fork, windows placed as by the loaded unit of the same repetition

| method | metric | n | median (min to max) |
|---|---|---|---|
| 1 pg_dump | pg_restore | src_max_latency_ref_ms | 5 | 12.2 ms (8.8 ms to 59.4 ms) |
| 1 pg_dump | pg_restore | src_max_latency_window_ms | 5 | 13.2 ms (5.5 ms to 150.7 ms) |
| 1 pg_dump | pg_restore | src_ref_window_ms | 5 | 10.35 s (10.24 s to 10.57 s) |
| 1 pg_dump | pg_restore | src_tps_ref | 5 | 3,851.6 (3,086.9 to 4,848.4) |
| 1 pg_dump | pg_restore | src_tps_window | 5 | 3,634 (2,090.6 to 4,872.9) |
| 1 pg_dump | pg_restore | src_window_ms | 5 | 10.35 s (10.24 s to 10.57 s) |
| 2 TEMPLATE WAL_LOG | src_max_latency_ref_ms | 5 | 7.4 ms (3.6 ms to 59.4 ms) |
| 2 TEMPLATE WAL_LOG | src_max_latency_window_ms | 5 | 8.8 ms (7.3 ms to 12.2 ms) |
| 2 TEMPLATE WAL_LOG | src_ref_window_ms | 5 | 5.01 s (5.00 s to 5.01 s) |
| 2 TEMPLATE WAL_LOG | src_tps_ref | 5 | 4,896.7 (3,486.6 to 5,227.1) |
| 2 TEMPLATE WAL_LOG | src_tps_window | 5 | 4,130.5 (2,646.4 to 4,609) |
| 2 TEMPLATE WAL_LOG | src_window_ms | 5 | 5.01 s (5.00 s to 5.01 s) |
| 3 TEMPLATE FILE_COPY clone | src_max_latency_ref_ms | 5 | 7.4 ms (3.6 ms to 59.4 ms) |
| 3 TEMPLATE FILE_COPY clone | src_max_latency_window_ms | 5 | 8.8 ms (7.3 ms to 12.2 ms) |
| 3 TEMPLATE FILE_COPY clone | src_ref_window_ms | 5 | 5.01 s (5.01 s to 5.02 s) |
| 3 TEMPLATE FILE_COPY clone | src_tps_ref | 5 | 4,896.7 (3,482.7 to 5,226.5) |
| 3 TEMPLATE FILE_COPY clone | src_tps_window | 5 | 4,130 (2,647.6 to 4,609.2) |
| 3 TEMPLATE FILE_COPY clone | src_window_ms | 5 | 5.01 s (5.01 s to 5.02 s) |
| 4 btrfs snapshot | src_max_latency_ref_ms | 5 | 4.2 ms (2.6 ms to 59.4 ms) |
| 4 btrfs snapshot | src_max_latency_window_ms | 5 | 3.8 ms (3.1 ms to 6.6 ms) |
| 4 btrfs snapshot | src_ref_window_ms | 5 | 622.9 ms (551.5 ms to 657.1 ms) |
| 4 btrfs snapshot | src_tps_ref | 5 | 4,996.3 (3,474.7 to 5,240.2) |
| 4 btrfs snapshot | src_tps_window | 5 | 4,868.9 (2,643.3 to 5,626.8) |
| 4 btrfs snapshot | src_window_ms | 5 | 622.9 ms (551.5 ms to 657.1 ms) |
| 4b cp --reflink, live | src_max_latency_ref_ms | 5 | 7.4 ms (2.6 ms to 59.4 ms) |
| 4b cp --reflink, live | src_max_latency_window_ms | 5 | 6.2 ms (3.1 ms to 8.2 ms) |
| 4b cp --reflink, live | src_ref_window_ms | 5 | 1.39 s (1.39 s to 2.00 s) |
| 4b cp --reflink, live | src_tps_ref | 5 | 5,048.3 (3,524.3 to 5,221.1) |
| 4b cp --reflink, live | src_tps_window | 5 | 3,709 (2,834.9 to 5,379) |
| 4b cp --reflink, live | src_window_ms | 5 | 1.39 s (1.39 s to 2.00 s) |
| 5 Neon branch | src_max_latency_ref_ms | 5 | 28.9 ms (25.7 ms to 32.1 ms) |
| 5 Neon branch | src_max_latency_window_ms | 5 | 24.9 ms (19.9 ms to 31.1 ms) |
| 5 Neon branch | src_ref_window_ms | 5 | 328.6 ms (312.4 ms to 367.9 ms) |
| 5 Neon branch | src_tps_ref | 5 | 342.4 (334.7 to 352.9) |
| 5 Neon branch | src_tps_window | 5 | 377.8 (325.5 to 392.1) |
| 5 Neon branch | src_window_ms | 5 | 328.6 ms (312.4 ms to 367.9 ms) |

Readings with removed WAL segments still open (held_wal_segments): 16 of 482 readings; 16 of them counted bytes of them as WAL (held_wal_bytes), largest 17,039,360 bytes. Their metadata is not adjusted: a metadata figure built from such a reading is within +- the sum of its two readings' bounds (held_wal_meta_bound_<figure>_bytes), not exact: 12 figures, largest 98,304 bytes

## Left in the source cluster by an idle unit, beside the transactions of its write test

Allocated after the drop minus before the fork, WAL excluded (left_src_*), with the write test's transactions; median (min to max) over the repetitions, in bytes.

| method | n | transaction status (left_src_xact) | rest of the source (left_src_other) | write-test transactions | transaction status per write-test transaction |
|---|---|---|---|---|---|
| source, never forked | 5 | 237,568 (221,184 to 253,952) | 47,038,464 (44,171,264 to 48,316,416) | 300,301 (246,221 to 306,129) | 0.78 (0.74 to 1.03) |
| 1 pg_dump | pg_restore | 5 | 253,952 (106,496 to 270,336) | 245,760 (245,760 to 245,760) | 300,859 (184,026 to 308,716) | 0.84 (0.39 to 1.42) |
| 2 TEMPLATE WAL_LOG | 5 | 155,648 (114,688 to 286,720) | 73,728 (73,728 to 73,728) | 271,157 (188,848 to 282,194) | 0.55 (0.42 to 1.50) |
| 3 TEMPLATE FILE_COPY clone | 5 | 139,264 (106,496 to 262,144) | 73,728 (73,728 to 73,728) | 270,062 (217,246 to 306,058) | 0.64 (0.39 to 0.86) |
| 3c TEMPLATE FILE_COPY copy | 5 | 253,952 (106,496 to 294,912) | 73,728 (73,728 to 73,728) | 304,884 (252,783 to 306,123) | 0.83 (0.39 to 1.17) |
| 4 btrfs snapshot | 5 | 0 (0 to 0) | 57,344 (57,344 to 57,344) | 300,290 (239,634 to 302,705) | 0.00 (0.00 to 0.00) |

## The source during the fork against the same windows with no fork

Ratio of the fork window to the reference window just before it, median (min to max) over the repetitions; the no-fork column is the spread of the load alone.

| method | throughput, during the fork | throughput, no fork | slowest transaction, during the fork | slowest transaction, no fork |
|---|---|---|---|---|
| 1 pg_dump | pg_restore | 0.670023 (0.533133 to 1.17484) | 0.943504 (0.609149 to 1.03819) | 6.93449 (1.20658 to 9.98179) | 1.43946 (0.108283 to 11.916) |
| 2 TEMPLATE WAL_LOG | 0.892545 (0.772758 to 1.01463) | 0.88112 (0.506362 to 0.975486) | 1.33643 (0.86441 to 13.9044) | 1.19557 (0.205104 to 3.35581) |
| 3 TEMPLATE FILE_COPY clone | 0.946045 (0.506534 to 1.28759) | 0.881106 (0.506718 to 0.975368) | 1.16927 (0.969935 to 18.582) | 1.19557 (0.205104 to 3.35581) |
| 4 btrfs snapshot | 0.624157 (0.550556 to 1.5278) | 0.984065 (0.52382 to 1.20085) | 8.36268 (6.98101 to 19.4229) | 1.05874 (0.0519787 to 1.59021) |
| 4b cp --reflink, live | 0.626473 (0.406785 to 0.653088) | 0.923522 (0.719938 to 1.04839) | 21.3481 (2.66768 to 23.6587) | 0.848764 (0.0519787 to 3.11006) |
| 5 Neon branch | 1.03423 (0.929515 to 1.23571) | 1.09254 (0.972513 to 1.13493) | 1.46809 (1.24566 to 1.53746) | 0.893119 (0.712194 to 1.07563) |

## Series: forks made one after another (fan: each from the source; chain: each from the previous)

| method | mode | forks made | stopped by |
|---|---|---|---|
| 1 pg_dump | pg_restore | chain | 76 (75 to 76) | limit: disk: 3414634496 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 3862888448 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 4337221632 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 4725030912 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 4751491072 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve) |
| 1 pg_dump | pg_restore | fan | 76 (75 to 76) | limit: disk: 3286413312 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 3537989632 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 3784032256 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 4653109248 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 4759306240 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve) |
| 2 TEMPLATE WAL_LOG | chain | 77 (76 to 77) | limit: disk: 2910679040 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 3204620288 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 4146954240 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 4186324992 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 4565626880 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve) |
| 2 TEMPLATE WAL_LOG | fan | 77 (76 to 77) | limit: disk: 2955862016 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 3181699072 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 3520352256 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 4192141312 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 4692811776 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve) |
| 3 TEMPLATE FILE_COPY clone | chain | 100 (100 to 100) | planned: all 100 forks made |
| 3 TEMPLATE FILE_COPY clone | fan | 100 (100 to 100) | planned: all 100 forks made |
| 3c TEMPLATE FILE_COPY copy | chain | 77 (77 to 78) | limit: disk: 3256016896 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 3440533504 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 3695534080 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 3738624000 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 3762118656 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve) |
| 3c TEMPLATE FILE_COPY copy | fan | 76 (76 to 78) | limit: disk: 3423731712 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 3792240640 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 3792257024 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve); limit: disk: 3792265216 bytes free (btrfs filesystem usage -b, Free (estimated)) < 4767873118 needed (1.3 x 1359902399 database bytes + 3000000000 reserve) |
| 4 btrfs snapshot | chain | 100 (100 to 100) | planned: all 100 forks made |
| 4 btrfs snapshot | fan_running | 38 (37 to 40) | limit: memory: MemAvailable 1382883328 bytes (/proc/meminfo) < 700000000 floor + 713555968 verify reserve (4 forks to verify with fork 41 x 178388992 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 713555968 bytes (4 x 178388992 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 1448804352 bytes (/proc/meminfo) < 700000000 floor + 784547840 verify reserve (4 forks to verify with fork 40 x 196136960 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 784547840 bytes (4 x 196136960 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 1495449600 bytes (/proc/meminfo) < 700000000 floor + 812892160 verify reserve (4 forks to verify with fork 39 x 203223040 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 812892160 bytes (4 x 203223040 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 1524355072 bytes (/proc/meminfo) < 700000000 floor + 875692032 verify reserve (4 forks to verify with fork 38 x 218923008 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 875692032 bytes (4 x 218923008 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 1600114688 bytes (/proc/meminfo) < 700000000 floor + 902496256 verify reserve (4 forks to verify with fork 38 x 225624064 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 902496256 bytes (4 x 225624064 bytes, the largest fall of MemAvailable while verifying fork 1) |
| 4 btrfs snapshot | fan_stopped | 100 (100 to 100) | planned: all 100 forks made |
| 5 Neon branch | chain | 100 (100 to 100) | planned: all 100 forks made |
| 5 Neon branch | fan_running | 44 (43 to 45) | limit: memory: MemAvailable 692510720 bytes (/proc/meminfo) < 700000000 floor + 56868864 verify reserve (4 forks to verify with fork 46 x 14217216 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 56868864 bytes (4 x 14217216 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 761835520 bytes (/proc/meminfo) < 700000000 floor + 83001344 verify reserve (4 forks to verify with fork 45 x 20750336 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 83001344 bytes (4 x 20750336 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 781209600 bytes (/proc/meminfo) < 700000000 floor + 111656960 verify reserve (4 forks to verify with fork 45 x 27914240 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 111656960 bytes (4 x 27914240 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 842317824 bytes (/proc/meminfo) < 700000000 floor + 155910144 verify reserve (4 forks to verify with fork 44 x 38977536 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 155910144 bytes (4 x 38977536 bytes, the largest fall of MemAvailable while verifying fork 1); limit: memory: MemAvailable 846352384 bytes (/proc/meminfo) < 700000000 floor + 185696256 verify reserve (4 forks to verify with fork 44 x 46424064 bytes, the largest fall of MemAvailable while verifying fork 1); verify pass: 4 of 4 forks verified, reserve 185696256 bytes (4 x 46424064 bytes, the largest fall of MemAvailable while verifying fork 1) |
| 5 Neon branch | fan_stopped | 100 (100 to 100) | planned: all 100 forks made |

| method | mode | metric | fork k | n | median (min to max) |
|---|---|---|---|---|---|
| 1 pg_dump | pg_restore | chain | alloc_data_remaining_bytes | 1 | 5 | 1,360.4 MB (1,360.1 MB to 1,361.0 MB) |
| 1 pg_dump | pg_restore | chain | alloc_data_remaining_bytes | 10 | 5 | 13,623.1 MB (13,622.1 MB to 13,624.9 MB) |
| 1 pg_dump | pg_restore | chain | alloc_data_remaining_bytes | 75 | 2 | 102,180.9 MB (102,179.0 MB to 102,182.8 MB) |
| 1 pg_dump | pg_restore | chain | alloc_data_remaining_bytes | 76 | 3 | 103,541.5 MB (103,538.7 MB to 103,543.4 MB) |
| 1 pg_dump | pg_restore | chain | alloc_meta_remaining_bytes | 1 | 5 | 2.3 MB (2.1 MB to 2.5 MB) |
| 1 pg_dump | pg_restore | chain | alloc_meta_remaining_bytes | 10 | 5 | 23.2 MB (22.9 MB to 23.6 MB) |
| 1 pg_dump | pg_restore | chain | alloc_meta_remaining_bytes | 75 | 2 | 165.4 MB (164.9 MB to 165.9 MB) |
| 1 pg_dump | pg_restore | chain | alloc_meta_remaining_bytes | 76 | 3 | 165.6 MB (165.5 MB to 165.9 MB) |
| 1 pg_dump | pg_restore | chain | complete | 1 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | complete | 2 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | complete | 10 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | complete | 75 | 2 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | complete | 76 | 3 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | excl_total_bytes | 1 | 5 | 1,359.3 MB (1,359.3 MB to 1,359.3 MB) |
| 1 pg_dump | pg_restore | chain | excl_total_bytes | 10 | 5 | 13,593.6 MB (13,593.6 MB to 13,593.6 MB) |
| 1 pg_dump | pg_restore | chain | excl_total_bytes | 75 | 2 | 101,951.2 MB (101,951.2 MB to 101,951.2 MB) |
| 1 pg_dump | pg_restore | chain | excl_total_bytes | 76 | 3 | 103,310.5 MB (103,310.5 MB to 103,310.5 MB) |
| 1 pg_dump | pg_restore | chain | independent | 1 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | independent | 2 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | independent | 10 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | independent | 75 | 2 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | independent | 76 | 3 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | chain | time_to_answer_ms | 1 | 5 | 9.23 s (8.87 s to 9.29 s) |
| 1 pg_dump | pg_restore | chain | time_to_answer_ms | 2 | 5 | 10.17 s (9.33 s to 10.22 s) |
| 1 pg_dump | pg_restore | chain | time_to_answer_ms | 10 | 5 | 10.16 s (9.68 s to 10.44 s) |
| 1 pg_dump | pg_restore | chain | time_to_answer_ms | 76 | 3 | 10.31 s (9.88 s to 10.64 s) |
| 1 pg_dump | pg_restore | fan | alloc_data_remaining_bytes | 1 | 5 | 1,360.4 MB (1,360.3 MB to 1,360.9 MB) |
| 1 pg_dump | pg_restore | fan | alloc_data_remaining_bytes | 10 | 5 | 13,633.4 MB (13,632.6 MB to 13,635.2 MB) |
| 1 pg_dump | pg_restore | fan | alloc_data_remaining_bytes | 75 | 2 | 102,262.8 MB (102,260.5 MB to 102,265.2 MB) |
| 1 pg_dump | pg_restore | fan | alloc_data_remaining_bytes | 76 | 3 | 103,632.9 MB (103,632.9 MB to 103,636.1 MB) |
| 1 pg_dump | pg_restore | fan | alloc_meta_remaining_bytes | 1 | 5 | 2.3 MB (2.2 MB to 2.4 MB) |
| 1 pg_dump | pg_restore | fan | alloc_meta_remaining_bytes | 10 | 5 | 23.5 MB (22.9 MB to 23.6 MB) |
| 1 pg_dump | pg_restore | fan | alloc_meta_remaining_bytes | 75 | 2 | 166.5 MB (166.2 MB to 166.7 MB) |
| 1 pg_dump | pg_restore | fan | alloc_meta_remaining_bytes | 76 | 3 | 168.5 MB (167.5 MB to 169.0 MB) |
| 1 pg_dump | pg_restore | fan | complete | 1 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | complete | 2 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | complete | 10 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | complete | 75 | 2 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | complete | 76 | 3 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | excl_total_bytes | 1 | 5 | 1,359.3 MB (1,359.3 MB to 1,359.3 MB) |
| 1 pg_dump | pg_restore | fan | excl_total_bytes | 10 | 5 | 13,593.5 MB (13,593.5 MB to 13,593.5 MB) |
| 1 pg_dump | pg_restore | fan | excl_total_bytes | 75 | 2 | 101,951.2 MB (101,951.2 MB to 101,951.2 MB) |
| 1 pg_dump | pg_restore | fan | excl_total_bytes | 76 | 3 | 103,310.5 MB (103,310.5 MB to 103,310.5 MB) |
| 1 pg_dump | pg_restore | fan | independent | 1 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | independent | 2 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | independent | 10 | 5 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | independent | 75 | 2 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | independent | 76 | 3 | 1 (1 to 1) |
| 1 pg_dump | pg_restore | fan | time_to_answer_ms | 1 | 5 | 8.78 s (8.76 s to 9.09 s) |
| 1 pg_dump | pg_restore | fan | time_to_answer_ms | 2 | 5 | 9.47 s (9.30 s to 9.77 s) |
| 1 pg_dump | pg_restore | fan | time_to_answer_ms | 10 | 5 | 10.09 s (9.99 s to 10.26 s) |
| 1 pg_dump | pg_restore | fan | time_to_answer_ms | 76 | 3 | 10.24 s (9.93 s to 10.51 s) |
| 2 TEMPLATE WAL_LOG | chain | alloc_data_remaining_bytes | 1 | 5 | 1,360.0 MB (1,360.0 MB to 1,360.0 MB) |
| 2 TEMPLATE WAL_LOG | chain | alloc_data_remaining_bytes | 10 | 5 | 13,599.4 MB (13,599.4 MB to 13,599.4 MB) |
| 2 TEMPLATE WAL_LOG | chain | alloc_data_remaining_bytes | 76 | 2 | 103,354.0 MB (103,354.0 MB to 103,354.0 MB) |
| 2 TEMPLATE WAL_LOG | chain | alloc_data_remaining_bytes | 77 | 3 | 104,713.8 MB (104,713.7 MB to 104,713.9 MB) |
| 2 TEMPLATE WAL_LOG | chain | alloc_meta_remaining_bytes | 1 | 5 | 2.4 MB (2.3 MB to 2.4 MB) |
| 2 TEMPLATE WAL_LOG | chain | alloc_meta_remaining_bytes | 10 | 5 | 23.3 MB (22.9 MB to 23.6 MB) |
| 2 TEMPLATE WAL_LOG | chain | alloc_meta_remaining_bytes | 76 | 2 | 170.8 MB (170.6 MB to 171.0 MB) |
| 2 TEMPLATE WAL_LOG | chain | alloc_meta_remaining_bytes | 77 | 3 | 172.3 MB (171.1 MB to 172.6 MB) |
| 2 TEMPLATE WAL_LOG | chain | complete | 1 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | complete | 2 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | complete | 10 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | complete | 76 | 2 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | complete | 77 | 3 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | excl_total_bytes | 1 | 5 | 1,359.9 MB (1,359.9 MB to 1,359.9 MB) |
| 2 TEMPLATE WAL_LOG | chain | excl_total_bytes | 10 | 5 | 13,599.2 MB (13,599.2 MB to 13,599.2 MB) |
| 2 TEMPLATE WAL_LOG | chain | excl_total_bytes | 76 | 2 | 103,353.4 MB (103,353.4 MB to 103,353.4 MB) |
| 2 TEMPLATE WAL_LOG | chain | excl_total_bytes | 77 | 3 | 104,713.3 MB (104,713.3 MB to 104,713.3 MB) |
| 2 TEMPLATE WAL_LOG | chain | independent | 1 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | independent | 2 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | independent | 10 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | independent | 76 | 2 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | independent | 77 | 3 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | chain | time_to_answer_ms | 1 | 5 | 1.70 s (1.62 s to 1.74 s) |
| 2 TEMPLATE WAL_LOG | chain | time_to_answer_ms | 2 | 5 | 2.25 s (2.08 s to 2.39 s) |
| 2 TEMPLATE WAL_LOG | chain | time_to_answer_ms | 10 | 5 | 2.42 s (2.27 s to 2.50 s) |
| 2 TEMPLATE WAL_LOG | chain | time_to_answer_ms | 77 | 3 | 2.82 s (2.64 s to 3.05 s) |
| 2 TEMPLATE WAL_LOG | fan | alloc_data_remaining_bytes | 1 | 5 | 1,360.0 MB (1,360.0 MB to 1,360.0 MB) |
| 2 TEMPLATE WAL_LOG | fan | alloc_data_remaining_bytes | 10 | 5 | 13,599.3 MB (13,599.3 MB to 13,599.3 MB) |
| 2 TEMPLATE WAL_LOG | fan | alloc_data_remaining_bytes | 76 | 2 | 103,353.9 MB (103,353.8 MB to 103,353.9 MB) |
| 2 TEMPLATE WAL_LOG | fan | alloc_data_remaining_bytes | 77 | 3 | 104,713.7 MB (104,713.7 MB to 104,713.8 MB) |
| 2 TEMPLATE WAL_LOG | fan | alloc_meta_remaining_bytes | 1 | 5 | 2.3 MB (2.2 MB to 2.3 MB) |
| 2 TEMPLATE WAL_LOG | fan | alloc_meta_remaining_bytes | 10 | 5 | 22.8 MB (22.5 MB to 22.9 MB) |
| 2 TEMPLATE WAL_LOG | fan | alloc_meta_remaining_bytes | 76 | 2 | 167.6 MB (167.2 MB to 167.9 MB) |
| 2 TEMPLATE WAL_LOG | fan | alloc_meta_remaining_bytes | 77 | 3 | 171.2 MB (170.7 MB to 171.2 MB) |
| 2 TEMPLATE WAL_LOG | fan | complete | 1 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | complete | 2 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | complete | 10 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | complete | 76 | 2 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | complete | 77 | 3 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | excl_total_bytes | 1 | 5 | 1,359.9 MB (1,359.9 MB to 1,359.9 MB) |
| 2 TEMPLATE WAL_LOG | fan | excl_total_bytes | 10 | 5 | 13,599.2 MB (13,599.2 MB to 13,599.2 MB) |
| 2 TEMPLATE WAL_LOG | fan | excl_total_bytes | 76 | 2 | 103,353.4 MB (103,353.4 MB to 103,353.4 MB) |
| 2 TEMPLATE WAL_LOG | fan | excl_total_bytes | 77 | 3 | 104,713.3 MB (104,713.3 MB to 104,713.3 MB) |
| 2 TEMPLATE WAL_LOG | fan | independent | 1 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | independent | 2 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | independent | 10 | 5 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | independent | 76 | 2 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | independent | 77 | 3 | 1 (1 to 1) |
| 2 TEMPLATE WAL_LOG | fan | time_to_answer_ms | 1 | 5 | 1.73 s (1.69 s to 1.81 s) |
| 2 TEMPLATE WAL_LOG | fan | time_to_answer_ms | 2 | 5 | 2.25 s (2.21 s to 2.38 s) |
| 2 TEMPLATE WAL_LOG | fan | time_to_answer_ms | 10 | 5 | 2.22 s (2.12 s to 2.43 s) |
| 2 TEMPLATE WAL_LOG | fan | time_to_answer_ms | 77 | 3 | 2.35 s (2.21 s to 2.38 s) |
| 3 TEMPLATE FILE_COPY clone | chain | alloc_data_remaining_bytes | 1 | 5 | 57,344 bytes (57,344 bytes to 57,344 bytes) |
| 3 TEMPLATE FILE_COPY clone | chain | alloc_data_remaining_bytes | 10 | 5 | 229,376 bytes (229,376 bytes to 229,376 bytes) |
| 3 TEMPLATE FILE_COPY clone | chain | alloc_data_remaining_bytes | 100 | 5 | 344,064 bytes (344,064 bytes to 344,064 bytes) |
| 3 TEMPLATE FILE_COPY clone | chain | alloc_meta_remaining_bytes | 1 | 5 | 458,752 bytes (425,984 bytes to 475,136 bytes) |
| 3 TEMPLATE FILE_COPY clone | chain | alloc_meta_remaining_bytes | 10 | 5 | 4.3 MB (4.2 MB to 4.3 MB) |
| 3 TEMPLATE FILE_COPY clone | chain | alloc_meta_remaining_bytes | 100 | 5 | 45.3 MB (45.2 MB to 45.5 MB) |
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
| 3 TEMPLATE FILE_COPY clone | chain | time_to_answer_ms | 1 | 5 | 133.2 ms (112.4 ms to 143.3 ms) |
| 3 TEMPLATE FILE_COPY clone | chain | time_to_answer_ms | 2 | 5 | 130.1 ms (119.4 ms to 137.7 ms) |
| 3 TEMPLATE FILE_COPY clone | chain | time_to_answer_ms | 10 | 5 | 143.0 ms (133.8 ms to 151.8 ms) |
| 3 TEMPLATE FILE_COPY clone | chain | time_to_answer_ms | 100 | 5 | 136.7 ms (131.6 ms to 141.7 ms) |
| 3 TEMPLATE FILE_COPY clone | fan | alloc_data_remaining_bytes | 1 | 5 | 57,344 bytes (57,344 bytes to 57,344 bytes) |
| 3 TEMPLATE FILE_COPY clone | fan | alloc_data_remaining_bytes | 10 | 5 | 172,032 bytes (172,032 bytes to 172,032 bytes) |
| 3 TEMPLATE FILE_COPY clone | fan | alloc_data_remaining_bytes | 100 | 5 | 229,376 bytes (229,376 bytes to 229,376 bytes) |
| 3 TEMPLATE FILE_COPY clone | fan | alloc_meta_remaining_bytes | 1 | 5 | 409,600 bytes (409,600 bytes to 442,368 bytes) |
| 3 TEMPLATE FILE_COPY clone | fan | alloc_meta_remaining_bytes | 10 | 5 | 4.2 MB (4.2 MB to 4.3 MB) |
| 3 TEMPLATE FILE_COPY clone | fan | alloc_meta_remaining_bytes | 100 | 5 | 45.3 MB (45.1 MB to 45.5 MB) |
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
| 3 TEMPLATE FILE_COPY clone | fan | time_to_answer_ms | 1 | 5 | 128.9 ms (125.3 ms to 142.1 ms) |
| 3 TEMPLATE FILE_COPY clone | fan | time_to_answer_ms | 2 | 5 | 128.5 ms (119.7 ms to 146.6 ms) |
| 3 TEMPLATE FILE_COPY clone | fan | time_to_answer_ms | 10 | 5 | 142.4 ms (118.3 ms to 166.6 ms) |
| 3 TEMPLATE FILE_COPY clone | fan | time_to_answer_ms | 100 | 5 | 138.0 ms (134.3 ms to 148.8 ms) |
| 3c TEMPLATE FILE_COPY copy | chain | alloc_data_remaining_bytes | 1 | 5 | 1,360.0 MB (1,360.0 MB to 1,360.0 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | alloc_data_remaining_bytes | 10 | 5 | 13,599.4 MB (13,599.4 MB to 13,599.4 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | alloc_data_remaining_bytes | 77 | 4 | 104,713.6 MB (104,713.6 MB to 104,713.6 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | alloc_data_remaining_bytes | 78 | 1 | 106,073.6 MB |
| 3c TEMPLATE FILE_COPY copy | chain | alloc_meta_remaining_bytes | 1 | 5 | 1.9 MB (1.9 MB to 2.0 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | alloc_meta_remaining_bytes | 10 | 5 | 19.4 MB (19.4 MB to 19.6 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | alloc_meta_remaining_bytes | 77 | 4 | 156.6 MB (156.4 MB to 156.8 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | alloc_meta_remaining_bytes | 78 | 1 | 158.6 MB |
| 3c TEMPLATE FILE_COPY copy | chain | complete | 1 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | complete | 2 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | complete | 10 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | complete | 77 | 4 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | complete | 78 | 1 | 1 |
| 3c TEMPLATE FILE_COPY copy | chain | excl_total_bytes | 1 | 5 | 1,359.9 MB (1,359.9 MB to 1,359.9 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | excl_total_bytes | 10 | 5 | 13,599.2 MB (13,599.2 MB to 13,599.2 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | excl_total_bytes | 77 | 4 | 104,713.3 MB (104,713.3 MB to 104,713.3 MB) |
| 3c TEMPLATE FILE_COPY copy | chain | excl_total_bytes | 78 | 1 | 106,073.3 MB |
| 3c TEMPLATE FILE_COPY copy | chain | independent | 1 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | independent | 2 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | independent | 10 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | independent | 77 | 4 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | chain | independent | 78 | 1 | 1 |
| 3c TEMPLATE FILE_COPY copy | chain | time_to_answer_ms | 1 | 5 | 828.2 ms (766.4 ms to 885.2 ms) |
| 3c TEMPLATE FILE_COPY copy | chain | time_to_answer_ms | 2 | 5 | 704.1 ms (671.7 ms to 862.8 ms) |
| 3c TEMPLATE FILE_COPY copy | chain | time_to_answer_ms | 10 | 5 | 926.9 ms (751.5 ms to 1.06 s) |
| 3c TEMPLATE FILE_COPY copy | chain | time_to_answer_ms | 78 | 1 | 967.3 ms |
| 3c TEMPLATE FILE_COPY copy | fan | alloc_data_remaining_bytes | 1 | 5 | 1,360.0 MB (1,360.0 MB to 1,360.0 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | alloc_data_remaining_bytes | 10 | 5 | 13,599.3 MB (13,599.3 MB to 13,599.3 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | alloc_data_remaining_bytes | 76 | 4 | 103,353.6 MB (103,353.6 MB to 103,353.6 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | alloc_data_remaining_bytes | 78 | 1 | 106,073.4 MB |
| 3c TEMPLATE FILE_COPY copy | fan | alloc_meta_remaining_bytes | 1 | 5 | 2.0 MB (1.9 MB to 2.0 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | alloc_meta_remaining_bytes | 10 | 5 | 19.5 MB (19.4 MB to 19.5 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | alloc_meta_remaining_bytes | 76 | 4 | 148.6 MB (148.5 MB to 148.9 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | alloc_meta_remaining_bytes | 78 | 1 | 152.2 MB |
| 3c TEMPLATE FILE_COPY copy | fan | complete | 1 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | complete | 2 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | complete | 10 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | complete | 76 | 4 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | complete | 78 | 1 | 1 |
| 3c TEMPLATE FILE_COPY copy | fan | excl_total_bytes | 1 | 5 | 1,359.9 MB (1,359.9 MB to 1,359.9 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | excl_total_bytes | 10 | 5 | 13,599.2 MB (13,599.2 MB to 13,599.2 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | excl_total_bytes | 76 | 4 | 103,353.4 MB (103,353.4 MB to 103,353.4 MB) |
| 3c TEMPLATE FILE_COPY copy | fan | excl_total_bytes | 78 | 1 | 106,073.2 MB |
| 3c TEMPLATE FILE_COPY copy | fan | independent | 1 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | independent | 2 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | independent | 10 | 5 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | independent | 76 | 4 | 1 (1 to 1) |
| 3c TEMPLATE FILE_COPY copy | fan | independent | 78 | 1 | 1 |
| 3c TEMPLATE FILE_COPY copy | fan | time_to_answer_ms | 1 | 5 | 867.5 ms (797.3 ms to 900.9 ms) |
| 3c TEMPLATE FILE_COPY copy | fan | time_to_answer_ms | 2 | 5 | 722.6 ms (709.6 ms to 848.2 ms) |
| 3c TEMPLATE FILE_COPY copy | fan | time_to_answer_ms | 10 | 5 | 766.8 ms (644.0 ms to 825.1 ms) |
| 3c TEMPLATE FILE_COPY copy | fan | time_to_answer_ms | 78 | 1 | 859.4 ms |
| 4 btrfs snapshot | chain | alloc_data_remaining_bytes | 1 | 5 | 409,600 bytes (409,600 bytes to 409,600 bytes) |
| 4 btrfs snapshot | chain | alloc_data_remaining_bytes | 10 | 5 | 3.4 MB (3.4 MB to 3.4 MB) |
| 4 btrfs snapshot | chain | alloc_data_remaining_bytes | 100 | 5 | 30.6 MB (30.6 MB to 30.6 MB) |
| 4 btrfs snapshot | chain | alloc_meta_remaining_bytes | 1 | 5 | 278,528 bytes (278,528 bytes to 311,296 bytes) |
| 4 btrfs snapshot | chain | alloc_meta_remaining_bytes | 10 | 5 | 1.8 MB (1.8 MB to 2.0 MB) |
| 4 btrfs snapshot | chain | alloc_meta_remaining_bytes | 100 | 5 | 15.4 MB (15.0 MB to 17.4 MB) |
| 4 btrfs snapshot | chain | complete | 1 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | chain | complete | 2 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | chain | complete | 10 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | chain | complete | 100 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | chain | excl_total_bytes | 1 | 5 | 409,600 bytes (409,600 bytes to 409,600 bytes) |
| 4 btrfs snapshot | chain | excl_total_bytes | 10 | 5 | 3.4 MB (3.4 MB to 3.4 MB) |
| 4 btrfs snapshot | chain | excl_total_bytes | 100 | 5 | 30.6 MB (30.6 MB to 30.6 MB) |
| 4 btrfs snapshot | chain | independent | 1 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | chain | independent | 2 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | chain | independent | 10 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | chain | independent | 100 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | chain | time_to_answer_ms | 1 | 5 | 34.5 ms (32.0 ms to 37.6 ms) |
| 4 btrfs snapshot | chain | time_to_answer_ms | 2 | 5 | 31.1 ms (30.5 ms to 32.3 ms) |
| 4 btrfs snapshot | chain | time_to_answer_ms | 10 | 5 | 30.8 ms (30.6 ms to 32.0 ms) |
| 4 btrfs snapshot | chain | time_to_answer_ms | 100 | 5 | 31.8 ms (31.2 ms to 34.2 ms) |
| 4 btrfs snapshot | fan_running | alloc_data_remaining_bytes | 1 | 5 | 458,752 bytes (458,752 bytes to 458,752 bytes) |
| 4 btrfs snapshot | fan_running | alloc_data_remaining_bytes | 10 | 5 | 4.5 MB (4.4 MB to 4.5 MB) |
| 4 btrfs snapshot | fan_running | alloc_data_remaining_bytes | 37 | 2 | 16.6 MB (16.6 MB to 16.7 MB) |
| 4 btrfs snapshot | fan_running | alloc_data_remaining_bytes | 38 | 1 | 17.1 MB |
| 4 btrfs snapshot | fan_running | alloc_data_remaining_bytes | 39 | 1 | 17.5 MB |
| 4 btrfs snapshot | fan_running | alloc_data_remaining_bytes | 40 | 1 | 18.0 MB |
| 4 btrfs snapshot | fan_running | alloc_meta_remaining_bytes | 1 | 5 | 278,528 bytes (245,760 bytes to 294,912 bytes) |
| 4 btrfs snapshot | fan_running | alloc_meta_remaining_bytes | 10 | 5 | 2.5 MB (2.3 MB to 2.6 MB) |
| 4 btrfs snapshot | fan_running | alloc_meta_remaining_bytes | 37 | 2 | 8.9 MB (8.8 MB to 9.1 MB) |
| 4 btrfs snapshot | fan_running | alloc_meta_remaining_bytes | 38 | 1 | 9.0 MB |
| 4 btrfs snapshot | fan_running | alloc_meta_remaining_bytes | 39 | 1 | 9.9 MB |
| 4 btrfs snapshot | fan_running | alloc_meta_remaining_bytes | 40 | 1 | 8.7 MB |
| 4 btrfs snapshot | fan_running | complete | 1 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_running | complete | 2 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_running | complete | 10 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_running | complete | 37 | 2 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_running | complete | 38 | 1 | 1 |
| 4 btrfs snapshot | fan_running | complete | 39 | 1 | 1 |
| 4 btrfs snapshot | fan_running | complete | 40 | 1 | 1 |
| 4 btrfs snapshot | fan_running | excl_total_bytes | 1 | 5 | 458,752 bytes (458,752 bytes to 458,752 bytes) |
| 4 btrfs snapshot | fan_running | excl_total_bytes | 10 | 5 | 4.5 MB (4.4 MB to 4.5 MB) |
| 4 btrfs snapshot | fan_running | excl_total_bytes | 37 | 2 | 16.6 MB (16.6 MB to 16.7 MB) |
| 4 btrfs snapshot | fan_running | excl_total_bytes | 38 | 1 | 17.1 MB |
| 4 btrfs snapshot | fan_running | excl_total_bytes | 39 | 1 | 17.5 MB |
| 4 btrfs snapshot | fan_running | excl_total_bytes | 40 | 1 | 18.0 MB |
| 4 btrfs snapshot | fan_running | independent | 1 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_running | independent | 2 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_running | independent | 10 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_running | independent | 37 | 2 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_running | independent | 38 | 1 | 1 |
| 4 btrfs snapshot | fan_running | independent | 39 | 1 | 1 |
| 4 btrfs snapshot | fan_running | independent | 40 | 1 | 1 |
| 4 btrfs snapshot | fan_running | mem_available_after_verify_bytes | 37 | 2 | 1,009.4 MB (1,007.9 MB to 1,010.9 MB) |
| 4 btrfs snapshot | fan_running | mem_available_after_verify_bytes | 38 | 1 | 967.2 MB |
| 4 btrfs snapshot | fan_running | mem_available_after_verify_bytes | 39 | 1 | 941.8 MB |
| 4 btrfs snapshot | fan_running | mem_available_after_verify_bytes | 40 | 1 | 892.9 MB |
| 4 btrfs snapshot | fan_running | time_to_answer_ms | 1 | 5 | 35.5 ms (34.1 ms to 40.6 ms) |
| 4 btrfs snapshot | fan_running | time_to_answer_ms | 2 | 5 | 31.7 ms (31.0 ms to 32.8 ms) |
| 4 btrfs snapshot | fan_running | time_to_answer_ms | 10 | 5 | 33.2 ms (31.4 ms to 33.3 ms) |
| 4 btrfs snapshot | fan_running | time_to_answer_ms | 40 | 1 | 33.7 ms |
| 4 btrfs snapshot | fan_running | verify_mem_drop_bytes | 1 | 5 | 203.2 MB (178.4 MB to 225.6 MB) |
| 4 btrfs snapshot | fan_stopped | alloc_data_remaining_bytes | 1 | 5 | 409,600 bytes (409,600 bytes to 409,600 bytes) |
| 4 btrfs snapshot | fan_stopped | alloc_data_remaining_bytes | 10 | 5 | 3.3 MB (3.3 MB to 3.3 MB) |
| 4 btrfs snapshot | fan_stopped | alloc_data_remaining_bytes | 100 | 5 | 30.3 MB (30.3 MB to 30.3 MB) |
| 4 btrfs snapshot | fan_stopped | alloc_meta_remaining_bytes | 1 | 5 | 245,760 bytes (229,376 bytes to 262,144 bytes) |
| 4 btrfs snapshot | fan_stopped | alloc_meta_remaining_bytes | 10 | 5 | 2.1 MB (2.1 MB to 2.2 MB) |
| 4 btrfs snapshot | fan_stopped | alloc_meta_remaining_bytes | 100 | 5 | 20.1 MB (20.1 MB to 20.4 MB) |
| 4 btrfs snapshot | fan_stopped | complete | 1 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_stopped | complete | 2 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_stopped | complete | 10 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_stopped | complete | 100 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_stopped | excl_total_bytes | 1 | 5 | 409,600 bytes (409,600 bytes to 409,600 bytes) |
| 4 btrfs snapshot | fan_stopped | excl_total_bytes | 10 | 5 | 3.3 MB (3.3 MB to 3.3 MB) |
| 4 btrfs snapshot | fan_stopped | excl_total_bytes | 100 | 5 | 30.3 MB (30.3 MB to 30.3 MB) |
| 4 btrfs snapshot | fan_stopped | independent | 1 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_stopped | independent | 2 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_stopped | independent | 10 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_stopped | independent | 100 | 5 | 1 (1 to 1) |
| 4 btrfs snapshot | fan_stopped | time_to_answer_ms | 1 | 5 | 32.2 ms (31.0 ms to 35.4 ms) |
| 4 btrfs snapshot | fan_stopped | time_to_answer_ms | 2 | 5 | 30.9 ms (29.8 ms to 31.9 ms) |
| 4 btrfs snapshot | fan_stopped | time_to_answer_ms | 10 | 5 | 31.7 ms (30.2 ms to 32.3 ms) |
| 4 btrfs snapshot | fan_stopped | time_to_answer_ms | 100 | 5 | 33.6 ms (31.2 ms to 35.9 ms) |
| 5 Neon branch | chain | complete | 1 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | complete | 2 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | complete | 10 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | complete | 100 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | independent | 1 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | independent | 2 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | independent | 10 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | independent | 100 | 5 | 1 (1 to 1) |
| 5 Neon branch | chain | neon_local_total_bytes | 1 | 5 | 462,848 bytes (462,848 bytes to 462,848 bytes) |
| 5 Neon branch | chain | neon_local_total_bytes | 10 | 5 | 2.8 MB (2.8 MB to 2.8 MB) |
| 5 Neon branch | chain | neon_local_total_bytes | 100 | 5 | 8.8 MB (8.7 MB to 8.9 MB) |
| 5 Neon branch | chain | neon_remote_total_bytes | 1 | 5 | 1.1 MB (1.1 MB to 1.1 MB) |
| 5 Neon branch | chain | neon_remote_total_bytes | 10 | 5 | 3.4 MB (3.4 MB to 3.5 MB) |
| 5 Neon branch | chain | neon_remote_total_bytes | 100 | 5 | 9.5 MB (9.5 MB to 9.9 MB) |
| 5 Neon branch | chain | neon_safekeeper_total_bytes | 1 | 5 | 43.8 MB (43.8 MB to 43.8 MB) |
| 5 Neon branch | chain | neon_safekeeper_total_bytes | 10 | 5 | 435.6 MB (435.5 MB to 435.6 MB) |
| 5 Neon branch | chain | neon_safekeeper_total_bytes | 100 | 5 | 4,630.1 MB (4,629.3 MB to 4,632.8 MB) |
| 5 Neon branch | chain | time_to_answer_ms | 1 | 5 | 247.8 ms (243.2 ms to 252.9 ms) |
| 5 Neon branch | chain | time_to_answer_ms | 2 | 5 | 251.3 ms (240.5 ms to 266.5 ms) |
| 5 Neon branch | chain | time_to_answer_ms | 10 | 5 | 221.2 ms (203.3 ms to 227.1 ms) |
| 5 Neon branch | chain | time_to_answer_ms | 100 | 5 | 358.1 ms (325.7 ms to 403.7 ms) |
| 5 Neon branch | fan_running | complete | 1 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_running | complete | 2 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_running | complete | 10 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_running | complete | 43 | 2 | 1 (1 to 1) |
| 5 Neon branch | fan_running | complete | 44 | 2 | 1 (1 to 1) |
| 5 Neon branch | fan_running | complete | 45 | 1 | 1 |
| 5 Neon branch | fan_running | independent | 1 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_running | independent | 2 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_running | independent | 10 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_running | independent | 43 | 2 | 1 (1 to 1) |
| 5 Neon branch | fan_running | independent | 44 | 2 | 1 (1 to 1) |
| 5 Neon branch | fan_running | independent | 45 | 1 | 1 |
| 5 Neon branch | fan_running | mem_available_after_verify_bytes | 43 | 2 | 840.6 MB (836.9 MB to 844.3 MB) |
| 5 Neon branch | fan_running | mem_available_after_verify_bytes | 44 | 2 | 788.7 MB (780.1 MB to 797.3 MB) |
| 5 Neon branch | fan_running | mem_available_after_verify_bytes | 45 | 1 | 751.1 MB |
| 5 Neon branch | fan_running | neon_local_total_bytes | 1 | 5 | 397,312 bytes (397,312 bytes to 397,312 bytes) |
| 5 Neon branch | fan_running | neon_local_total_bytes | 10 | 5 | 2.4 MB (2.4 MB to 2.4 MB) |
| 5 Neon branch | fan_running | neon_local_total_bytes | 43 | 2 | 7.7 MB (7.7 MB to 7.7 MB) |
| 5 Neon branch | fan_running | neon_local_total_bytes | 44 | 2 | 7.8 MB (7.7 MB to 7.8 MB) |
| 5 Neon branch | fan_running | neon_local_total_bytes | 45 | 1 | 7.9 MB |
| 5 Neon branch | fan_running | neon_remote_total_bytes | 1 | 5 | 1.0 MB (1.0 MB to 1.0 MB) |
| 5 Neon branch | fan_running | neon_remote_total_bytes | 10 | 5 | 3.0 MB (3.0 MB to 3.0 MB) |
| 5 Neon branch | fan_running | neon_remote_total_bytes | 43 | 2 | 8.3 MB (8.3 MB to 8.3 MB) |
| 5 Neon branch | fan_running | neon_remote_total_bytes | 44 | 2 | 8.4 MB (8.3 MB to 8.4 MB) |
| 5 Neon branch | fan_running | neon_remote_total_bytes | 45 | 1 | 8.6 MB |
| 5 Neon branch | fan_running | neon_safekeeper_total_bytes | 1 | 5 | 43.7 MB (43.7 MB to 43.7 MB) |
| 5 Neon branch | fan_running | neon_safekeeper_total_bytes | 10 | 5 | 437.8 MB (437.8 MB to 437.8 MB) |
| 5 Neon branch | fan_running | neon_safekeeper_total_bytes | 43 | 2 | 1,880.2 MB (1,880.2 MB to 1,880.2 MB) |
| 5 Neon branch | fan_running | neon_safekeeper_total_bytes | 44 | 2 | 1,923.9 MB (1,923.9 MB to 1,923.9 MB) |
| 5 Neon branch | fan_running | neon_safekeeper_total_bytes | 45 | 1 | 1,967.6 MB |
| 5 Neon branch | fan_running | time_to_answer_ms | 1 | 5 | 234.7 ms (232.6 ms to 242.8 ms) |
| 5 Neon branch | fan_running | time_to_answer_ms | 2 | 5 | 236.8 ms (234.5 ms to 249.3 ms) |
| 5 Neon branch | fan_running | time_to_answer_ms | 10 | 5 | 252.1 ms (238.7 ms to 278.2 ms) |
| 5 Neon branch | fan_running | time_to_answer_ms | 45 | 1 | 247.2 ms |
| 5 Neon branch | fan_running | verify_mem_drop_bytes | 1 | 5 | 27.9 MB (14.2 MB to 46.4 MB) |
| 5 Neon branch | fan_stopped | complete | 1 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | complete | 2 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | complete | 10 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | complete | 100 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | independent | 1 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | independent | 2 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | independent | 10 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | independent | 100 | 5 | 1 (1 to 1) |
| 5 Neon branch | fan_stopped | neon_local_total_bytes | 1 | 5 | 561,152 bytes (552,960 bytes to 585,728 bytes) |
| 5 Neon branch | fan_stopped | neon_local_total_bytes | 10 | 5 | 1.7 MB (1.6 MB to 1.7 MB) |
| 5 Neon branch | fan_stopped | neon_local_total_bytes | 100 | 5 | 2.5 MB (2.5 MB to 2.6 MB) |
| 5 Neon branch | fan_stopped | neon_remote_total_bytes | 1 | 5 | 561,152 bytes (552,960 bytes to 585,728 bytes) |
| 5 Neon branch | fan_stopped | neon_remote_total_bytes | 10 | 5 | 1.7 MB (1.6 MB to 1.7 MB) |
| 5 Neon branch | fan_stopped | neon_remote_total_bytes | 100 | 5 | 2.5 MB (2.5 MB to 2.6 MB) |
| 5 Neon branch | fan_stopped | neon_safekeeper_total_bytes | 1 | 5 | 43.7 MB (43.7 MB to 43.7 MB) |
| 5 Neon branch | fan_stopped | neon_safekeeper_total_bytes | 10 | 5 | 431.0 MB (431.0 MB to 431.0 MB) |
| 5 Neon branch | fan_stopped | neon_safekeeper_total_bytes | 100 | 5 | 4,288.2 MB (4,274.0 MB to 4,288.3 MB) |
| 5 Neon branch | fan_stopped | time_to_answer_ms | 1 | 5 | 239.9 ms (233.5 ms to 255.5 ms) |
| 5 Neon branch | fan_stopped | time_to_answer_ms | 2 | 5 | 213.2 ms (194.7 ms to 220.6 ms) |
| 5 Neon branch | fan_stopped | time_to_answer_ms | 10 | 5 | 205.8 ms (197.8 ms to 214.4 ms) |
| 5 Neon branch | fan_stopped | time_to_answer_ms | 100 | 5 | 220.6 ms (202.2 ms to 246.1 ms) |

Load ended before the fork answered: 0 of 20 answers under load (1 pg_dump | pg_restore 0, 4 btrfs snapshot 0, 4b cp --reflink, live 0, 5 Neon branch 0)

Kernel oom-kills in the guest during the run (journalctl -k): 0

Units repeated because the guest clock stepped inside them (first attempts under <experiment>_repeated): 0

## Failures, refusals and notes

- file_clone loaded refused: source database "bench" is being accessed by other users (There are 4 other sessions using the database.)
- wal_log loaded refused: source database "bench" is being accessed by other users (There are 4 other sessions using the database.)
