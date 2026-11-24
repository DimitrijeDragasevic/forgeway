# Results

Timing: requests per second and 99th-percentile latency in ms, median (min-max) over the repetitions; each run sends 300 untimed warm-up requests, then 2000 timed ones. Identical: replays whose 1,000 response bodies and database content are byte-identical to the recording; replay i replays recording i mod the number of recordings.

| build | method | clients | rps | p99 ms | record rps | record p99 ms | replay rps | replay p99 ms | identical | identical if service-generated fields were masked |
|---|---|---|---|---|---|---|---|---|---|---|
| py | baseline | 1 | 1947 (1410-2078) | 1.09 (0.86-1.82) | - | - | - | - | 0/4 | n/a |
| py | baseline | 16 | 3406 (3151-3917) | 10.80 (8.77-11.34) | - | - | - | - | 0/4 | n/a |
| py | runsc | 1 | 1156 (981-1249) | 1.81 (1.33-2.10) | - | - | - | - | n/a | n/a |
| py | runsc | 16 | 1597 (1523-1687) | 19.16 (18.15-21.96) | - | - | - | - | n/a | n/a |
| py | boundary | 1 | - | - | 1179 (1090-1280) | 1.57 (1.39-2.22) | 1473 (1305-1589) | 1.90 (1.04-1.96) | 0/100 | 100/100 |
| py | boundary | 16 | - | - | 3154 (2634-3204) | 12.08 (10.89-14.28) | 3375 (2741-3672) | 10.66 (9.83-14.30) | 0/100 | 0/100 |
| py | control | 1 | - | - | 1165 (1138-1256) | 1.40 (1.37-1.90) | 1459 (1398-1480) | 1.26 (1.14-2.04) | 100/100 | 100/100 |
| py | control | 16 | - | - | 3421 (2595-3568) | 10.20 (9.23-14.05) | 3175 (2518-3684) | 10.71 (10.00-14.08) | 0/100 | 0/100 |
| py | control-serial | 16 | - | - | 1296 (1085-1361) | 19.06 (18.46-23.58) | 1506 (1194-1532) | 1.43 (1.07-1.91) | 100/100 | 100/100 |
| go | baseline | 1 | 2459 (2059-2792) | 1.66 (0.62-2.09) | - | - | - | - | 0/4 | n/a |
| go | baseline | 16 | 11951 (8664-13643) | 4.83 (3.62-7.10) | - | - | - | - | 0/4 | n/a |
| go | runsc | 1 | 1636 (1525-1688) | 1.60 (1.13-2.55) | - | - | - | - | n/a | n/a |
| go | runsc | 16 | 6326 (5588-6379) | 6.51 (6.41-7.35) | - | - | - | - | n/a | n/a |
| go | boundary | 1 | - | - | 1556 (1357-1600) | 1.73 (1.60-2.42) | 1860 (1654-2027) | 1.81 (0.91-2.11) | 0/100 | 100/100 |
| go | boundary | 16 | - | - | 8398 (7232-9887) | 5.10 (3.53-5.77) | 10348 (9204-12306) | 4.52 (3.16-4.92) | 0/100 | 0/100 |
| go | control | 1 | - | - | 1097 (901-1189) | 1.61 (1.44-3.75) | 1407 (1263-1497) | 1.63 (1.15-1.78) | 0/100 | 100/100 |
| go | control | 16 | - | - | 5991 (5105-6232) | 7.53 (6.50-9.24) | 6118 (5111-6486) | 7.01 (6.16-8.13) | 0/100 | 0/100 |
| go | control-serial | 16 | - | - | 1125 (1039-1224) | 20.74 (20.09-22.54) | 1356 (1047-1382) | 1.79 (1.40-2.81) | 0/100 | 100/100 |

## Sources of difference per replay cell

Each entry: field:kind - replays in which it occurred / requests affected over all replays. 'reordered' = the replayed value occurs in the recording but went to another request; 'new' = the value does not occur in the recording at all.

### go-boundary-c1 (replayed with 1 client(s), order idx): identical 0/100

