# Stage A (full run)

Medians with minimum to maximum and the number of repetitions. Steps are named by letter: A is the login, B onwards the steps of the session in the profile's order.

Checks: 233 of 233 pass.

## Build

The build needs the route out, so it ran once, in this run's install window, with the route open: a single sample. The count of destinations that window reached is in the route window file.

| | value |
|---|---|
| build time (s) | 15.9 (15.9 to 15.9, n=1) |
| built tree (MB) | 960.4 (960.4 to 960.4, n=1) |
| build output (MB) | 202.9 (202.9 to 202.9, n=1) |

## Restore

| | value |
|---|---|
| pg_restore time (s) | 6.4 (6.2 to 6.5, n=5) |
| database size (MB) | 1,202 (1,202 to 1,202, n=5) |
| data directory on disk (MB) | 2,300 (2,300 to 2,300, n=5) |

Objects in the restored database by type, counted as the dump's table of contents counts them: table 56, view 1, sequence 3, index 73, constraint 69, fk constraint 67, trigger 23, function 21; all indexes 142, all constraints 428, extensions 2.

Prepared copies compared, each with the first, over 5 restores: tables identical over all columns 60 of 61; with the date and time columns left out 61 of 61; the profile states that 1 differ over all columns; catalog counts identical 5 of 5.

## Prepare

The profile's changes that bring the restored database up to the source. Statements are the top-level statements the prepare hook ran in the application's database, its own bookkeeping included (pg_stat_statements, track top).

| | value |
|---|---|
| prepare time (s) | 0.2 (0.2 to 0.2, n=5) |
| statements | 85 (85 to 85, n=5) |
| database size after (MB) | 1,222 (1,222 to 1,222, n=5) |

Schema check, as restored: files 93, recorded 85, matching 81, differing 1, unrecorded 11, recorded without file 3, out of order 0.

Schema check, after prepare: files 93, recorded 96, matching 92, differing 1, unrecorded 0, recorded without file 3, out of order 0.

## Server start

| | ms |
|---|---|
| process start to first 200 on the ready path | 524 (517 to 531, n=5) |
| process start to the complete workspace page, cold, logged in | 1,108 (1,091 to 1,153, n=5) |
| of which between requests, outside the timed exchanges | 0.1 (0.1 to 0.1, n=5) |
| the same page again, warm | 28.4 (28.1 to 28.5, n=5) |

## Session steps

| step | cold ms | warm ms | bytes, cold | statements, cold / warm (median) | items |
|---|---|---|---|---|---|
| A | 107.5 (105.7 to 109.7, n=5) | 49.9 (49.7 to 50.3, n=5) | 253 (253 to 253, n=5) | 7 / 5 | none |
| B | 468.3 (465.6 to 519.6, n=5) | 28.4 (28.1 to 28.5, n=5) | 491,097 (491,097 to 491,097, n=5) | 16 / 5 | 50 |
| C | 192.8 (191.9 to 194.3, n=5) | 10.1 (10.1 to 10.8, n=5) | 292,189 (292,189 to 292,189, n=5) | 11 / 4 | 50 |
| D | 227.4 (226.5 to 231.1, n=5) | 5.5 (5.3 to 5.8, n=5) | 25,055 (25,055 to 25,055, n=5) | 11 / 5 | 5 |
| E | 174.4 (173.8 to 179.2, n=5) | 6.2 (6.1 to 6.4, n=5) | 4,479 (4,479 to 4,479, n=5) | 15 / 4 | 3 |
| F | 140.8 (139.2 to 143.3, n=5) | 4.1 (4.1 to 4.4, n=5) | 140,424 (140,424 to 140,424, n=5) | 11 / 4 | 487 |

## Server after two sessions, cold then warm

| | value |
|---|---|
| resident memory of the server's processes after two sessions (MiB, RSS) | 254.8 (253.8 to 259.1, n=5) |
| proportional memory after two sessions (MiB, PSS) | 252.3 (251.2 to 256.6, n=5) |
| database connections held after two sessions | 8 (8 to 8, n=5) |
| database connections held after 120 s idle | 0 (0 to 0, n=5) |
| rows written per run (two sessions) | 4 (4 to 4, n=5) |
| files the server wrote under its directory per run | 5 (5 to 5, n=5) |

## Control: the session on the database as restored, before prepare

