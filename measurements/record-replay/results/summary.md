# Results

Timing: requests per second and 99th-percentile latency in ms, median (min-max) over the repetitions; each run sends 300 untimed warm-up requests, then 2000 timed ones. Identical: replays whose 1,000 response bodies and database content are byte-identical to the recording; replay i replays recording i mod the number of recordings.

| build | method | clients | rps | p99 ms | record rps | record p99 ms | replay rps | replay p99 ms | identical | identical if service-generated fields were masked |
|---|---|---|---|---|---|---|---|---|---|---|
| py | baseline | 1 | 2602 (2229-2662) | 0.64 (0.62-0.94) | - | - | - | - | 0/4 | n/a |
| py | baseline | 16 | 3785 (3683-4063) | 9.33 (8.45-9.47) | - | - | - | - | 0/4 | n/a |
| py | runsc | 1 | 1424 (1367-1673) | 1.17 (1.11-1.47) | - | - | - | - | n/a | n/a |
| py | runsc | 16 | 1833 (1614-1950) | 16.68 (13.63-16.97) | - | - | - | - | n/a | n/a |
| py | boundary | 1 | - | - | 1531 (1340-1675) | 1.06 (0.90-1.45) | 1981 (1767-2112) | 0.80 (0.71-1.03) | 0/100 | 100/100 |
| py | boundary | 16 | - | - | 3952 (3382-4234) | 8.78 (7.67-9.95) | 4076 (3319-4281) | 8.34 (7.74-10.27) | 0/100 | 0/100 |
| py | control | 1 | - | - | 1570 (894-1598) | 1.03 (0.94-3.95) | 1933 (1628-2118) | 0.80 (0.70-1.07) | 100/100 | 100/100 |
| py | control | 16 | - | - | 3617 (2787-4060) | 9.31 (8.03-15.94) | 3827 (3168-4101) | 8.60 (7.92-11.34) | 0/100 | 0/100 |
| py | control-serial | 16 | - | - | 1587 (1314-1733) | 18.93 (14.30-24.78) | 1995 (1503-2115) | 0.83 (0.69-1.22) | 100/100 | 100/100 |
| go | baseline | 1 | 3459 (3092-3655) | 0.50 (0.49-0.59) | - | - | - | - | 0/4 | n/a |
| go | baseline | 16 | 17385 (15889-18999) | 2.39 (2.03-2.60) | - | - | - | - | 0/4 | n/a |
| go | runsc | 1 | 2052 (1936-2218) | 0.84 (0.77-1.00) | - | - | - | - | n/a | n/a |
| go | runsc | 16 | 6347 (5735-6678) | 6.24 (5.57-7.10) | - | - | - | - | n/a | n/a |
| go | boundary | 1 | - | - | 1989 (1846-2076) | 0.80 (0.73-0.86) | 2693 (2296-2743) | 0.64 (0.58-0.91) | 0/100 | 100/100 |
| go | boundary | 16 | - | - | 10168 (9536-10749) | 3.43 (3.24-3.81) | 12950 (11850-13582) | 2.89 (2.64-3.18) | 0/100 | 0/100 |
| go | control | 1 | - | - | 1442 (1192-1578) | 1.14 (0.94-1.59) | 1756 (1445-1872) | 1.06 (0.87-1.47) | 0/100 | 100/100 |
| go | control | 16 | - | - | 6499 (5688-7530) | 5.41 (4.62-6.29) | 7957 (7312-8171) | 4.88 (4.46-6.66) | 0/100 | 0/100 |
| go | control-serial | 16 | - | - | 1587 (1486-1638) | 14.63 (12.86-17.12) | 1692 (1596-1962) | 1.00 (0.72-1.17) | 0/100 | 100/100 |

## Sources of difference per replay cell

Each entry: field:kind - replays in which it occurred / requests affected over all replays. 'reordered' = the replayed value occurs in the recording but went to another request; 'new' = the value does not occur in the recording at all.

### go-boundary-c1 (replayed with 1 client(s), order idx): identical 0/100

