# Results

Requests per second and 99th-percentile latency in ms: median (min-max) over the runs; identical: replays whose 1,000 response bodies and database content are byte-identical to the recording.

| build | method | clients | rps | p99 ms | record rps | record p99 ms | replay rps | replay p99 ms | identical | identical if service-generated fields were masked |
|---|---|---|---|---|---|---|---|---|---|---|
| py | baseline | 1 | 1200 (168-1305) | 3.26 (1.56-7.87) | - | - | - | - | 0/4 | n/a |
| py | baseline | 16 | 2768 (2331-3154) | 15.23 (11.53-87.08) | - | - | - | - | 0/4 | n/a |
| py | runsc | 1 | 500 (258-756) | 8.34 (4.20-16.09) | - | - | - | - | n/a | n/a |
| py | runsc | 16 | 1015 (871-1034) | 121.13 (40.83-156.03) | - | - | - | - | n/a | n/a |
| py | boundary | 1 | - | - | 642 (158-753) | 6.03 (2.16-16.13) | 1386 (193-2219) | 1.68 (0.69-24.07) | 0/100 | 100/100 |
| py | boundary | 16 | - | - | 3185 (244-3378) | 25.87 (11.27-3739.04) | 3157 (238-4274) | 12.14 (8.08-3718.52) | 0/100 | 0/100 |
| py | control | 1 | - | - | 1073 (414-1171) | 1.57 (1.35-8.07) | 1283 (180-1962) | 1.70 (0.85-24.13) | 100/100 | 100/100 |
| py | control | 16 | - | - | 2950 (466-3092) | 12.09 (11.41-1351.77) | 2374 (259-3643) | 70.09 (9.81-2495.00) | 0/100 | 0/100 |
| py | control-serial | 16 | - | - | 1282 (833-1425) | 22.85 (16.60-196.19) | 1239 (196-1773) | 1.71 (0.95-32.06) | 100/100 | 100/100 |
| go | baseline | 1 | 1550 (1290-2305) | 1.93 (0.88-3.19) | - | - | - | - | 0/4 | n/a |
| go | baseline | 16 | 9259 (5175-13080) | 7.30 (5.87-128.63) | - | - | - | - | 0/4 | n/a |
| go | runsc | 1 | 738 (570-936) | 3.66 (2.51-10.14) | - | - | - | - | n/a | n/a |
| go | runsc | 16 | 1474 (536-2523) | 207.11 (33.03-1699.11) | - | - | - | - | n/a | n/a |
| go | boundary | 1 | - | - | 1648 (1268-1888) | 1.95 (1.43-2.15) | 1961 (230-2686) | 0.81 (0.61-15.94) | 0/100 | 100/100 |
| go | boundary | 16 | - | - | 8421 (7368-9267) | 8.76 (7.49-15.97) | 10428 (1315-14106) | 6.43 (4.94-247.99) | 0/100 | 0/100 |
| go | control | 1 | - | - | 539 (273-769) | 7.72 (3.51-10.87) | 987 (170-1524) | 2.54 (1.14-32.20) | 0/100 | 100/100 |
| go | control | 16 | - | - | 5078 (2616-5784) | 16.59 (8.86-151.87) | 5890 (256-7397) | 8.25 (6.32-3395.91) | 0/100 | 0/100 |
| go | control-serial | 16 | - | - | 947 (323-1113) | 166.38 (20.27-1686.58) | 1156 (183-1643) | 1.81 (1.01-16.17) | 0/100 | 100/100 |

## Sources of difference per replay cell

Each entry: field:kind - replays in which it occurred / requests affected over all replays. 'reordered' = the replayed value occurs in the recording but went to another request; 'new' = the value does not occur in the recording at all.

### go-boundary-c1 (replayed with 1 client(s), order idx): identical 0/100

- created_at:new: 100 replays, 71200 requests
- database content: 100 replays, 100 requests
- order_id:new: 100 replays, 71200 requests
- recent.created_at: 100 replays, 19800 requests
- recent.order_id: 100 replays, 19800 requests
- recent.warehouse: 100 replays, 19773 requests
- warehouse:changed: 100 replays, 56631 requests
- downstream requests matched: {'fallback': 71200}
- replays whose database traffic from the service matched the recording message for message: 0/100
- server-side database message types that differed: ['D', 'K']

### go-boundary-c16 (replayed with 16 client(s), order idx): identical 0/100

