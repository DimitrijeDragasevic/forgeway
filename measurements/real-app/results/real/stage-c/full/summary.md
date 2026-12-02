# Stage C (full run)

Checks: 445 of 445 pass.

Steps are named by letter: A is the login, B onwards the steps of the session in the profile's order. Medians with minimum to maximum and the number of samples.

## Fresh copy

Each run of the server starts from a fresh copy of the reference state, made by the method restore: 24,324 (22,335 to 24,363, n=70) ms.

## What recording costs

The same session from a fresh copy, sent to the application itself and recorded at the session's client: with no boundary (direct), with the boundary recording the database and downstream traffic (record), and with the boundary and the clock and random control recording (record with control). The added time is the difference of the medians. It leaves out the boundary's inbound hop, which stage C does not use; its cost is slice 3's figure.

| step | direct ms | record ms | record with control ms | added by recording ms | added by recording with control ms |
|---|---|---|---|---|---|
| A | 106.5 (105.8 to 108.8, n=10) | 111.8 (110.2 to 112.9, n=10) | 111.9 (110.7 to 125.6, n=10) | 5.2 | 5.4 |
| B | 460.6 (457.0 to 551.0, n=10) | 468.3 (461.8 to 479.9, n=10) | 461.6 (458.3 to 472.9, n=10) | 7.7 | 1.0 |
| C | 192.8 (191.5 to 210.3, n=10) | 196.1 (194.6 to 198.0, n=10) | 196.9 (194.8 to 199.8, n=10) | 3.3 | 4.1 |
| D | 229.5 (226.3 to 236.2, n=10) | 229.7 (227.2 to 247.0, n=10) | 229.2 (227.2 to 238.5, n=10) | 0.2 | -0.3 |
| E | 175.3 (173.5 to 182.8, n=10) | 177.6 (176.3 to 183.8, n=10) | 177.6 (175.8 to 195.5, n=10) | 2.3 | 2.2 |
| F | 141.4 (140.6 to 142.8, n=10) | 144.6 (143.4 to 157.4, n=10) | 144.8 (144.1 to 145.4, n=10) | 3.2 | 3.3 |

| recording with control | value |
|---|---|
| database messages from the application | 292 (290 to 292, n=10) |
| database messages to the application | 2,889 (2,886 to 2,890, n=10) |
| database connections | 8 (8 to 8, n=10) |
| wall clock reads | 180 (178 to 181, n=10) |
| random source calls | 14 (14 to 14, n=10) |
| control log (bytes) | 5,365 (5,307 to 5,384, n=10) |

## Replay

Each recording made with the control is replayed: against a fresh copy of the reference state through the boundary's replay (fresh), and against the recording alone, with no database, by the stand-in (no database); each with no control and with the clock and random control replaying (with control). The two canaries replay with the control but leave the clock (canary clock) or the random source (canary random) real; a replay with the clock real must differ in more units than the one with full control (check clock_canary_noticed). Every response is compared with the recorded one, the hop headers left out. A difference unit is a differing status, a differing header, a declared part that differs, or a segment of the body that differs outside the declared parts.

| arm | replays | served | responses identical | difference units | status | listed headers | other headers | declared parts | unexplained segments | database messages differing, sent / received |
|---|---|---|---|---|---|---|---|---|---|---|
| fresh | 10 | 10 | 0 of 60 | 80 | 0 | 70 | 0 | 10 | 0 | 536 / 644 |
| fresh ctl | 10 | 10 | 50 of 60 | 20 | 0 | 10 | 0 | 10 | 0 | 460 / 620 |
| canary clock | 10 | 10 | 0 of 60 | 80 | 0 | 70 | 0 | 10 | 0 | 531 / 646 |
| canary random | 10 | 10 | 50 of 60 | 20 | 0 | 10 | 0 | 10 | 0 | 460 / 620 |
| no db | 10 | 10 | 0 of 60 | 560 | 60 | 120 | 150 | 0 | 230 | no database |
| no db ctl | 10 | 10 | 0 of 60 | 540 | 60 | 100 | 150 | 0 | 230 | no database |

Listed headers that differ, by name, over all replays: date 220, set-cookie 60, vary 100.

Per step, responses identical over all replays of the arm:

| step | fresh | fresh ctl | canary clock | canary random | no db | no db ctl |
|---|---|---|---|---|---|---|
| A | 0 of 10 | 0 of 10 | 0 of 10 | 0 of 10 | 0 of 10 | 0 of 10 |
| B | 0 of 10 | 10 of 10 | 0 of 10 | 10 of 10 | 0 of 10 | 0 of 10 |
| C | 0 of 10 | 10 of 10 | 0 of 10 | 10 of 10 | 0 of 10 | 0 of 10 |
| D | 0 of 10 | 10 of 10 | 0 of 10 | 10 of 10 | 0 of 10 | 0 of 10 |
| E | 0 of 10 | 10 of 10 | 0 of 10 | 10 of 10 | 0 of 10 | 0 of 10 |
| F | 0 of 10 | 10 of 10 | 0 of 10 | 10 of 10 | 0 of 10 | 0 of 10 |

Steps served per recording by the replays with no control. These counts never fail the run; only the replays with the control are checked for it (replay_served).

- fresh, recording 1: served 6 of 6 steps.
- no db, recording 1: served 6 of 6 steps.
- fresh, recording 2: served 6 of 6 steps.
- no db, recording 2: served 6 of 6 steps.
- fresh, recording 3: served 6 of 6 steps.
- no db, recording 3: served 6 of 6 steps.
- fresh, recording 4: served 6 of 6 steps.
- no db, recording 4: served 6 of 6 steps.
- fresh, recording 5: served 6 of 6 steps.
- no db, recording 5: served 6 of 6 steps.
- fresh, recording 6: served 6 of 6 steps.
- no db, recording 6: served 6 of 6 steps.
- fresh, recording 7: served 6 of 6 steps.
- no db, recording 7: served 6 of 6 steps.
- fresh, recording 8: served 6 of 6 steps.
- no db, recording 8: served 6 of 6 steps.
- fresh, recording 9: served 6 of 6 steps.
- no db, recording 9: served 6 of 6 steps.
- fresh, recording 10: served 6 of 6 steps.
- no db, recording 10: served 6 of 6 steps.