- created_at:new: 100 replays, 71200 requests; per replay 712 (712-712)
- database content: 100 replays, 100 requests; per replay 1 (1-1)
- order_id:new: 100 replays, 71200 requests; per replay 712 (712-712)
- recent.created_at: 100 replays, 19800 requests; per replay 198 (198-198)
- recent.order_id: 100 replays, 19800 requests; per replay 198 (198-198)
- recent.warehouse: 100 replays, 19762 requests; per replay 198 (195-198)
- warehouse:changed: 100 replays, 56873 requests; per replay 568 (544-593)
- recordings replayed (recording: replays, identical): 0: 20, 0, 1: 20, 0, 2: 20, 0, 3: 20, 0, 4: 20, 0
- creates whose warehouse equals the recorded one, per replay: 144 (119-168)
- downstream requests matched: {'fallback': 71200}
- replays whose database query traffic (all client messages but Terminate) matched the recording message for message, both ways: 0/100
- replays whose connection teardown (Terminate messages) matched: 100/100; Terminate messages per recording {0: 100}, per replay {0: 100} (count: replays)
- replays whose database startup packets matched: 0/100
- database client message types that differed (type: replays): {'startup': 100, 'B': 100}
- database server message types that differed (type: replays): {'K': 100, 'D': 100}

### go-boundary-c16 (replayed with 16 client(s), order idx): identical 0/100

- created_at:new: 100 replays, 71200 requests; per replay 712 (712-712)
- database content: 100 replays, 100 requests; per replay 1 (1-1)
- order_id:new: 100 replays, 71200 requests; per replay 712 (712-712)
- quote_id:reordered: 100 replays, 58674 requests; per replay 587 (557-624)
- quoted_at:reordered: 100 replays, 58585 requests; per replay 586 (557-624)
- recent.created_at: 100 replays, 19302 requests; per replay 193 (191-196)
- recent.customer: 100 replays, 19298 requests; per replay 193 (191-196)
- recent.item: 100 replays, 19295 requests; per replay 192 (191-196)
- recent.length: 98 replays, 471 requests; per replay 5 (0-8)
- recent.order_id: 100 replays, 19302 requests; per replay 193 (191-196)
- recent.qty: 100 replays, 19266 requests; per replay 192 (190-196)
- recent.quote_id: 100 replays, 19299 requests; per replay 193 (190-196)
- recent.quoted_at: 100 replays, 19299 requests; per replay 193 (190-196)
- recent.seq: 100 replays, 17682 requests; per replay 177 (163-187)
- recent.total_cents: 100 replays, 19302 requests; per replay 193 (191-196)
- recent.unit_cents: 100 replays, 19299 requests; per replay 193 (190-196)
- recent.warehouse: 100 replays, 19289 requests; per replay 192 (191-196)
- seq:reordered: 100 replays, 63870 requests; per replay 639 (620-661)
- stats.max_seq: 100 replays, 7974 requests; per replay 80 (71-85)
- stats.orders: 100 replays, 7980 requests; per replay 80 (68-86)
- stats.total_cents: 100 replays, 8900 requests; per replay 89 (89-89)
- total_cents:new: 100 replays, 34315 requests; per replay 344 (305-378)
- total_cents:reordered: 100 replays, 24305 requests; per replay 244 (212-281)
- unit_cents:reordered: 100 replays, 58620 requests; per replay 587 (556-623)
- warehouse:changed: 100 replays, 56958 requests; per replay 570 (542-594)
- recordings replayed (recording: replays, identical): 0: 20, 0, 1: 20, 0, 2: 20, 0, 3: 20, 0, 4: 20, 0
- creates whose warehouse equals the recorded one, per replay: 142 (118-170)
- downstream requests matched: {'fallback': 71200}
- replays whose database query traffic (all client messages but Terminate) matched the recording message for message, both ways: 0/100
- replays whose connection teardown (Terminate messages) matched: 100/100; Terminate messages per recording {0: 100}, per replay {0: 100} (count: replays)
- replays whose database startup packets matched: 0/100
- database client message types that differed (type: replays): {'startup': 100, 'B': 100}
- database server message types that differed (type: replays): {'K': 100, 'D': 100, 'C': 98}