- created_at:new: 100 replays, 71200 requests
- database content: 100 replays, 100 requests
- order_id:new: 100 replays, 71200 requests
- recent.created_at: 100 replays, 19800 requests
- recent.order_id: 100 replays, 19800 requests
- recent.warehouse: 100 replays, 19759 requests
- warehouse:changed: 100 replays, 57019 requests
- recordings replayed (recording: replays, identical): 0: 20, 0, 1: 20, 0, 2: 20, 0, 3: 20, 0, 4: 20, 0
- creates whose warehouse equals the recorded one, per replay: 142 (118-163)
- downstream requests matched: {'fallback': 71200}
- replays whose database query traffic (all client messages but Terminate) matched the recording message for message, both ways: 0/100
- replays whose connection teardown (Terminate messages) matched: 100/100; Terminate messages per recording {0: 100}, per replay {0: 100} (count: replays)
- database client message types that differed (type: replays): {'startup': 100, 'B': 100}
- database server message types that differed (type: replays): {'K': 100, 'D': 100}

### go-boundary-c16 (replayed with 16 client(s), order idx): identical 0/100

- created_at:new: 100 replays, 71200 requests
- database content: 100 replays, 100 requests
- order_id:new: 100 replays, 71200 requests
- quote_id:reordered: 100 replays, 58494 requests
- quoted_at:reordered: 100 replays, 58413 requests
- recent.created_at: 100 replays, 19340 requests
- recent.customer: 100 replays, 19334 requests
- recent.item: 100 replays, 19332 requests
- recent.length: 100 replays, 382 requests
- recent.order_id: 100 replays, 19340 requests
- recent.qty: 100 replays, 19285 requests
- recent.quote_id: 100 replays, 19333 requests
- recent.quoted_at: 100 replays, 19333 requests
- recent.seq: 100 replays, 17791 requests
- recent.total_cents: 100 replays, 19339 requests
- recent.unit_cents: 100 replays, 19333 requests
- recent.warehouse: 100 replays, 19315 requests
- seq:reordered: 100 replays, 63606 requests
- stats.max_seq: 100 replays, 7971 requests
- stats.orders: 100 replays, 8022 requests
- stats.total_cents: 100 replays, 8899 requests
- total_cents:new: 100 replays, 34915 requests
- total_cents:reordered: 100 replays, 23551 requests
- unit_cents:reordered: 100 replays, 58466 requests
- warehouse:changed: 100 replays, 56986 requests
- recordings replayed (recording: replays, identical): 0: 20, 0, 1: 20, 0, 2: 20, 0, 3: 20, 0, 4: 20, 0
- creates whose warehouse equals the recorded one, per replay: 142 (112-170)
- downstream requests matched: {'fallback': 71200}
- replays whose database query traffic (all client messages but Terminate) matched the recording message for message, both ways: 0/100
- replays whose connection teardown (Terminate messages) matched: 100/100; Terminate messages per recording {0: 100}, per replay {0: 100} (count: replays)
- database client message types that differed (type: replays): {'startup': 99, 'B': 100}
- database server message types that differed (type: replays): {'K': 100, 'D': 100, 'C': 99}

### go-control-c1 (replayed with 1 client(s), order idx): identical 0/100

- created_at:new: 100 replays, 4486 requests
- database content: 100 replays, 100 requests
- recent.created_at: 100 replays, 1552 requests
- recent.warehouse: 100 replays, 19754 requests
- warehouse:changed: 100 replays, 56869 requests
- recordings replayed (recording: replays, identical): 0: 20, 0, 1: 20, 0, 2: 20, 0, 3: 20, 0, 4: 20, 0
- creates whose warehouse equals the recorded one, per replay: 143 (111-169)
- downstream requests matched: {'exact': 71200}
- replays whose database query traffic (all client messages but Terminate) matched the recording message for message, both ways: 0/100
- replays whose connection teardown (Terminate messages) matched: 100/100; Terminate messages per recording {0: 100}, per replay {0: 100} (count: replays)
- database client message types that differed (type: replays): {'startup': 50, 'B': 100}
- database server message types that differed (type: replays): {'K': 100, 'D': 100}
- wall-clock reads, position by position against the recording: recorded 7510 (7510-7511), replayed 7512 (7510-7512), same call 7510 (7510-7511), same thread 1562 (900-1981), threads 5 (4-7); calls {'clock_gettime': 7512}
- random reads, position by position against the recording: recorded 712 (712-712), replayed 712 (712-712), same call 712 (712-712), same thread 144 (81-176), threads 5 (4-6); calls {'getrandom': 712}
- control counters (min-max per replay): wall reads replayed 7510-7511, wall reads real 0-0, wall exhausted 2, random bytes replayed 11392-11392, random bytes real 0, random exhausted 0, /dev/urandom opens 0, other clock reads (real, preload only) 0-0

### go-control-c16 (replayed with 16 client(s), order idx): identical 0/100