Visitor seeded: yes; server ready: yes.

| step | status | items | expected status | expected items |
|---|---|---|---|---|
| A | 200 | none | 200 | none |
| B | 200 | 0 | 200 | 50 |
| C | 500 | 0 | 200 | 50 |
| D | 0 | 0 | 200 | 5 |
| E | 503 | 0 | 200 | 3 |
| F | 503 | 0 | 200 | 487 |

A status of 0: the step was not requested, because an earlier step did not yield the value its path needs.

## Two runs of the HTTP session over the same state, no control

Per step over all pairs. A body difference is named only when the profile declares the varying part; the rest is counted as unexplained segments.

| step | bodies identical | status differs | listed headers differ | other headers differ | declared parts | declared parts differing | unexplained segments |
|---|---|---|---|---|---|---|---|
| A | 0 of 20 | 0 | 40 | 0 | 1 | 20 | 0 |
| B | 20 of 20 | 0 | 20 | 0 | 0 | 0 | 0 |
| C | 20 of 20 | 0 | 20 | 0 | 0 | 0 | 0 |
| D | 20 of 20 | 0 | 20 | 0 | 0 | 0 | 0 |
| E | 20 of 20 | 0 | 20 | 0 | 0 | 0 | 0 |
| F | 20 of 20 | 0 | 20 | 0 | 0 | 0 | 0 |

Listed headers that differ, by name, over all pairs: date 120, set-cookie 20.

## Database state

Every run's end state is compared with the reference state (61 tables), except the tables the profile lists as written by logging in; see the checks.

## Browser form of the session

| step | status | ms | bytes | items |
|---|---|---|---|---|
| A | 200 | 1,169 (1,158 to 1,182, n=5) | none | none |
| B | 200 | 977 (976 to 1,000, n=5) | 491,097 (491,097 to 491,097, n=5) | 50 (50 to 50, n=5) |
| C | 200 | 186 (183 to 198, n=5) | 292,189 (292,189 to 292,189, n=5) | 50 (50 to 50, n=5) |
| D | 200 | 227 (226 to 228, n=5) | 25,055 (25,055 to 25,055, n=5) | 5 (5 to 5, n=5) |
| E | 200 | 7 (7 to 7, n=5) | 4,479 (4,479 to 4,479, n=5) | 3 (3 to 3, n=5) |
| F | 200 | 8 (8 to 8, n=5) | 140,424 (140,424 to 140,424, n=5) | 487 (487 to 487, n=5) |

## Sent toward the outside between the start check and the end check

Read after the start check and again before the end check's probes. The application's and the database's counts hold neither check's probes. The count for everything else can hold the local resolver's late retries of the start check's lookups.