### go-control-c1 (replayed with 1 client(s), order idx): identical 0/100

- created_at:new: 100 replays, 4293 requests; per replay 32 (5-384)
- database content: 100 replays, 100 requests; per replay 1 (1-1)
- recent.created_at: 100 replays, 1550 requests; per replay 13 (1-115)
- recent.warehouse: 100 replays, 19777 requests; per replay 198 (196-198)
- warehouse:changed: 100 replays, 56946 requests; per replay 570 (541-595)
- recordings replayed (recording: replays, identical): 0: 20, 0, 1: 20, 0, 2: 20, 0, 3: 20, 0, 4: 20, 0
- creates whose warehouse equals the recorded one, per replay: 142 (117-171)
- downstream requests matched: {'exact': 71200}
- replays whose database query traffic (all client messages but Terminate) matched the recording message for message, both ways: 0/100
- replays whose connection teardown (Terminate messages) matched: 100/100; Terminate messages per recording {0: 100}, per replay {0: 100} (count: replays)
- replays whose database startup packets matched: 95/100
- database client message types that differed (type: replays): {'B': 100, 'startup': 5}
- database server message types that differed (type: replays): {'K': 100, 'D': 100}
- wall-clock reads, position by position against the recording: recorded 7511 (7510-7511), replayed 7512 (7510-7512), same thread (numbered by first read) 1604 (1149-1925), threads 5 (4-6); call/bytes in the first replay {'clock_gettime/1': 7512}
- random reads, position by position against the recording: recorded 712 (712-712), replayed 712 (712-712), same thread (numbered by first read) 149 (89-176), threads 5 (4-6); call/bytes in the first replay {'getrandom/16': 712}
- control counters (min-max per replay): wall reads replayed 7510-7511, wall reads real 0-0, wall exhausted 2, random bytes replayed 11392-11392, random bytes real 0, random exhausted 0, /dev/urandom opens 0, other clock reads (real, preload only) 0-0

### go-control-c16 (replayed with 16 client(s), order idx): identical 0/100