- created_at:new: 100 replays, 64188 requests
- created_at:reordered: 100 replays, 6312 requests
- database content: 100 replays, 100 requests
- order_id:reordered: 100 replays, 48809 requests
- quote_id:reordered: 100 replays, 45859 requests
- quoted_at:reordered: 100 replays, 45827 requests
- recent.created_at: 100 replays, 19340 requests
- recent.customer: 100 replays, 19331 requests
- recent.item: 100 replays, 19334 requests
- recent.length: 99 replays, 363 requests
- recent.order_id: 100 replays, 19338 requests
- recent.qty: 100 replays, 19293 requests
- recent.quote_id: 100 replays, 19334 requests
- recent.quoted_at: 100 replays, 19334 requests
- recent.seq: 100 replays, 17552 requests
- recent.total_cents: 100 replays, 19337 requests
- recent.unit_cents: 100 replays, 19332 requests
- recent.warehouse: 100 replays, 19309 requests
- seq:reordered: 100 replays, 64261 requests
- stats.max_seq: 100 replays, 7955 requests
- stats.orders: 100 replays, 7963 requests
- stats.total_cents: 100 replays, 8900 requests
- total_cents:new: 100 replays, 27172 requests
- total_cents:reordered: 100 replays, 18632 requests
- unit_cents:reordered: 100 replays, 45804 requests
- warehouse:changed: 100 replays, 56915 requests
- recordings replayed (recording: replays, identical): 0: 20, 0, 1: 20, 0, 2: 20, 0, 3: 20, 0, 4: 20, 0
- creates whose warehouse equals the recorded one, per replay: 144 (113-167)
- downstream requests matched: {'fallback': 52081, 'exact': 19119}
- replays whose database query traffic (all client messages but Terminate) matched the recording message for message, both ways: 0/100
- replays whose connection teardown (Terminate messages) matched: 100/100; Terminate messages per recording {0: 100}, per replay {0: 100} (count: replays)
- database client message types that differed (type: replays): {'B': 100, 'startup': 7}
- database server message types that differed (type: replays): {'K': 100, 'D': 100, 'C': 97}
- wall-clock reads, position by position against the recording: recorded 7525 (7521-7534), replayed 7502 (7478-7527), same call 7502 (7478-7527), same thread 1218 (961-1599), threads 6 (5-8); calls {'clock_gettime': 7495}
- random reads, position by position against the recording: recorded 712 (712-712), replayed 712 (712-712), same call 712 (712-712), same thread 108 (77-156), threads 6 (5-7); calls {'getrandom': 712}
- control counters (min-max per replay): wall reads replayed 7478-7527, wall reads real 0-0, wall exhausted 5, random bytes replayed 11392-11392, random bytes real 0, random exhausted 0, /dev/urandom opens 0, other clock reads (real, preload only) 0-0

### go-control-serial-c16 (replayed with 1 client(s), order arrival): identical 0/100

- created_at:new: 100 replays, 3632 requests
- database content: 100 replays, 100 requests
- recent.created_at: 100 replays, 1237 requests
- recent.warehouse: 100 replays, 19778 requests
- warehouse:changed: 100 replays, 57209 requests
- recordings replayed (recording: replays, identical): 0: 20, 0, 1: 20, 0, 2: 20, 0, 3: 20, 0, 4: 20, 0
- creates whose warehouse equals the recorded one, per replay: 139 (109-169)
- downstream requests matched: {'exact': 71200}
- replays whose database query traffic (all client messages but Terminate) matched the recording message for message, both ways: 0/100
- replays whose connection teardown (Terminate messages) matched: 100/100; Terminate messages per recording {0: 100}, per replay {0: 100} (count: replays)
- database client message types that differed (type: replays): {'startup': 46, 'B': 100}
- database server message types that differed (type: replays): {'K': 100, 'D': 100}
- wall-clock reads, position by position against the recording: recorded 7511 (7510-7511), replayed 7512 (7511-7512), same call 7511 (7510-7511), same thread 1561 (1005-1890), threads 5 (4-7); calls {'clock_gettime': 7511}
- random reads, position by position against the recording: recorded 712 (712-712), replayed 712 (712-712), same call 712 (712-712), same thread 142 (92-180), threads 5 (4-6); calls {'getrandom': 712}
- control counters (min-max per replay): wall reads replayed 7510-7511, wall reads real 0-0, wall exhausted 2, random bytes replayed 11392-11392, random bytes real 0, random exhausted 0, /dev/urandom opens 0, other clock reads (real, preload only) 0-0

### py-boundary-c1 (replayed with 1 client(s), order idx): identical 0/100