## Clock alignment in the replays with full control

The library answers clock reads in the order the process made them when recorded, whichever part of the application reads. A runtime timer that runs on real time changes how many reads a session makes, so a replay can make more reads than its recording (past the end, answered with the time zero) or fewer (recorded reads left unused); either way the reads after the first one out of line get answers recorded for other reads. A replay is out of line when it has either. The responses compared above and the checks replay_served and, with a database, state_matches_golden judge whether that mattered; more than 2 reads past the end fail replay_controlled. Replays the library wrote no counts for are left out; they fail that check.

| arm | replays out of line | clock reads past the end | recorded clock reads left unused |
|---|---|---|---|
| fresh ctl | 0 of 10 | 0 | 0 |
| no db ctl | 10 of 10 | 0 | 1486 |

## Clock and random control in the replays

Counts of the preload library, summed over the replays of the arm. Wall clock reads answered from the recording, from the real clock, or after the recording ran out (which answer the time zero); random bytes likewise.

| arm | wall reads | replayed | real | after the end | random calls | bytes replayed | bytes real | bytes after the end | opens of the random devices |
|---|---|---|---|---|---|---|---|---|---|
| fresh ctl | 1797 | 1797 | 0 | 0 | 140 | 5920 | 0 | 0 | 0 |
| canary clock | 1792 | 0 | 1792 | 0 | 140 | 5920 | 0 | 0 | 0 |
| canary random | 1797 | 1797 | 0 | 0 | 140 | 0 | 5920 | 0 | 0 |
| no db ctl | 311 | 311 | 0 | 0 | 140 | 5920 | 0 | 0 | 0 |

Clock control: leaving it out adds 60 difference units (20 with it, 80 without it, over 10 recordings).
Random control: no visible effect (20 difference units with it and without it, over 10 recordings).

A canary leaves one source real, which changes the application's path and with it the number of reads of the other source. Its reads of that source past the recording's end are counted in these lines and fail no check. No figure from a canary is a figure of a controlled replay.

Canary clock: 0 random bytes past the recording's end, answered with zero bytes (recording 1: 0, recording 2: 0, recording 3: 0, recording 4: 0, recording 5: 0, recording 6: 0, recording 7: 0, recording 8: 0, recording 9: 0, recording 10: 0).
Canary random: 0 clock reads past the recording's end, answered with the time zero (recording 1: 0, recording 2: 0, recording 3: 0, recording 4: 0, recording 5: 0, recording 6: 0, recording 7: 0, recording 8: 0, recording 9: 0, recording 10: 0).

## The stand-in

Summed over the replays with no database.

| arm | connections | connections without a recorded one | messages from the application as recorded | differing | past the recorded connection's end | messages sent |
|---|---|---|---|---|---|---|
| no db | 60 | 0 | 60 | 60 | 0 | 120 |
| no db ctl | 60 | 0 | 60 | 60 | 0 | 120 |

## Checks