- created_at:new: 100 replays, 64169 requests; per replay 641 (620-660)
- created_at:reordered: 100 replays, 6270 requests; per replay 63 (45-80)
- database content: 100 replays, 100 requests; per replay 1 (1-1)
- order_id:reordered: 100 replays, 49442 requests; per replay 494 (454-541)
- quote_id:reordered: 100 replays, 46031 requests; per replay 462 (412-495)
- quoted_at:reordered: 100 replays, 46026 requests; per replay 462 (412-495)
- recent.created_at: 100 replays, 19337 requests; per replay 193 (191-198)
- recent.customer: 100 replays, 19330 requests; per replay 193 (191-198)
- recent.item: 100 replays, 19336 requests; per replay 193 (191-198)
- recent.length: 98 replays, 385 requests; per replay 4 (0-7)
- recent.order_id: 100 replays, 19333 requests; per replay 193 (191-198)
- recent.qty: 100 replays, 19303 requests; per replay 193 (190-198)
- recent.quote_id: 100 replays, 19335 requests; per replay 193 (191-198)
- recent.quoted_at: 100 replays, 19335 requests; per replay 193 (191-198)
- recent.seq: 100 replays, 17548 requests; per replay 176 (165-187)
- recent.total_cents: 100 replays, 19336 requests; per replay 193 (191-198)
- recent.unit_cents: 100 replays, 19335 requests; per replay 193 (191-198)
- recent.warehouse: 100 replays, 19319 requests; per replay 193 (191-198)
- seq:reordered: 100 replays, 64340 requests; per replay 644 (620-665)
- stats.max_seq: 100 replays, 7941 requests; per replay 79 (73-86)
- stats.orders: 100 replays, 7943 requests; per replay 80 (72-85)
- stats.total_cents: 100 replays, 8900 requests; per replay 89 (89-89)
- total_cents:new: 100 replays, 27223 requests; per replay 273 (238-309)
- total_cents:reordered: 100 replays, 18796 requests; per replay 186 (158-216)
- unit_cents:reordered: 100 replays, 46019 requests; per replay 462 (412-495)
- warehouse:changed: 100 replays, 56958 requests; per replay 570 (544-586)
- recordings replayed (recording: replays, identical): 0: 20, 0, 1: 20, 0, 2: 20, 0, 3: 20, 0, 4: 20, 0
- creates whose warehouse equals the recorded one, per replay: 142 (126-168)
- downstream requests matched: {'fallback': 52628, 'exact': 18572}
- replays whose database query traffic (all client messages but Terminate) matched the recording message for message, both ways: 0/100
- replays whose connection teardown (Terminate messages) matched: 100/100; Terminate messages per recording {0: 100}, per replay {0: 100} (count: replays)
- replays whose database startup packets matched: 95/100
- database client message types that differed (type: replays): {'B': 100, 'startup': 5}
- database server message types that differed (type: replays): {'K': 100, 'D': 100, 'C': 96}
- wall-clock reads, position by position against the recording: recorded 7527 (7519-7529), replayed 7501 (7475-7524), same thread (numbered by first read) 1225 (836-1543), threads 6 (5-8); call/bytes in the first replay {'clock_gettime/1': 7496}
- random reads, position by position against the recording: recorded 712 (712-712), replayed 712 (712-712), same thread (numbered by first read) 112 (56-146), threads 6 (5-8); call/bytes in the first replay {'getrandom/16': 712}
- control counters (min-max per replay): wall reads replayed 7475-7521, wall reads real 0-0, wall exhausted 4, random bytes replayed 11392-11392, random bytes real 0, random exhausted 0, /dev/urandom opens 0, other clock reads (real, preload only) 0-0

### go-control-serial-c16 (replayed with 1 client(s), order arrival): identical 0/100

- created_at:new: 100 replays, 17775 requests; per replay 55 (11-571)
- database content: 100 replays, 100 requests; per replay 1 (1-1)
- recent.created_at: 100 replays, 5505 requests; per replay 20 (6-161)
- recent.warehouse: 100 replays, 19777 requests; per replay 198 (196-199)
- warehouse:changed: 100 replays, 56977 requests; per replay 570 (540-598)
- recordings replayed (recording: replays, identical): 0: 20, 0, 1: 20, 0, 2: 20, 0, 3: 20, 0, 4: 20, 0
- creates whose warehouse equals the recorded one, per replay: 142 (114-172)
- downstream requests matched: {'exact': 71200}
- replays whose database query traffic (all client messages but Terminate) matched the recording message for message, both ways: 0/100
- replays whose connection teardown (Terminate messages) matched: 100/100; Terminate messages per recording {0: 100}, per replay {0: 100} (count: replays)
- replays whose database startup packets matched: 94/100
- database client message types that differed (type: replays): {'B': 100, 'startup': 6}
- database server message types that differed (type: replays): {'K': 100, 'D': 100}
- wall-clock reads, position by position against the recording: recorded 7510 (7510-7511), replayed 7512 (7510-7512), same thread (numbered by first read) 1584 (1010-1973), threads 5 (4-7); call/bytes in the first replay {'clock_gettime/1': 7511}
- random reads, position by position against the recording: recorded 712 (712-712), replayed 712 (712-712), same thread (numbered by first read) 142 (83-192), threads 5 (4-6); call/bytes in the first replay {'getrandom/16': 712}
- control counters (min-max per replay): wall reads replayed 7510-7511, wall reads real 0-0, wall exhausted 2, random bytes replayed 11392-11392, random bytes real 0, random exhausted 0, /dev/urandom opens 0, other clock reads (real, preload only) 0-0

### py-boundary-c1 (replayed with 1 client(s), order idx): identical 0/100