- created_at:new: 100 replays, 71200 requests
- database content: 100 replays, 100 requests
- order_id:new: 100 replays, 71200 requests
- recent.created_at: 100 replays, 19800 requests
- recent.order_id: 100 replays, 19800 requests
- recent.warehouse: 100 replays, 19764 requests
- warehouse:changed: 100 replays, 56995 requests
- recordings replayed (recording: replays, identical): 0: 20, 0, 1: 20, 0, 2: 20, 0, 3: 20, 0, 4: 20, 0
- creates whose warehouse equals the recorded one, per replay: 142 (121-163)
- downstream requests matched: {'fallback': 71200}
- replays whose database query traffic (all client messages but Terminate) matched the recording message for message, both ways: 0/100
- replays whose connection teardown (Terminate messages) matched: 2/100; Terminate messages per recording {0: 100}, per replay {16: 98, 0: 2} (count: replays)
- database client message types that differed (type: replays): {'Q': 100, 'X': 98}
- database server message types that differed (type: replays): {'K': 100, 'D': 100}

### py-boundary-c16 (replayed with 16 client(s), order idx): identical 0/100

- created_at:new: 100 replays, 71200 requests
- database content: 100 replays, 100 requests
- order_id:new: 100 replays, 71200 requests
- quote_id:reordered: 100 replays, 63551 requests
- quoted_at:reordered: 100 replays, 63542 requests
- recent.created_at: 100 replays, 19300 requests
- recent.customer: 100 replays, 19299 requests
- recent.item: 100 replays, 19300 requests
- recent.length: 97 replays, 493 requests
- recent.order_id: 100 replays, 19300 requests
- recent.qty: 100 replays, 19266 requests
- recent.quote_id: 100 replays, 19287 requests
- recent.quoted_at: 100 replays, 19287 requests
- recent.seq: 100 replays, 18261 requests
- recent.total_cents: 100 replays, 19300 requests
- recent.unit_cents: 100 replays, 19287 requests
- recent.warehouse: 100 replays, 19290 requests
- seq:reordered: 100 replays, 64950 requests
- stats.max_seq: 100 replays, 7674 requests
- stats.orders: 100 replays, 7602 requests
- stats.total_cents: 100 replays, 8896 requests
- total_cents:new: 100 replays, 37439 requests
- total_cents:reordered: 100 replays, 26070 requests
- unit_cents:reordered: 100 replays, 63509 requests
- warehouse:changed: 100 replays, 57099 requests
- recordings replayed (recording: replays, identical): 0: 20, 0, 1: 20, 0, 2: 20, 0, 3: 20, 0, 4: 20, 0
- creates whose warehouse equals the recorded one, per replay: 142 (114-165)
- downstream requests matched: {'fallback': 71200}
- replays whose database query traffic (all client messages but Terminate) matched the recording message for message, both ways: 0/100
- replays whose connection teardown (Terminate messages) matched: 4/100; Terminate messages per recording {0: 100}, per replay {16: 96, 0: 4} (count: replays)
- database client message types that differed (type: replays): {'Q': 100, 'X': 96}
- database server message types that differed (type: replays): {'K': 100, 'D': 100, 'C': 97}

### py-control-c1 (replayed with 1 client(s), order idx): identical 100/100

- recordings replayed (recording: replays, identical): 0: 20, 20, 1: 20, 20, 2: 20, 20, 3: 20, 20, 4: 20, 20
- creates whose warehouse equals the recorded one, per replay: 712 (712-712)
- downstream requests matched: {'exact': 71200}
- replays whose database query traffic (all client messages but Terminate) matched the recording message for message, both ways: 100/100
- replays whose connection teardown (Terminate messages) matched: 2/100; Terminate messages per recording {0: 100}, per replay {16: 98, 0: 2} (count: replays)
- database client message types that differed (type: replays): {'X': 98}
- database server message types that differed (type: replays): {'K': 100}
- wall-clock reads, position by position against the recording: recorded 1778 (1778-1778), replayed 1778 (1778-1778), same call 1778 (1778-1778), same thread 1778 (1778-1778), threads 2 (2-2); calls {'time': 66, 'clock_gettime': 1712}
- random reads, position by position against the recording: recorded 715 (715-715), replayed 715 (715-715), same call 715 (715-715), same thread 715 (715-715), threads 2 (2-2); calls {'syscall_getrandom': 1, 'getrandom': 714}
- control counters (min-max per replay): wall reads replayed 1778-1778, wall reads real 0-0, wall exhausted 0, random bytes replayed 13944-13944, random bytes real 0, random exhausted 0, /dev/urandom opens 0, other clock reads (real, preload only) 7706-7715