- created_at:new: 100 replays, 71200 requests
- database content: 100 replays, 100 requests
- order_id:new: 100 replays, 71200 requests
- quote_id:reordered: 100 replays, 58420 requests
- quoted_at:reordered: 100 replays, 58391 requests
- recent.created_at: 100 replays, 19292 requests
- recent.customer: 100 replays, 19286 requests
- recent.item: 100 replays, 19290 requests
- recent.length: 100 replays, 399 requests
- recent.order_id: 100 replays, 19292 requests
- recent.qty: 100 replays, 19245 requests
- recent.quote_id: 100 replays, 19288 requests
- recent.quoted_at: 100 replays, 19288 requests
- recent.seq: 100 replays, 17778 requests
- recent.total_cents: 100 replays, 19292 requests
- recent.unit_cents: 100 replays, 19288 requests
- recent.warehouse: 100 replays, 19282 requests
- seq:reordered: 100 replays, 63584 requests
- stats.max_seq: 100 replays, 8070 requests
- stats.orders: 100 replays, 8052 requests
- stats.total_cents: 100 replays, 8899 requests
- total_cents:new: 100 replays, 34641 requests
- total_cents:reordered: 100 replays, 23681 requests
- unit_cents:reordered: 100 replays, 58322 requests
- warehouse:changed: 100 replays, 57022 requests
- downstream requests matched: {'fallback': 71200}
- replays whose database traffic from the service matched the recording message for message: 0/100
- server-side database message types that differed: ['C', 'D', 'K']

### go-control-c1 (replayed with 1 client(s), order idx): identical 0/100

- created_at:new: 100 replays, 4699 requests
- database content: 100 replays, 100 requests
- recent.created_at: 100 replays, 2027 requests
- recent.warehouse: 100 replays, 19779 requests
- warehouse:changed: 100 replays, 56940 requests
- downstream requests matched: {'exact': 71200}
- replays whose database traffic from the service matched the recording message for message: 0/100
- server-side database message types that differed: ['D', 'K']
- control counters (min-max per replay): wall reads replayed 7434-7434, wall reads real 0-0, wall exhausted 2, random bytes replayed 11392-11392, random bytes real 0, random exhausted 0, /dev/urandom opens 0, other clock reads (real, preload only) 0-0

### go-control-c16 (replayed with 16 client(s), order idx): identical 0/100

- created_at:new: 100 replays, 64270 requests
- created_at:reordered: 100 replays, 6330 requests
- database content: 100 replays, 100 requests
- order_id:reordered: 100 replays, 47486 requests
- quote_id:reordered: 100 replays, 44630 requests
- quoted_at:reordered: 100 replays, 44525 requests
- recent.created_at: 100 replays, 19318 requests
- recent.customer: 100 replays, 19316 requests
- recent.item: 100 replays, 19313 requests
- recent.length: 100 replays, 373 requests
- recent.order_id: 100 replays, 19308 requests
- recent.qty: 100 replays, 19268 requests
- recent.quote_id: 100 replays, 19312 requests
- recent.quoted_at: 100 replays, 19312 requests
- recent.seq: 100 replays, 17705 requests
- recent.total_cents: 100 replays, 19316 requests
- recent.unit_cents: 100 replays, 19312 requests
- recent.warehouse: 100 replays, 19298 requests
- seq:reordered: 100 replays, 63705 requests
- stats.max_seq: 100 replays, 8113 requests
- stats.orders: 100 replays, 8128 requests
- stats.total_cents: 100 replays, 8900 requests
- total_cents:new: 100 replays, 25997 requests
- total_cents:reordered: 100 replays, 18616 requests
- unit_cents:reordered: 100 replays, 44613 requests
- warehouse:changed: 100 replays, 56791 requests
- downstream requests matched: {'fallback': 50165, 'exact': 21035}
- replays whose database traffic from the service matched the recording message for message: 0/100
- server-side database message types that differed: ['C', 'D', 'K']
- control counters (min-max per replay): wall reads replayed 7450-7507, wall reads real 0-0, wall exhausted 6, random bytes replayed 11392-11392, random bytes real 0, random exhausted 0, /dev/urandom opens 0, other clock reads (real, preload only) 0-0

### go-control-serial-c16 (replayed with 1 client(s), order arrival): identical 0/100

- created_at:new: 100 replays, 8654 requests
- database content: 100 replays, 100 requests
- recent.created_at: 100 replays, 2740 requests
- recent.warehouse: 100 replays, 19764 requests
- warehouse:changed: 100 replays, 57003 requests
- downstream requests matched: {'exact': 71200}
- replays whose database traffic from the service matched the recording message for message: 0/100
- server-side database message types that differed: ['D', 'K']
- control counters (min-max per replay): wall reads replayed 7434-7435, wall reads real 0-0, wall exhausted 1, random bytes replayed 11392-11392, random bytes real 0, random exhausted 0, /dev/urandom opens 0, other clock reads (real, preload only) 0-0

### py-boundary-c1 (replayed with 1 client(s), order idx): identical 0/100