- created_at:new: 100 replays, 71200 requests; per replay 712 (712-712)
- database content: 100 replays, 100 requests; per replay 1 (1-1)
- order_id:new: 100 replays, 71200 requests; per replay 712 (712-712)
- recent.created_at: 100 replays, 19800 requests; per replay 198 (198-198)
- recent.order_id: 100 replays, 19800 requests; per replay 198 (198-198)
- recent.warehouse: 100 replays, 19765 requests; per replay 198 (194-198)
- warehouse:changed: 100 replays, 56748 requests; per replay 568 (543-591)
- recordings replayed (recording: replays, identical): 0: 20, 0, 1: 20, 0, 2: 20, 0, 3: 20, 0, 4: 20, 0
- creates whose warehouse equals the recorded one, per replay: 144 (121-169)
- downstream requests matched: {'fallback': 71200}
- replays whose database query traffic (all client messages but Terminate) matched the recording message for message, both ways: 0/100
- replays whose connection teardown (Terminate messages) matched: 4/100; Terminate messages per recording {0: 100}, per replay {16: 96, 0: 4} (count: replays)
- replays whose database startup packets matched: 100/100
- database client message types that differed (type: replays): {'Q': 100, 'X': 96}
- database server message types that differed (type: replays): {'K': 100, 'D': 100}

### py-boundary-c16 (replayed with 16 client(s), order idx): identical 0/100

- created_at:new: 100 replays, 71200 requests; per replay 712 (712-712)
- database content: 100 replays, 100 requests; per replay 1 (1-1)
- order_id:new: 100 replays, 71200 requests; per replay 712 (712-712)
- quote_id:reordered: 100 replays, 63384 requests; per replay 633 (611-653)
- quoted_at:reordered: 100 replays, 63366 requests; per replay 633 (611-653)
- recent.created_at: 100 replays, 19449 requests; per replay 195 (191-197)
- recent.customer: 100 replays, 19448 requests; per replay 195 (191-197)
- recent.item: 100 replays, 19448 requests; per replay 195 (191-197)
- recent.length: 98 replays, 400 requests; per replay 4 (0-7)
- recent.order_id: 100 replays, 19449 requests; per replay 195 (191-197)
- recent.qty: 100 replays, 19417 requests; per replay 194 (190-197)
- recent.quote_id: 100 replays, 19442 requests; per replay 195 (191-197)
- recent.quoted_at: 100 replays, 19441 requests; per replay 195 (191-197)
- recent.seq: 100 replays, 18288 requests; per replay 183 (174-191)
- recent.total_cents: 100 replays, 19447 requests; per replay 195 (191-197)
- recent.unit_cents: 100 replays, 19442 requests; per replay 195 (191-197)
- recent.warehouse: 100 replays, 19437 requests; per replay 194 (191-197)
- seq:reordered: 100 replays, 64955 requests; per replay 650 (636-665)
- stats.max_seq: 100 replays, 7643 requests; per replay 77 (68-83)
- stats.orders: 100 replays, 7548 requests; per replay 75 (66-83)
- stats.total_cents: 100 replays, 8900 requests; per replay 89 (89-89)
- total_cents:new: 100 replays, 37376 requests; per replay 374 (332-402)
- total_cents:reordered: 100 replays, 25939 requests; per replay 259 (230-288)
- unit_cents:reordered: 100 replays, 63315 requests; per replay 633 (611-651)
- warehouse:changed: 100 replays, 57126 requests; per replay 572 (545-600)
- recordings replayed (recording: replays, identical): 0: 20, 0, 1: 20, 0, 2: 20, 0, 3: 20, 0, 4: 20, 0
- creates whose warehouse equals the recorded one, per replay: 140 (112-167)
- downstream requests matched: {'fallback': 71200}
- replays whose database query traffic (all client messages but Terminate) matched the recording message for message, both ways: 0/100
- replays whose connection teardown (Terminate messages) matched: 7/100; Terminate messages per recording {0: 100}, per replay {16: 93, 0: 7} (count: replays)
- replays whose database startup packets matched: 100/100
- database client message types that differed (type: replays): {'Q': 100, 'X': 93}
- database server message types that differed (type: replays): {'K': 100, 'D': 100, 'C': 96}