| | count |
|---|---|
| packets from the application, dropped by the guest firewall | 0 |
| distinct destinations of those packets | 0 |
| lookups the application made to the local resolver, which are answered locally or fail there | 0 |
| packets from the database, dropped | 0 |
| packets from everything else in the machine (the browser and the resolver included), dropped | 1041 |
| packets forwarded through the machine toward the outside (stage B's containers included), dropped; expected none | 0 |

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
- PASS writes_login_only rep=1 run=timed tables_written=2 tables_outside=0
- PASS state_matches_golden rep=1 run=timed tables=61 tables_differing=0
- PASS session_steps rep=1 run=timed pass=cold steps=6 failing=0
- PASS session_steps rep=1 run=timed pass=warm steps=6 failing=0
- PASS writes_login_only rep=1 run=counting tables_written=2 tables_outside=0
- PASS state_matches_golden rep=1 run=counting tables=61 tables_differing=0
- PASS session_steps rep=1 run=counting pass=cold steps=6 failing=0
- PASS session_steps rep=1 run=counting pass=warm steps=6 failing=0
- PASS writes_login_only rep=2 run=timed tables_written=2 tables_outside=0
- PASS state_matches_golden rep=2 run=timed tables=61 tables_differing=0
- PASS session_steps rep=2 run=timed pass=cold steps=6 failing=0
- PASS session_steps rep=2 run=timed pass=warm steps=6 failing=0
- PASS writes_login_only rep=2 run=counting tables_written=2 tables_outside=0
- PASS state_matches_golden rep=2 run=counting tables=61 tables_differing=0
- PASS session_steps rep=2 run=counting pass=cold steps=6 failing=0
- PASS session_steps rep=2 run=counting pass=warm steps=6 failing=0
- PASS writes_login_only rep=3 run=timed tables_written=2 tables_outside=0
- PASS state_matches_golden rep=3 run=timed tables=61 tables_differing=0
- PASS session_steps rep=3 run=timed pass=cold steps=6 failing=0
- PASS session_steps rep=3 run=timed pass=warm steps=6 failing=0
- PASS writes_login_only rep=3 run=counting tables_written=2 tables_outside=0
- PASS state_matches_golden rep=3 run=counting tables=61 tables_differing=0
- PASS session_steps rep=3 run=counting pass=cold steps=6 failing=0
- PASS session_steps rep=3 run=counting pass=warm steps=6 failing=0
- PASS writes_login_only rep=4 run=timed tables_written=2 tables_outside=0
- PASS state_matches_golden rep=4 run=timed tables=61 tables_differing=0
- PASS session_steps rep=4 run=timed pass=cold steps=6 failing=0
- PASS session_steps rep=4 run=timed pass=warm steps=6 failing=0
- PASS writes_login_only rep=4 run=counting tables_written=2 tables_outside=0
- PASS state_matches_golden rep=4 run=counting tables=61 tables_differing=0
- PASS session_steps rep=4 run=counting pass=cold steps=6 failing=0
- PASS session_steps rep=4 run=counting pass=warm steps=6 failing=0
- PASS writes_login_only rep=5 run=timed tables_written=2 tables_outside=0
- PASS state_matches_golden rep=5 run=timed tables=61 tables_differing=0
- PASS session_steps rep=5 run=timed pass=cold steps=6 failing=0
- PASS session_steps rep=5 run=timed pass=warm steps=6 failing=0
- PASS writes_login_only rep=5 run=counting tables_written=2 tables_outside=0
- PASS state_matches_golden rep=5 run=counting tables=61 tables_differing=0
- PASS session_steps rep=5 run=counting pass=cold steps=6 failing=0
- PASS session_steps rep=5 run=counting pass=warm steps=6 failing=0
- PASS writes_login_only pair=1 side=x tables_written=2 tables_outside=0
- PASS state_matches_golden pair=1 side=x tables=61 tables_differing=0
- PASS session_steps pair=1 side=x steps=6 failing=0
- PASS writes_login_only pair=1 side=y tables_written=2 tables_outside=0
- PASS state_matches_golden pair=1 side=y tables=61 tables_differing=0
- PASS session_steps pair=1 side=y steps=6 failing=0
- PASS writes_login_only pair=2 side=x tables_written=2 tables_outside=0
- PASS state_matches_golden pair=2 side=x tables=61 tables_differing=0
- PASS session_steps pair=2 side=x steps=6 failing=0
- PASS writes_login_only pair=2 side=y tables_written=2 tables_outside=0
- PASS state_matches_golden pair=2 side=y tables=61 tables_differing=0
- PASS session_steps pair=2 side=y steps=6 failing=0
- PASS writes_login_only pair=3 side=x tables_written=2 tables_outside=0
- PASS state_matches_golden pair=3 side=x tables=61 tables_differing=0
- PASS session_steps pair=3 side=x steps=6 failing=0
- PASS writes_login_only pair=3 side=y tables_written=2 tables_outside=0
- PASS state_matches_golden pair=3 side=y tables=61 tables_differing=0
- PASS session_steps pair=3 side=y steps=6 failing=0
- PASS writes_login_only pair=4 side=x tables_written=2 tables_outside=0
- PASS state_matches_golden pair=4 side=x tables=61 tables_differing=0
- PASS session_steps pair=4 side=x steps=6 failing=0
- PASS writes_login_only pair=4 side=y tables_written=2 tables_outside=0
- PASS state_matches_golden pair=4 side=y tables=61 tables_differing=0
- PASS session_steps pair=4 side=y steps=6 failing=0
- PASS writes_login_only pair=5 side=x tables_written=2 tables_outside=0
- PASS state_matches_golden pair=5 side=x tables=61 tables_differing=0
- PASS session_steps pair=5 side=x steps=6 failing=0
- PASS writes_login_only pair=5 side=y tables_written=2 tables_outside=0
- PASS state_matches_golden pair=5 side=y tables=61 tables_differing=0
- PASS session_steps pair=5 side=y steps=6 failing=0
- PASS writes_login_only pair=6 side=x tables_written=2 tables_outside=0
- PASS state_matches_golden pair=6 side=x tables=61 tables_differing=0
- PASS session_steps pair=6 side=x steps=6 failing=0
- PASS writes_login_only pair=6 side=y tables_written=2 tables_outside=0
- PASS state_matches_golden pair=6 side=y tables=61 tables_differing=0
- PASS session_steps pair=6 side=y steps=6 failing=0
- PASS writes_login_only pair=7 side=x tables_written=2 tables_outside=0
- PASS state_matches_golden pair=7 side=x tables=61 tables_differing=0
- PASS session_steps pair=7 side=x steps=6 failing=0
- PASS writes_login_only pair=7 side=y tables_written=2 tables_outside=0
- PASS state_matches_golden pair=7 side=y tables=61 tables_differing=0
- PASS session_steps pair=7 side=y steps=6 failing=0
- PASS writes_login_only pair=8 side=x tables_written=2 tables_outside=0
- PASS state_matches_golden pair=8 side=x tables=61 tables_differing=0
- PASS session_steps pair=8 side=x steps=6 failing=0
- PASS writes_login_only pair=8 side=y tables_written=2 tables_outside=0
- PASS state_matches_golden pair=8 side=y tables=61 tables_differing=0
- PASS session_steps pair=8 side=y steps=6 failing=0
- PASS writes_login_only pair=9 side=x tables_written=2 tables_outside=0
- PASS state_matches_golden pair=9 side=x tables=61 tables_differing=0
- PASS session_steps pair=9 side=x steps=6 failing=0
- PASS writes_login_only pair=9 side=y tables_written=2 tables_outside=0
- PASS state_matches_golden pair=9 side=y tables=61 tables_differing=0
- PASS session_steps pair=9 side=y steps=6 failing=0
- PASS writes_login_only pair=10 side=x tables_written=2 tables_outside=0
- PASS state_matches_golden pair=10 side=x tables=61 tables_differing=0
- PASS session_steps pair=10 side=x steps=6 failing=0
- PASS writes_login_only pair=10 side=y tables_written=2 tables_outside=0
- PASS state_matches_golden pair=10 side=y tables=61 tables_differing=0
- PASS session_steps pair=10 side=y steps=6 failing=0
- PASS writes_login_only pair=11 side=x tables_written=2 tables_outside=0
- PASS state_matches_golden pair=11 side=x tables=61 tables_differing=0
- PASS session_steps pair=11 side=x steps=6 failing=0
- PASS writes_login_only pair=11 side=y tables_written=2 tables_outside=0
- PASS state_matches_golden pair=11 side=y tables=61 tables_differing=0
- PASS session_steps pair=11 side=y steps=6 failing=0
- PASS writes_login_only pair=12 side=x tables_written=2 tables_outside=0
- PASS state_matches_golden pair=12 side=x tables=61 tables_differing=0
- PASS session_steps pair=12 side=x steps=6 failing=0
- PASS writes_login_only pair=12 side=y tables_written=2 tables_outside=0
- PASS state_matches_golden pair=12 side=y tables=61 tables_differing=0
- PASS session_steps pair=12 side=y steps=6 failing=0
- PASS writes_login_only pair=13 side=x tables_written=2 tables_outside=0
- PASS state_matches_golden pair=13 side=x tables=61 tables_differing=0
- PASS session_steps pair=13 side=x steps=6 failing=0
- PASS writes_login_only pair=13 side=y tables_written=2 tables_outside=0
- PASS state_matches_golden pair=13 side=y tables=61 tables_differing=0
- PASS session_steps pair=13 side=y steps=6 failing=0
- PASS writes_login_only pair=14 side=x tables_written=2 tables_outside=0
- PASS state_matches_golden pair=14 side=x tables=61 tables_differing=0
- PASS session_steps pair=14 side=x steps=6 failing=0
- PASS writes_login_only pair=14 side=y tables_written=2 tables_outside=0
- PASS state_matches_golden pair=14 side=y tables=61 tables_differing=0
- PASS session_steps pair=14 side=y steps=6 failing=0
- PASS writes_login_only pair=15 side=x tables_written=2 tables_outside=0
- PASS state_matches_golden pair=15 side=x tables=61 tables_differing=0
- PASS session_steps pair=15 side=x steps=6 failing=0
- PASS writes_login_only pair=15 side=y tables_written=2 tables_outside=0
- PASS state_matches_golden pair=15 side=y tables=61 tables_differing=0
- PASS session_steps pair=15 side=y steps=6 failing=0
- PASS writes_login_only pair=16 side=x tables_written=2 tables_outside=0
- PASS state_matches_golden pair=16 side=x tables=61 tables_differing=0
- PASS session_steps pair=16 side=x steps=6 failing=0
- PASS writes_login_only pair=16 side=y tables_written=2 tables_outside=0
- PASS state_matches_golden pair=16 side=y tables=61 tables_differing=0
- PASS session_steps pair=16 side=y steps=6 failing=0
- PASS writes_login_only pair=17 side=x tables_written=2 tables_outside=0
- PASS state_matches_golden pair=17 side=x tables=61 tables_differing=0
- PASS session_steps pair=17 side=x steps=6 failing=0
- PASS writes_login_only pair=17 side=y tables_written=2 tables_outside=0
- PASS state_matches_golden pair=17 side=y tables=61 tables_differing=0
- PASS session_steps pair=17 side=y steps=6 failing=0
- PASS writes_login_only pair=18 side=x tables_written=2 tables_outside=0
- PASS state_matches_golden pair=18 side=x tables=61 tables_differing=0
- PASS session_steps pair=18 side=x steps=6 failing=0
- PASS writes_login_only pair=18 side=y tables_written=2 tables_outside=0
- PASS state_matches_golden pair=18 side=y tables=61 tables_differing=0
- PASS session_steps pair=18 side=y steps=6 failing=0
- PASS writes_login_only pair=19 side=x tables_written=2 tables_outside=0
- PASS state_matches_golden pair=19 side=x tables=61 tables_differing=0
- PASS session_steps pair=19 side=x steps=6 failing=0
- PASS writes_login_only pair=19 side=y tables_written=2 tables_outside=0
- PASS state_matches_golden pair=19 side=y tables=61 tables_differing=0
- PASS session_steps pair=19 side=y steps=6 failing=0
- PASS writes_login_only pair=20 side=x tables_written=2 tables_outside=0
- PASS state_matches_golden pair=20 side=x tables=61 tables_differing=0
- PASS session_steps pair=20 side=x steps=6 failing=0
- PASS writes_login_only pair=20 side=y tables_written=2 tables_outside=0
- PASS state_matches_golden pair=20 side=y tables=61 tables_differing=0
- PASS session_steps pair=20 side=y steps=6 failing=0
- PASS writes_login_only browser=1 tables_written=2 tables_outside=0
- PASS state_matches_golden browser=1 tables=61 tables_differing=0
- PASS browser_steps browser=1 exit=0 steps=6 failing=0
- PASS browser_not_redirected browser=1 redirected=0
- PASS writes_login_only browser=2 tables_written=2 tables_outside=0
- PASS state_matches_golden browser=2 tables=61 tables_differing=0
- PASS browser_steps browser=2 exit=0 steps=6 failing=0
- PASS browser_not_redirected browser=2 redirected=0
- PASS writes_login_only browser=3 tables_written=2 tables_outside=0
- PASS state_matches_golden browser=3 tables=61 tables_differing=0
- PASS browser_steps browser=3 exit=0 steps=6 failing=0
- PASS browser_not_redirected browser=3 redirected=0
- PASS writes_login_only browser=4 tables_written=2 tables_outside=0
- PASS state_matches_golden browser=4 tables=61 tables_differing=0
- PASS browser_steps browser=4 exit=0 steps=6 failing=0
- PASS browser_not_redirected browser=4 redirected=0
- PASS writes_login_only browser=5 tables_written=2 tables_outside=0
- PASS state_matches_golden browser=5 tables=61 tables_differing=0
- PASS browser_steps browser=5 exit=0 steps=6 failing=0
- PASS browser_not_redirected browser=5 redirected=0
- PASS forwarded_none forwarded=0 expected_forwarded=0
- PASS route_closed_end probes_blocked=14 probes_reached=0 probes_without_route=2 rule_set_closed=1
- PASS run_completed phase=9