- created_at:new: 100 replays, 71200 requests
- database content: 100 replays, 100 requests
- order_id:new: 100 replays, 71200 requests
- recent.created_at: 100 replays, 19800 requests
- recent.order_id: 100 replays, 19800 requests
- recent.warehouse: 100 replays, 19774 requests
- warehouse:changed: 100 replays, 56961 requests
- downstream requests matched: {'fallback': 71200}
- replays whose database traffic from the service matched the recording message for message: 0/100
- server-side database message types that differed: ['D', 'K']

### py-boundary-c16 (replayed with 16 client(s), order idx): identical 0/100

- created_at:new: 100 replays, 71200 requests
- database content: 100 replays, 100 requests
- order_id:new: 100 replays, 71200 requests
- quote_id:reordered: 100 replays, 63584 requests
- quoted_at:reordered: 100 replays, 63571 requests
- recent.created_at: 100 replays, 19354 requests
- recent.customer: 100 replays, 19354 requests
- recent.item: 100 replays, 19347 requests
- recent.length: 100 replays, 309 requests
- recent.order_id: 100 replays, 19354 requests
- recent.qty: 100 replays, 19332 requests
- recent.quote_id: 100 replays, 19353 requests
- recent.quoted_at: 100 replays, 19353 requests
- recent.seq: 100 replays, 18255 requests
- recent.total_cents: 100 replays, 19354 requests
- recent.unit_cents: 100 replays, 19353 requests
- recent.warehouse: 100 replays, 19344 requests
- seq:reordered: 100 replays, 64972 requests
- stats.max_seq: 100 replays, 7863 requests
- stats.orders: 100 replays, 7741 requests
- stats.total_cents: 100 replays, 8900 requests
- total_cents:new: 100 replays, 38792 requests
- total_cents:reordered: 100 replays, 24745 requests
- unit_cents:reordered: 100 replays, 63537 requests
- warehouse:changed: 100 replays, 56823 requests
- downstream requests matched: {'fallback': 71200}
- replays whose database traffic from the service matched the recording message for message: 0/100
- server-side database message types that differed: ['C', 'D', 'K']

### py-control-c1 (replayed with 1 client(s), order idx): identical 100/100

- downstream requests matched: {'exact': 71200}
- replays whose database traffic from the service matched the recording message for message: 4/100
- server-side database message types that differed: ['K']
- control counters (min-max per replay): wall reads replayed 1778-1778, wall reads real 0-0, wall exhausted 0, random bytes replayed 13944-13944, random bytes real 0, random exhausted 0, /dev/urandom opens 0, other clock reads (real, preload only) 7707-7719

### py-control-c16 (replayed with 16 client(s), order idx): identical 0/100

- created_at:new: 100 replays, 40189 requests
- created_at:reordered: 100 replays, 24433 requests
- database content: 100 replays, 100 requests
- order_id:reordered: 100 replays, 53860 requests
- quote_id:reordered: 100 replays, 54193 requests
- quoted_at:reordered: 100 replays, 54157 requests
- recent.created_at: 100 replays, 19171 requests
- recent.customer: 100 replays, 19158 requests
- recent.item: 100 replays, 19166 requests
- recent.length: 99 replays, 387 requests
- recent.order_id: 100 replays, 19171 requests
- recent.qty: 100 replays, 19128 requests
- recent.quote_id: 100 replays, 19170 requests
- recent.quoted_at: 100 replays, 19170 requests
- recent.seq: 100 replays, 18244 requests
- recent.total_cents: 100 replays, 19175 requests
- recent.unit_cents: 100 replays, 19170 requests
- recent.warehouse: 100 replays, 19134 requests
- seq:reordered: 100 replays, 64994 requests
- stats.max_seq: 100 replays, 7992 requests
- stats.orders: 100 replays, 7933 requests
- stats.total_cents: 100 replays, 8900 requests
- total_cents:new: 100 replays, 32766 requests
- total_cents:reordered: 100 replays, 21391 requests
- unit_cents:reordered: 100 replays, 54157 requests
- warehouse:changed: 100 replays, 43570 requests
- downstream requests matched: {'fallback': 59668, 'exact': 11532}
- replays whose database traffic from the service matched the recording message for message: 0/100
- server-side database message types that differed: ['C', 'D', 'K']
- control counters (min-max per replay): wall reads replayed 1778-1778, wall reads real 0-0, wall exhausted 0, random bytes replayed 13944-13944, random bytes real 0, random exhausted 0, /dev/urandom opens 0, other clock reads (real, preload only) 22427-26328

### py-control-serial-c16 (replayed with 1 client(s), order arrival): identical 100/100

- downstream requests matched: {'exact': 71200}
- replays whose database traffic from the service matched the recording message for message: 1/100
- server-side database message types that differed: ['K']
- control counters (min-max per replay): wall reads replayed 1778-1778, wall reads real 0-0, wall exhausted 0, random bytes replayed 13944-13944, random bytes real 0, random exhausted 0, /dev/urandom opens 0, other clock reads (real, preload only) 7710-7721