### py-control-c1 (replayed with 1 client(s), order idx): identical 100/100

- recordings replayed (recording: replays, identical): 0: 20, 20, 1: 20, 20, 2: 20, 20, 3: 20, 20, 4: 20, 20
- creates whose warehouse equals the recorded one, per replay: 712 (712-712)
- downstream requests matched: {'exact': 71200}
- replays whose database query traffic (all client messages but Terminate) matched the recording message for message, both ways: 100/100
- replays whose connection teardown (Terminate messages) matched: 5/100; Terminate messages per recording {0: 100}, per replay {16: 95, 0: 5} (count: replays)
- replays whose database startup packets matched: 100/100
- database client message types that differed (type: replays): {'X': 95}
- database server message types that differed (type: replays): {'K': 100}
- wall-clock reads, position by position against the recording: recorded 1778 (1778-1778), replayed 1778 (1778-1778), same thread (numbered by first read) 1778 (1778-1778), threads 2 (2-2); call/bytes in the first replay {'time/1': 66, 'clock_gettime/1': 1712}
- random reads, position by position against the recording: recorded 715 (715-715), replayed 715 (715-715), same thread (numbered by first read) 715 (715-715), threads 2 (2-2); call/bytes in the first replay {'syscall_getrandom/32': 1, 'getrandom/24': 1, 'getrandom/2496': 1, 'getrandom/16': 712}
- control counters (min-max per replay): wall reads replayed 1778-1778, wall reads real 0-0, wall exhausted 0, random bytes replayed 13944-13944, random bytes real 0, random exhausted 0, /dev/urandom opens 0, other clock reads (real, preload only) 7705-7714

### py-control-c16 (replayed with 16 client(s), order idx): identical 0/100

- created_at:new: 100 replays, 40353 requests; per replay 404 (375-430)
- created_at:reordered: 100 replays, 24435 requests; per replay 245 (220-268)
- database content: 100 replays, 100 requests; per replay 1 (1-1)
- order_id:reordered: 100 replays, 53860 requests; per replay 540 (500-574)
- quote_id:reordered: 100 replays, 53888 requests; per replay 540 (501-571)
- quoted_at:reordered: 100 replays, 53860 requests; per replay 539 (501-571)
- recent.created_at: 100 replays, 19419 requests; per replay 194 (192-196)
- recent.customer: 100 replays, 19418 requests; per replay 194 (192-196)
- recent.item: 100 replays, 19413 requests; per replay 194 (192-196)
- recent.length: 100 replays, 422 requests; per replay 4 (2-6)
- recent.order_id: 100 replays, 19421 requests; per replay 194 (192-196)
- recent.qty: 100 replays, 19367 requests; per replay 194 (191-196)
- recent.quote_id: 100 replays, 19415 requests; per replay 194 (192-196)
- recent.quoted_at: 100 replays, 19415 requests; per replay 194 (192-196)
- recent.seq: 100 replays, 18356 requests; per replay 184 (174-192)
- recent.total_cents: 100 replays, 19421 requests; per replay 194 (192-196)
- recent.unit_cents: 100 replays, 19415 requests; per replay 194 (192-196)
- recent.warehouse: 100 replays, 19376 requests; per replay 194 (190-196)
- seq:reordered: 100 replays, 65118 requests; per replay 652 (632-672)
- stats.max_seq: 100 replays, 7725 requests; per replay 77 (69-85)
- stats.orders: 100 replays, 7656 requests; per replay 77 (64-84)
- stats.total_cents: 100 replays, 8900 requests; per replay 89 (89-89)
- total_cents:new: 100 replays, 32112 requests; per replay 320 (290-360)
- total_cents:reordered: 100 replays, 21726 requests; per replay 218 (187-247)
- unit_cents:reordered: 100 replays, 53838 requests; per replay 539 (500-571)
- warehouse:changed: 100 replays, 45363 requests; per replay 453 (418-484)
- recordings replayed (recording: replays, identical): 0: 20, 0, 1: 20, 0, 2: 20, 0, 3: 20, 0, 4: 20, 0
- creates whose warehouse equals the recorded one, per replay: 259 (228-294)
- downstream requests matched: {'fallback': 59639, 'exact': 11561}
- replays whose database query traffic (all client messages but Terminate) matched the recording message for message, both ways: 0/100
- replays whose connection teardown (Terminate messages) matched: 6/100; Terminate messages per recording {0: 100}, per replay {16: 94, 0: 6} (count: replays)
- replays whose database startup packets matched: 100/100
- database client message types that differed (type: replays): {'Q': 100, 'X': 94}
- database server message types that differed (type: replays): {'K': 100, 'D': 100, 'C': 100}
- wall-clock reads, position by position against the recording: recorded 1778 (1778-1778), replayed 1778 (1778-1778), same thread (numbered by first read) 177 (145-201), threads 17 (17-17); call/bytes in the first replay {'time/1': 66, 'clock_gettime/1': 1712}
- random reads, position by position against the recording: recorded 715 (715-715), replayed 715 (715-715), same thread (numbered by first read) 51 (36-68), threads 17 (17-17); call/bytes in the first replay {'syscall_getrandom/32': 1, 'getrandom/24': 1, 'getrandom/2496': 1, 'getrandom/16': 712}
- control counters (min-max per replay): wall reads replayed 1778-1778, wall reads real 0-0, wall exhausted 0, random bytes replayed 13944-13944, random bytes real 0, random exhausted 0, /dev/urandom opens 0, other clock reads (real, preload only) 24884-26291