### py-control-c16 (replayed with 16 client(s), order idx): identical 0/100

- created_at:new: 100 replays, 40555 requests
- created_at:reordered: 100 replays, 24314 requests
- database content: 100 replays, 100 requests
- order_id:reordered: 100 replays, 53755 requests
- quote_id:reordered: 100 replays, 53825 requests
- quoted_at:reordered: 100 replays, 53810 requests
- recent.created_at: 100 replays, 19430 requests
- recent.customer: 100 replays, 19428 requests
- recent.item: 100 replays, 19425 requests
- recent.length: 100 replays, 459 requests
- recent.order_id: 100 replays, 19431 requests
- recent.qty: 100 replays, 19398 requests
- recent.quote_id: 100 replays, 19424 requests
- recent.quoted_at: 100 replays, 19424 requests
- recent.seq: 100 replays, 18303 requests
- recent.total_cents: 100 replays, 19430 requests
- recent.unit_cents: 100 replays, 19424 requests
- recent.warehouse: 100 replays, 19387 requests
- seq:reordered: 100 replays, 65018 requests
- stats.max_seq: 100 replays, 7650 requests
- stats.orders: 100 replays, 7597 requests
- stats.total_cents: 100 replays, 8900 requests
- total_cents:new: 100 replays, 31570 requests
- total_cents:reordered: 100 replays, 22164 requests
- unit_cents:reordered: 100 replays, 53734 requests
- warehouse:changed: 100 replays, 44780 requests
- recordings replayed (recording: replays, identical): 0: 20, 0, 1: 20, 0, 2: 20, 0, 3: 20, 0, 4: 20, 0
- creates whose warehouse equals the recorded one, per replay: 265 (228-295)
- downstream requests matched: {'fallback': 59662, 'exact': 11538}
- replays whose database query traffic (all client messages but Terminate) matched the recording message for message, both ways: 0/100
- replays whose connection teardown (Terminate messages) matched: 2/100; Terminate messages per recording {0: 100}, per replay {16: 98, 0: 2} (count: replays)
- database client message types that differed (type: replays): {'Q': 100, 'X': 98}
- database server message types that differed (type: replays): {'K': 100, 'D': 100, 'C': 98}
- wall-clock reads, position by position against the recording: recorded 1778 (1778-1778), replayed 1778 (1778-1778), same call 1778 (1778-1778), same thread 179 (157-204), threads 17 (17-17); calls {'time': 66, 'clock_gettime': 1712}
- random reads, position by position against the recording: recorded 715 (715-715), replayed 715 (715-715), same call 715 (715-715), same thread 50 (34-70), threads 17 (17-17); calls {'syscall_getrandom': 1, 'getrandom': 714}
- control counters (min-max per replay): wall reads replayed 1778-1778, wall reads real 0-0, wall exhausted 0, random bytes replayed 13944-13944, random bytes real 0, random exhausted 0, /dev/urandom opens 0, other clock reads (real, preload only) 24309-26494

### py-control-serial-c16 (replayed with 1 client(s), order arrival): identical 100/100

- recordings replayed (recording: replays, identical): 0: 20, 20, 1: 20, 20, 2: 20, 20, 3: 20, 20, 4: 20, 20
- creates whose warehouse equals the recorded one, per replay: 712 (712-712)
- downstream requests matched: {'exact': 71200}
- replays whose database query traffic (all client messages but Terminate) matched the recording message for message, both ways: 100/100
- replays whose connection teardown (Terminate messages) matched: 6/100; Terminate messages per recording {0: 100}, per replay {16: 94, 0: 6} (count: replays)
- database client message types that differed (type: replays): {'X': 94}
- database server message types that differed (type: replays): {'K': 100}
- wall-clock reads, position by position against the recording: recorded 1778 (1778-1778), replayed 1778 (1778-1778), same call 1778 (1778-1778), same thread 1778 (1778-1778), threads 2 (2-2); calls {'time': 66, 'clock_gettime': 1712}
- random reads, position by position against the recording: recorded 715 (715-715), replayed 715 (715-715), same call 715 (715-715), same thread 715 (715-715), threads 2 (2-2); calls {'syscall_getrandom': 1, 'getrandom': 714}
- control counters (min-max per replay): wall reads replayed 1778-1778, wall reads real 0-0, wall exhausted 0, random bytes replayed 13944-13944, random bytes real 0, random exhausted 0, /dev/urandom opens 0, other clock reads (real, preload only) 7706-7723