- PASS route_closed_start probes_blocked=14 probes_reached=0 probes_without_route=2 rule_set_closed=1
- PASS build_measured_in_run measured=1
- PASS dump_present 
- PASS restore_exit rep=1 exit=0 error_lines=0
- PASS restore_objects rep=1 types_compared=8 types_differing=0
- PASS hook_keys_known unknown_keys=0
- PASS schema_as_restored rep=1 exit=0 keys_differing=0
- PASS hook_keys_known unknown_keys=0
- PASS prepare_exit rep=1 exit=0
- PASS hook_keys_known unknown_keys=0
- PASS schema_after_prepare rep=1 exit=0 keys_differing=0
- PASS prepare_applied_all rep=1 unrecorded_before=11 applied=11 unrecorded_after=0
- PASS restore_exit rep=2 exit=0 error_lines=0
- PASS restore_objects rep=2 types_compared=8 types_differing=0
- PASS hook_keys_known unknown_keys=0
- PASS schema_as_restored rep=2 exit=0 keys_differing=0
- PASS hook_keys_known unknown_keys=0
- PASS prepare_exit rep=2 exit=0
- PASS hook_keys_known unknown_keys=0
- PASS schema_after_prepare rep=2 exit=0 keys_differing=0
- PASS prepare_applied_all rep=2 unrecorded_before=11 applied=11 unrecorded_after=0
- PASS restore_exit rep=3 exit=0 error_lines=0
- PASS restore_objects rep=3 types_compared=8 types_differing=0
- PASS hook_keys_known unknown_keys=0
- PASS schema_as_restored rep=3 exit=0 keys_differing=0
- PASS hook_keys_known unknown_keys=0
- PASS prepare_exit rep=3 exit=0
- PASS hook_keys_known unknown_keys=0
- PASS schema_after_prepare rep=3 exit=0 keys_differing=0
- PASS prepare_applied_all rep=3 unrecorded_before=11 applied=11 unrecorded_after=0
- PASS restore_exit rep=4 exit=0 error_lines=0
- PASS restore_objects rep=4 types_compared=8 types_differing=0
- PASS hook_keys_known unknown_keys=0
- PASS schema_as_restored rep=4 exit=0 keys_differing=0
- PASS hook_keys_known unknown_keys=0
- PASS prepare_exit rep=4 exit=0
- PASS hook_keys_known unknown_keys=0
- PASS schema_after_prepare rep=4 exit=0 keys_differing=0
- PASS prepare_applied_all rep=4 unrecorded_before=11 applied=11 unrecorded_after=0
- PASS restore_exit rep=5 exit=0 error_lines=0
- PASS restore_objects rep=5 types_compared=8 types_differing=0
- PASS hook_keys_known unknown_keys=0
- PASS schema_as_restored rep=5 exit=0 keys_differing=0
- PASS hook_keys_known unknown_keys=0
- PASS prepare_exit rep=5 exit=0
- PASS hook_keys_known unknown_keys=0
- PASS schema_after_prepare rep=5 exit=0 keys_differing=0
- PASS prepare_applied_all rep=5 unrecorded_before=11 applied=11 unrecorded_after=0
- PASS end_states_identical restores=5 tables=61 identical_all=60 identical_without_time=61 differing_all=1 expected_differing_all=1 catalogs_identical=5
- PASS visitor_seeded 
- PASS tools_present tools=3 missing=0
- PASS writes_login_only arm=direct rep=1 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=direct rep=1 tables=61 tables_differing=0
- PASS session_steps arm=direct rep=1 steps=6 failing=0
- PASS writes_login_only arm=record rep=1 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=record rep=1 tables=61 tables_differing=0
- PASS session_steps arm=record rep=1 steps=6 failing=0
- PASS recording_complete arm=record rep=1 inbound=0 requested=6 pg_client_messages=292 pg_server_messages=2890 pg_connections=8 boundary_ended=1
- PASS writes_login_only arm=record_ctl rep=1 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=record_ctl rep=1 tables=61 tables_differing=0
- PASS session_steps arm=record_ctl rep=1 steps=6 failing=0
- PASS control_one_process arm=record_ctl rep=1 processes=1 watch_ran=1 watch_overflow=0
- PASS recording_complete arm=record_ctl rep=1 inbound=0 requested=6 pg_client_messages=292 pg_server_messages=2890 pg_connections=8 boundary_ended=1 ctl_log_bytes=5369 wall_reads=181 wall_replayed=0 wall_real=181 wall_exhausted=0 random_calls=14 random_replayed=0 random_real=592 random_exhausted=0 other_clock_reads=46270 random_dev_opens=0
- PASS recording_passed_on arm=record rep=1 steps=6 steps_direct=6 steps_differing=0
- PASS recording_passed_on arm=record_ctl rep=1 steps=6 steps_direct=6 steps_differing=0
- PASS writes_login_only arm=record rep=2 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=record rep=2 tables=61 tables_differing=0
- PASS session_steps arm=record rep=2 steps=6 failing=0
- PASS recording_complete arm=record rep=2 inbound=0 requested=6 pg_client_messages=290 pg_server_messages=2886 pg_connections=8 boundary_ended=1
- PASS writes_login_only arm=record_ctl rep=2 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=record_ctl rep=2 tables=61 tables_differing=0
- PASS session_steps arm=record_ctl rep=2 steps=6 failing=0
- PASS control_one_process arm=record_ctl rep=2 processes=1 watch_ran=1 watch_overflow=0
- PASS recording_complete arm=record_ctl rep=2 inbound=0 requested=6 pg_client_messages=292 pg_server_messages=2890 pg_connections=8 boundary_ended=1 ctl_log_bytes=5384 wall_reads=181 wall_replayed=0 wall_real=181 wall_exhausted=0 random_calls=14 random_replayed=0 random_real=592 random_exhausted=0 other_clock_reads=47198 random_dev_opens=0
- PASS writes_login_only arm=direct rep=2 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=direct rep=2 tables=61 tables_differing=0
- PASS session_steps arm=direct rep=2 steps=6 failing=0
- PASS recording_passed_on arm=record rep=2 steps=6 steps_direct=6 steps_differing=0
- PASS recording_passed_on arm=record_ctl rep=2 steps=6 steps_direct=6 steps_differing=0
- PASS writes_login_only arm=record_ctl rep=3 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=record_ctl rep=3 tables=61 tables_differing=0
- PASS session_steps arm=record_ctl rep=3 steps=6 failing=0
- PASS control_one_process arm=record_ctl rep=3 processes=1 watch_ran=1 watch_overflow=0
- PASS recording_complete arm=record_ctl rep=3 inbound=0 requested=6 pg_client_messages=291 pg_server_messages=2888 pg_connections=8 boundary_ended=1 ctl_log_bytes=5307 wall_reads=179 wall_replayed=0 wall_real=179 wall_exhausted=0 random_calls=14 random_replayed=0 random_real=592 random_exhausted=0 other_clock_reads=43097 random_dev_opens=0
- PASS writes_login_only arm=direct rep=3 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=direct rep=3 tables=61 tables_differing=0
- PASS session_steps arm=direct rep=3 steps=6 failing=0
- PASS writes_login_only arm=record rep=3 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=record rep=3 tables=61 tables_differing=0
- PASS session_steps arm=record rep=3 steps=6 failing=0
- PASS recording_complete arm=record rep=3 inbound=0 requested=6 pg_client_messages=291 pg_server_messages=2888 pg_connections=8 boundary_ended=1
- PASS recording_passed_on arm=record rep=3 steps=6 steps_direct=6 steps_differing=0
- PASS recording_passed_on arm=record_ctl rep=3 steps=6 steps_direct=6 steps_differing=0
- PASS writes_login_only arm=direct rep=4 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=direct rep=4 tables=61 tables_differing=0
- PASS session_steps arm=direct rep=4 steps=6 failing=0
- PASS writes_login_only arm=record rep=4 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=record rep=4 tables=61 tables_differing=0
- PASS session_steps arm=record rep=4 steps=6 failing=0
- PASS recording_complete arm=record rep=4 inbound=0 requested=6 pg_client_messages=291 pg_server_messages=2888 pg_connections=8 boundary_ended=1
- PASS writes_login_only arm=record_ctl rep=4 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=record_ctl rep=4 tables=61 tables_differing=0
- PASS session_steps arm=record_ctl rep=4 steps=6 failing=0
- PASS control_one_process arm=record_ctl rep=4 processes=1 watch_ran=1 watch_overflow=0
- PASS recording_complete arm=record_ctl rep=4 inbound=0 requested=6 pg_client_messages=292 pg_server_messages=2890 pg_connections=8 boundary_ended=1 ctl_log_bytes=5366 wall_reads=180 wall_replayed=0 wall_real=180 wall_exhausted=0 random_calls=14 random_replayed=0 random_real=592 random_exhausted=0 other_clock_reads=36130 random_dev_opens=0
- PASS recording_passed_on arm=record rep=4 steps=6 steps_direct=6 steps_differing=0
- PASS recording_passed_on arm=record_ctl rep=4 steps=6 steps_direct=6 steps_differing=0
- PASS writes_login_only arm=record rep=5 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=record rep=5 tables=61 tables_differing=0
- PASS session_steps arm=record rep=5 steps=6 failing=0
- PASS recording_complete arm=record rep=5 inbound=0 requested=6 pg_client_messages=291 pg_server_messages=2888 pg_connections=8 boundary_ended=1
- PASS writes_login_only arm=record_ctl rep=5 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=record_ctl rep=5 tables=61 tables_differing=0
- PASS session_steps arm=record_ctl rep=5 steps=6 failing=0
- PASS control_one_process arm=record_ctl rep=5 processes=1 watch_ran=1 watch_overflow=0
- PASS recording_complete arm=record_ctl rep=5 inbound=0 requested=6 pg_client_messages=291 pg_server_messages=2888 pg_connections=8 boundary_ended=1 ctl_log_bytes=5309 wall_reads=179 wall_replayed=0 wall_real=179 wall_exhausted=0 random_calls=14 random_replayed=0 random_real=592 random_exhausted=0 other_clock_reads=39744 random_dev_opens=0
- PASS writes_login_only arm=direct rep=5 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=direct rep=5 tables=61 tables_differing=0
- PASS session_steps arm=direct rep=5 steps=6 failing=0
- PASS recording_passed_on arm=record rep=5 steps=6 steps_direct=6 steps_differing=0
- PASS recording_passed_on arm=record_ctl rep=5 steps=6 steps_direct=6 steps_differing=0
- PASS writes_login_only arm=record_ctl rep=6 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=record_ctl rep=6 tables=61 tables_differing=0
- PASS session_steps arm=record_ctl rep=6 steps=6 failing=0
- PASS control_one_process arm=record_ctl rep=6 processes=1 watch_ran=1 watch_overflow=0
- PASS recording_complete arm=record_ctl rep=6 inbound=0 requested=6 pg_client_messages=290 pg_server_messages=2886 pg_connections=8 boundary_ended=1 ctl_log_bytes=5343 wall_reads=179 wall_replayed=0 wall_real=179 wall_exhausted=0 random_calls=14 random_replayed=0 random_real=592 random_exhausted=0 other_clock_reads=47702 random_dev_opens=0
- PASS writes_login_only arm=direct rep=6 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=direct rep=6 tables=61 tables_differing=0
- PASS session_steps arm=direct rep=6 steps=6 failing=0
- PASS writes_login_only arm=record rep=6 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=record rep=6 tables=61 tables_differing=0
- PASS session_steps arm=record rep=6 steps=6 failing=0
- PASS recording_complete arm=record rep=6 inbound=0 requested=6 pg_client_messages=292 pg_server_messages=2890 pg_connections=8 boundary_ended=1
- PASS recording_passed_on arm=record rep=6 steps=6 steps_direct=6 steps_differing=0
- PASS recording_passed_on arm=record_ctl rep=6 steps=6 steps_direct=6 steps_differing=0
- PASS writes_login_only arm=direct rep=7 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=direct rep=7 tables=61 tables_differing=0
- PASS session_steps arm=direct rep=7 steps=6 failing=0
- PASS writes_login_only arm=record rep=7 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=record rep=7 tables=61 tables_differing=0
- PASS session_steps arm=record rep=7 steps=6 failing=0
- PASS recording_complete arm=record rep=7 inbound=0 requested=6 pg_client_messages=292 pg_server_messages=2890 pg_connections=8 boundary_ended=1
- PASS writes_login_only arm=record_ctl rep=7 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=record_ctl rep=7 tables=61 tables_differing=0
- PASS session_steps arm=record_ctl rep=7 steps=6 failing=0
- PASS control_one_process arm=record_ctl rep=7 processes=1 watch_ran=1 watch_overflow=0
- PASS recording_complete arm=record_ctl rep=7 inbound=0 requested=6 pg_client_messages=291 pg_server_messages=2888 pg_connections=8 boundary_ended=1 ctl_log_bytes=5366 wall_reads=180 wall_replayed=0 wall_real=180 wall_exhausted=0 random_calls=14 random_replayed=0 random_real=592 random_exhausted=0 other_clock_reads=42095 random_dev_opens=0
- PASS recording_passed_on arm=record rep=7 steps=6 steps_direct=6 steps_differing=0
- PASS recording_passed_on arm=record_ctl rep=7 steps=6 steps_direct=6 steps_differing=0
- PASS writes_login_only arm=record rep=8 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=record rep=8 tables=61 tables_differing=0
- PASS session_steps arm=record rep=8 steps=6 failing=0
- PASS recording_complete arm=record rep=8 inbound=0 requested=6 pg_client_messages=291 pg_server_messages=2888 pg_connections=8 boundary_ended=1
- PASS writes_login_only arm=record_ctl rep=8 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=record_ctl rep=8 tables=61 tables_differing=0
- PASS session_steps arm=record_ctl rep=8 steps=6 failing=0
- PASS control_one_process arm=record_ctl rep=8 processes=1 watch_ran=1 watch_overflow=0
- PASS recording_complete arm=record_ctl rep=8 inbound=0 requested=6 pg_client_messages=292 pg_server_messages=2890 pg_connections=8 boundary_ended=1 ctl_log_bytes=5366 wall_reads=180 wall_replayed=0 wall_real=180 wall_exhausted=0 random_calls=14 random_replayed=0 random_real=592 random_exhausted=0 other_clock_reads=46789 random_dev_opens=0
- PASS writes_login_only arm=direct rep=8 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=direct rep=8 tables=61 tables_differing=0
- PASS session_steps arm=direct rep=8 steps=6 failing=0
- PASS recording_passed_on arm=record rep=8 steps=6 steps_direct=6 steps_differing=0
- PASS recording_passed_on arm=record_ctl rep=8 steps=6 steps_direct=6 steps_differing=0
- PASS writes_login_only arm=record_ctl rep=9 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=record_ctl rep=9 tables=61 tables_differing=0
- PASS session_steps arm=record_ctl rep=9 steps=6 failing=0
- PASS control_one_process arm=record_ctl rep=9 processes=1 watch_ran=1 watch_overflow=0
- PASS recording_complete arm=record_ctl rep=9 inbound=0 requested=6 pg_client_messages=290 pg_server_messages=2886 pg_connections=8 boundary_ended=1 ctl_log_bytes=5316 wall_reads=178 wall_replayed=0 wall_real=178 wall_exhausted=0 random_calls=14 random_replayed=0 random_real=592 random_exhausted=0 other_clock_reads=40751 random_dev_opens=0
- PASS writes_login_only arm=direct rep=9 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=direct rep=9 tables=61 tables_differing=0
- PASS session_steps arm=direct rep=9 steps=6 failing=0
- PASS writes_login_only arm=record rep=9 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=record rep=9 tables=61 tables_differing=0
- PASS session_steps arm=record rep=9 steps=6 failing=0
- PASS recording_complete arm=record rep=9 inbound=0 requested=6 pg_client_messages=291 pg_server_messages=2888 pg_connections=8 boundary_ended=1
- PASS recording_passed_on arm=record rep=9 steps=6 steps_direct=6 steps_differing=0
- PASS recording_passed_on arm=record_ctl rep=9 steps=6 steps_direct=6 steps_differing=0
- PASS writes_login_only arm=direct rep=10 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=direct rep=10 tables=61 tables_differing=0
- PASS session_steps arm=direct rep=10 steps=6 failing=0
- PASS writes_login_only arm=record rep=10 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=record rep=10 tables=61 tables_differing=0
- PASS session_steps arm=record rep=10 steps=6 failing=0
- PASS recording_complete arm=record rep=10 inbound=0 requested=6 pg_client_messages=292 pg_server_messages=2890 pg_connections=8 boundary_ended=1
- PASS writes_login_only arm=record_ctl rep=10 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=record_ctl rep=10 tables=61 tables_differing=0
- PASS session_steps arm=record_ctl rep=10 steps=6 failing=0
- PASS control_one_process arm=record_ctl rep=10 processes=1 watch_ran=1 watch_overflow=0
- PASS recording_complete arm=record_ctl rep=10 inbound=0 requested=6 pg_client_messages=292 pg_server_messages=2890 pg_connections=8 boundary_ended=1 ctl_log_bytes=5364 wall_reads=180 wall_replayed=0 wall_real=180 wall_exhausted=0 random_calls=14 random_replayed=0 random_real=592 random_exhausted=0 other_clock_reads=49489 random_dev_opens=0
- PASS recording_passed_on arm=record rep=10 steps=6 steps_direct=6 steps_differing=0
- PASS recording_passed_on arm=record_ctl rep=10 steps=6 steps_direct=6 steps_differing=0
- PASS writes_login_only arm=fresh rec=1 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=fresh rec=1 tables=61 tables_differing=0
- PASS writes_login_only arm=fresh_ctl rec=1 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=fresh_ctl rec=1 tables=61 tables_differing=0
- PASS replay_served arm=fresh_ctl rec=1 steps=6 served_steps=6
- PASS control_one_process arm=fresh_ctl rec=1 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=fresh_ctl rec=1 wall_replayed=181 wall_real=0 wall_exhausted=0 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS writes_login_only arm=canary_clock rec=1 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=canary_clock rec=1 tables=61 tables_differing=0
- PASS replay_served arm=canary_clock rec=1 steps=6 served_steps=6
- PASS control_one_process arm=canary_clock rec=1 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=canary_clock rec=1 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS canaries_live arm=canary_clock rec=1 wall_real=178
- PASS writes_login_only arm=canary_random rec=1 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=canary_random rec=1 tables=61 tables_differing=0
- PASS replay_served arm=canary_random rec=1 steps=6 served_steps=6
- PASS control_one_process arm=canary_random rec=1 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=canary_random rec=1 wall_replayed=181 wall_real=0 wall_exhausted=0 random_dev_opens=0
- PASS canaries_live arm=canary_random rec=1 random_real=592
- PASS replay_no_database arm=no_db rec=1 connections=6 threads_left=0 pg_listening=0 postgres_running=0
- PASS replay_served arm=no_db_ctl rec=1 steps=6 served_steps=6
- PASS replay_no_database arm=no_db_ctl rec=1 connections=6 threads_left=0 pg_listening=0 postgres_running=0
- PASS control_one_process arm=no_db_ctl rec=1 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=no_db_ctl rec=1 wall_replayed=32 wall_real=0 wall_exhausted=0 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS clock_canary_noticed rec=1 units_clock_real=8 units_full_control=2
- PASS writes_login_only arm=fresh rec=2 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=fresh rec=2 tables=61 tables_differing=0
- PASS writes_login_only arm=fresh_ctl rec=2 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=fresh_ctl rec=2 tables=61 tables_differing=0
- PASS replay_served arm=fresh_ctl rec=2 steps=6 served_steps=6
- PASS control_one_process arm=fresh_ctl rec=2 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=fresh_ctl rec=2 wall_replayed=181 wall_real=0 wall_exhausted=0 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS writes_login_only arm=canary_clock rec=2 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=canary_clock rec=2 tables=61 tables_differing=0
- PASS replay_served arm=canary_clock rec=2 steps=6 served_steps=6
- PASS control_one_process arm=canary_clock rec=2 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=canary_clock rec=2 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS canaries_live arm=canary_clock rec=2 wall_real=179
- PASS writes_login_only arm=canary_random rec=2 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=canary_random rec=2 tables=61 tables_differing=0
- PASS replay_served arm=canary_random rec=2 steps=6 served_steps=6
- PASS control_one_process arm=canary_random rec=2 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=canary_random rec=2 wall_replayed=181 wall_real=0 wall_exhausted=0 random_dev_opens=0
- PASS canaries_live arm=canary_random rec=2 random_real=592
- PASS replay_no_database arm=no_db rec=2 connections=6 threads_left=0 pg_listening=0 postgres_running=0
- PASS replay_served arm=no_db_ctl rec=2 steps=6 served_steps=6
- PASS replay_no_database arm=no_db_ctl rec=2 connections=6 threads_left=0 pg_listening=0 postgres_running=0
- PASS control_one_process arm=no_db_ctl rec=2 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=no_db_ctl rec=2 wall_replayed=31 wall_real=0 wall_exhausted=0 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS clock_canary_noticed rec=2 units_clock_real=8 units_full_control=2
- PASS writes_login_only arm=fresh rec=3 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=fresh rec=3 tables=61 tables_differing=0
- PASS writes_login_only arm=fresh_ctl rec=3 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=fresh_ctl rec=3 tables=61 tables_differing=0
- PASS replay_served arm=fresh_ctl rec=3 steps=6 served_steps=6
- PASS control_one_process arm=fresh_ctl rec=3 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=fresh_ctl rec=3 wall_replayed=179 wall_real=0 wall_exhausted=0 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS writes_login_only arm=canary_clock rec=3 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=canary_clock rec=3 tables=61 tables_differing=0
- PASS replay_served arm=canary_clock rec=3 steps=6 served_steps=6
- PASS control_one_process arm=canary_clock rec=3 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=canary_clock rec=3 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS canaries_live arm=canary_clock rec=3 wall_real=180
- PASS writes_login_only arm=canary_random rec=3 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=canary_random rec=3 tables=61 tables_differing=0
- PASS replay_served arm=canary_random rec=3 steps=6 served_steps=6
- PASS control_one_process arm=canary_random rec=3 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=canary_random rec=3 wall_replayed=179 wall_real=0 wall_exhausted=0 random_dev_opens=0
- PASS canaries_live arm=canary_random rec=3 random_real=592
- PASS replay_no_database arm=no_db rec=3 connections=6 threads_left=0 pg_listening=0 postgres_running=0
- PASS replay_served arm=no_db_ctl rec=3 steps=6 served_steps=6
- PASS replay_no_database arm=no_db_ctl rec=3 connections=6 threads_left=0 pg_listening=0 postgres_running=0
- PASS control_one_process arm=no_db_ctl rec=3 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=no_db_ctl rec=3 wall_replayed=31 wall_real=0 wall_exhausted=0 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS clock_canary_noticed rec=3 units_clock_real=8 units_full_control=2
- PASS writes_login_only arm=fresh rec=4 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=fresh rec=4 tables=61 tables_differing=0
- PASS writes_login_only arm=fresh_ctl rec=4 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=fresh_ctl rec=4 tables=61 tables_differing=0
- PASS replay_served arm=fresh_ctl rec=4 steps=6 served_steps=6
- PASS control_one_process arm=fresh_ctl rec=4 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=fresh_ctl rec=4 wall_replayed=180 wall_real=0 wall_exhausted=0 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS writes_login_only arm=canary_clock rec=4 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=canary_clock rec=4 tables=61 tables_differing=0
- PASS replay_served arm=canary_clock rec=4 steps=6 served_steps=6
- PASS control_one_process arm=canary_clock rec=4 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=canary_clock rec=4 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS canaries_live arm=canary_clock rec=4 wall_real=178
- PASS writes_login_only arm=canary_random rec=4 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=canary_random rec=4 tables=61 tables_differing=0
- PASS replay_served arm=canary_random rec=4 steps=6 served_steps=6
- PASS control_one_process arm=canary_random rec=4 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=canary_random rec=4 wall_replayed=180 wall_real=0 wall_exhausted=0 random_dev_opens=0
- PASS canaries_live arm=canary_random rec=4 random_real=592
- PASS replay_no_database arm=no_db rec=4 connections=6 threads_left=0 pg_listening=0 postgres_running=0
- PASS replay_served arm=no_db_ctl rec=4 steps=6 served_steps=6
- PASS replay_no_database arm=no_db_ctl rec=4 connections=6 threads_left=0 pg_listening=0 postgres_running=0
- PASS control_one_process arm=no_db_ctl rec=4 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=no_db_ctl rec=4 wall_replayed=31 wall_real=0 wall_exhausted=0 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS clock_canary_noticed rec=4 units_clock_real=8 units_full_control=2
- PASS writes_login_only arm=fresh rec=5 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=fresh rec=5 tables=61 tables_differing=0
- PASS writes_login_only arm=fresh_ctl rec=5 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=fresh_ctl rec=5 tables=61 tables_differing=0
- PASS replay_served arm=fresh_ctl rec=5 steps=6 served_steps=6
- PASS control_one_process arm=fresh_ctl rec=5 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=fresh_ctl rec=5 wall_replayed=179 wall_real=0 wall_exhausted=0 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS writes_login_only arm=canary_clock rec=5 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=canary_clock rec=5 tables=61 tables_differing=0
- PASS replay_served arm=canary_clock rec=5 steps=6 served_steps=6
- PASS control_one_process arm=canary_clock rec=5 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=canary_clock rec=5 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS canaries_live arm=canary_clock rec=5 wall_real=180
- PASS writes_login_only arm=canary_random rec=5 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=canary_random rec=5 tables=61 tables_differing=0
- PASS replay_served arm=canary_random rec=5 steps=6 served_steps=6
- PASS control_one_process arm=canary_random rec=5 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=canary_random rec=5 wall_replayed=179 wall_real=0 wall_exhausted=0 random_dev_opens=0
- PASS canaries_live arm=canary_random rec=5 random_real=592
- PASS replay_no_database arm=no_db rec=5 connections=6 threads_left=0 pg_listening=0 postgres_running=0
- PASS replay_served arm=no_db_ctl rec=5 steps=6 served_steps=6
- PASS replay_no_database arm=no_db_ctl rec=5 connections=6 threads_left=0 pg_listening=0 postgres_running=0
- PASS control_one_process arm=no_db_ctl rec=5 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=no_db_ctl rec=5 wall_replayed=31 wall_real=0 wall_exhausted=0 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS clock_canary_noticed rec=5 units_clock_real=8 units_full_control=2
- PASS writes_login_only arm=fresh rec=6 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=fresh rec=6 tables=61 tables_differing=0
- PASS writes_login_only arm=fresh_ctl rec=6 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=fresh_ctl rec=6 tables=61 tables_differing=0
- PASS replay_served arm=fresh_ctl rec=6 steps=6 served_steps=6
- PASS control_one_process arm=fresh_ctl rec=6 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=fresh_ctl rec=6 wall_replayed=179 wall_real=0 wall_exhausted=0 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS writes_login_only arm=canary_clock rec=6 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=canary_clock rec=6 tables=61 tables_differing=0
- PASS replay_served arm=canary_clock rec=6 steps=6 served_steps=6
- PASS control_one_process arm=canary_clock rec=6 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=canary_clock rec=6 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS canaries_live arm=canary_clock rec=6 wall_real=179
- PASS writes_login_only arm=canary_random rec=6 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=canary_random rec=6 tables=61 tables_differing=0
- PASS replay_served arm=canary_random rec=6 steps=6 served_steps=6
- PASS control_one_process arm=canary_random rec=6 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=canary_random rec=6 wall_replayed=179 wall_real=0 wall_exhausted=0 random_dev_opens=0
- PASS canaries_live arm=canary_random rec=6 random_real=592
- PASS replay_no_database arm=no_db rec=6 connections=6 threads_left=0 pg_listening=0 postgres_running=0
- PASS replay_served arm=no_db_ctl rec=6 steps=6 served_steps=6
- PASS replay_no_database arm=no_db_ctl rec=6 connections=6 threads_left=0 pg_listening=0 postgres_running=0
- PASS control_one_process arm=no_db_ctl rec=6 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=no_db_ctl rec=6 wall_replayed=31 wall_real=0 wall_exhausted=0 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS clock_canary_noticed rec=6 units_clock_real=8 units_full_control=2
- PASS writes_login_only arm=fresh rec=7 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=fresh rec=7 tables=61 tables_differing=0
- PASS writes_login_only arm=fresh_ctl rec=7 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=fresh_ctl rec=7 tables=61 tables_differing=0
- PASS replay_served arm=fresh_ctl rec=7 steps=6 served_steps=6
- PASS control_one_process arm=fresh_ctl rec=7 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=fresh_ctl rec=7 wall_replayed=180 wall_real=0 wall_exhausted=0 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS writes_login_only arm=canary_clock rec=7 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=canary_clock rec=7 tables=61 tables_differing=0
- PASS replay_served arm=canary_clock rec=7 steps=6 served_steps=6
- PASS control_one_process arm=canary_clock rec=7 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=canary_clock rec=7 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS canaries_live arm=canary_clock rec=7 wall_real=180
- PASS writes_login_only arm=canary_random rec=7 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=canary_random rec=7 tables=61 tables_differing=0
- PASS replay_served arm=canary_random rec=7 steps=6 served_steps=6
- PASS control_one_process arm=canary_random rec=7 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=canary_random rec=7 wall_replayed=180 wall_real=0 wall_exhausted=0 random_dev_opens=0
- PASS canaries_live arm=canary_random rec=7 random_real=592
- PASS replay_no_database arm=no_db rec=7 connections=6 threads_left=0 pg_listening=0 postgres_running=0
- PASS replay_served arm=no_db_ctl rec=7 steps=6 served_steps=6
- PASS replay_no_database arm=no_db_ctl rec=7 connections=6 threads_left=0 pg_listening=0 postgres_running=0
- PASS control_one_process arm=no_db_ctl rec=7 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=no_db_ctl rec=7 wall_replayed=31 wall_real=0 wall_exhausted=0 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS clock_canary_noticed rec=7 units_clock_real=8 units_full_control=2
- PASS writes_login_only arm=fresh rec=8 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=fresh rec=8 tables=61 tables_differing=0
- PASS writes_login_only arm=fresh_ctl rec=8 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=fresh_ctl rec=8 tables=61 tables_differing=0
- PASS replay_served arm=fresh_ctl rec=8 steps=6 served_steps=6
- PASS control_one_process arm=fresh_ctl rec=8 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=fresh_ctl rec=8 wall_replayed=180 wall_real=0 wall_exhausted=0 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS writes_login_only arm=canary_clock rec=8 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=canary_clock rec=8 tables=61 tables_differing=0
- PASS replay_served arm=canary_clock rec=8 steps=6 served_steps=6
- PASS control_one_process arm=canary_clock rec=8 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=canary_clock rec=8 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS canaries_live arm=canary_clock rec=8 wall_real=180
- PASS writes_login_only arm=canary_random rec=8 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=canary_random rec=8 tables=61 tables_differing=0
- PASS replay_served arm=canary_random rec=8 steps=6 served_steps=6
- PASS control_one_process arm=canary_random rec=8 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=canary_random rec=8 wall_replayed=180 wall_real=0 wall_exhausted=0 random_dev_opens=0
- PASS canaries_live arm=canary_random rec=8 random_real=592
- PASS replay_no_database arm=no_db rec=8 connections=6 threads_left=0 pg_listening=0 postgres_running=0
- PASS replay_served arm=no_db_ctl rec=8 steps=6 served_steps=6
- PASS replay_no_database arm=no_db_ctl rec=8 connections=6 threads_left=0 pg_listening=0 postgres_running=0
- PASS control_one_process arm=no_db_ctl rec=8 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=no_db_ctl rec=8 wall_replayed=31 wall_real=0 wall_exhausted=0 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS clock_canary_noticed rec=8 units_clock_real=8 units_full_control=2
- PASS writes_login_only arm=fresh rec=9 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=fresh rec=9 tables=61 tables_differing=0
- PASS writes_login_only arm=fresh_ctl rec=9 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=fresh_ctl rec=9 tables=61 tables_differing=0
- PASS replay_served arm=fresh_ctl rec=9 steps=6 served_steps=6
- PASS control_one_process arm=fresh_ctl rec=9 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=fresh_ctl rec=9 wall_replayed=178 wall_real=0 wall_exhausted=0 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS writes_login_only arm=canary_clock rec=9 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=canary_clock rec=9 tables=61 tables_differing=0
- PASS replay_served arm=canary_clock rec=9 steps=6 served_steps=6
- PASS control_one_process arm=canary_clock rec=9 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=canary_clock rec=9 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS canaries_live arm=canary_clock rec=9 wall_real=180
- PASS writes_login_only arm=canary_random rec=9 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=canary_random rec=9 tables=61 tables_differing=0
- PASS replay_served arm=canary_random rec=9 steps=6 served_steps=6
- PASS control_one_process arm=canary_random rec=9 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=canary_random rec=9 wall_replayed=178 wall_real=0 wall_exhausted=0 random_dev_opens=0
- PASS canaries_live arm=canary_random rec=9 random_real=592
- PASS replay_no_database arm=no_db rec=9 connections=6 threads_left=0 pg_listening=0 postgres_running=0
- PASS replay_served arm=no_db_ctl rec=9 steps=6 served_steps=6
- PASS replay_no_database arm=no_db_ctl rec=9 connections=6 threads_left=0 pg_listening=0 postgres_running=0
- PASS control_one_process arm=no_db_ctl rec=9 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=no_db_ctl rec=9 wall_replayed=31 wall_real=0 wall_exhausted=0 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS clock_canary_noticed rec=9 units_clock_real=8 units_full_control=2
- PASS writes_login_only arm=fresh rec=10 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=fresh rec=10 tables=61 tables_differing=0
- PASS writes_login_only arm=fresh_ctl rec=10 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=fresh_ctl rec=10 tables=61 tables_differing=0
- PASS replay_served arm=fresh_ctl rec=10 steps=6 served_steps=6
- PASS control_one_process arm=fresh_ctl rec=10 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=fresh_ctl rec=10 wall_replayed=180 wall_real=0 wall_exhausted=0 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS writes_login_only arm=canary_clock rec=10 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=canary_clock rec=10 tables=61 tables_differing=0
- PASS replay_served arm=canary_clock rec=10 steps=6 served_steps=6
- PASS control_one_process arm=canary_clock rec=10 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=canary_clock rec=10 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS canaries_live arm=canary_clock rec=10 wall_real=178
- PASS writes_login_only arm=canary_random rec=10 tables_written=2 tables_outside=0
- PASS state_matches_golden arm=canary_random rec=10 tables=61 tables_differing=0
- PASS replay_served arm=canary_random rec=10 steps=6 served_steps=6
- PASS control_one_process arm=canary_random rec=10 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=canary_random rec=10 wall_replayed=180 wall_real=0 wall_exhausted=0 random_dev_opens=0
- PASS canaries_live arm=canary_random rec=10 random_real=592
- PASS replay_no_database arm=no_db rec=10 connections=6 threads_left=0 pg_listening=0 postgres_running=0
- PASS replay_served arm=no_db_ctl rec=10 steps=6 served_steps=6
- PASS replay_no_database arm=no_db_ctl rec=10 connections=6 threads_left=0 pg_listening=0 postgres_running=0
- PASS control_one_process arm=no_db_ctl rec=10 processes=1 watch_ran=1 watch_overflow=0
- PASS replay_controlled arm=no_db_ctl rec=10 wall_replayed=31 wall_real=0 wall_exhausted=0 random_replayed=592 random_real=0 random_exhausted=0 random_dev_opens=0
- PASS clock_canary_noticed rec=10 units_clock_real=8 units_full_control=2
- PASS runs_complete planned=60 finished=60
- PASS forwarded_none forwarded=0 expected_forwarded=0
- PASS route_closed_end probes_blocked=14 probes_reached=0 probes_without_route=2 rule_set_closed=1
- PASS run_completed phase=8