### py-control-serial-c16 (replayed with 1 client(s), order arrival): identical 100/100

- recordings replayed (recording: replays, identical): 0: 20, 20, 1: 20, 20, 2: 20, 20, 3: 20, 20, 4: 20, 20
- creates whose warehouse equals the recorded one, per replay: 712 (712-712)
- downstream requests matched: {'exact': 71200}
- replays whose database query traffic (all client messages but Terminate) matched the recording message for message, both ways: 100/100
- replays whose connection teardown (Terminate messages) matched: 10/100; Terminate messages per recording {0: 100}, per replay {16: 90, 0: 10} (count: replays)
- replays whose database startup packets matched: 100/100
- database client message types that differed (type: replays): {'X': 90}
- database server message types that differed (type: replays): {'K': 100}
- wall-clock reads, position by position against the recording: recorded 1778 (1778-1778), replayed 1778 (1778-1778), same thread (numbered by first read) 1778 (1778-1778), threads 2 (2-2); call/bytes in the first replay {'time/1': 66, 'clock_gettime/1': 1712}
- random reads, position by position against the recording: recorded 715 (715-715), replayed 715 (715-715), same thread (numbered by first read) 715 (715-715), threads 2 (2-2); call/bytes in the first replay {'syscall_getrandom/32': 1, 'getrandom/24': 1, 'getrandom/2496': 1, 'getrandom/16': 712}
- control counters (min-max per replay): wall reads replayed 1778-1778, wall reads real 0-0, wall exhausted 0, random bytes replayed 13944-13944, random bytes real 0, random exhausted 0, /dev/urandom opens 0, other clock reads (real, preload only) 7706-7717

## Experiment: go control replays with the AT_RANDOM bytes left real

25 replays; warehouse equal to the recorded one per replay 144 (125-160); startup packets matched in 0/25.

| recording | ordinary replays, startup matched | experiment replays, startup matched | chance all experiment replays mismatch if AT_RANDOM made no difference | can tell |
|---|---|---|---|---|
| 0 | 18/20 | 0/5 | 0.000 | yes |
| 1 | 20/20 | 0/5 | 0.000 | yes |
| 2 | 19/20 | 0/5 | 0.000 | yes |
| 3 | 20/20 | 0/5 | 0.000 | yes |
| 4 | 18/20 | 0/5 | 0.000 | yes |

