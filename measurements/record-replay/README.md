# Record-replay: what recording costs and how often a replay is exact

Plan: [docs/plans/fork-replay-measurements.md](../../docs/plans/fork-replay-measurements.md), slice 3.

## Question

What does it cost a service to record everything it takes from outside, and
how often does replaying that recording give exactly the same result?
"Exactly" means byte-identical response bodies for all 1,000 requests and an
identical hash of the final database content, with no field excluded.

## Subject

A small order service, built twice with the same API and response bytes:

- **go**: a static Go 1.26 binary (`CGO_ENABLED=0`, lib/pq), `src/go/cmd/service`.
- **py**: CPython 3.14 on glibc (psycopg2 on libpq), `src/py/service.py`.

`POST /orders` makes an identifier from random bytes (`crypto/rand`, `uuid4`),
reads the wall clock (`created_at`), picks a warehouse at random
(`math/rand/v2`, `random.choice`), asks a downstream pricing service for a
quote (`src/go/cmd/pricing`, itself random and clock-dependent), inserts the
order into PostgreSQL 18 and returns it. `GET /orders/recent?limit=5` and
`GET /stats` read state back. The identity load is 1,000 requests from a fixed
seed: 70% create (712), 20% recent, 10% stats (`vm/bench.py`, `requests_file`).
The timing load is 2,300 requests of the same mix from another seed.

## Methods

| method | what it records and replays |
|---|---|
| baseline | nothing; the service talks to PostgreSQL and pricing directly |
| runsc | baseline inside gVisor `runsc` with `--platform=systrap` (`results/versions.txt`): the cost of intercepting every system call; no recording |
| boundary | a Keploy-style boundary recorder (`src/go/cmd/boundary`): inbound HTTP, the downstream call and PostgreSQL traffic message by message. Replay sends the recorded requests, answers the downstream call from the recording with pricing stopped, and runs against the real database reset to empty |
| control | boundary plus a controlled wall clock and controlled random bytes: library preloading for py (`src/ctl/preload.c`), ptrace and seccomp for go (`src/ctl/tracer.c`, which also removes the vDSO and replays the 16 `AT_RANDOM` bytes). Both keep one log in global order: the n-th wall-clock read of the replay gets the n-th recorded value, whichever thread makes it, and the same for random bytes. Nothing else is controlled: no other system call, no thread scheduling |
| control-serial | control with ordering controlled too: recorded with 16 clients through a proxy that admits one request at a time, replayed one request at a time in recorded arrival order. Its own row, not a substitute for the 16-client result |
| rr | could not run (below) |

The recorder compares bytes: nothing is masked anywhere. Keploy itself was not
used; the column "identical if service-generated fields were masked" shows what
a Keploy-style noise filter (dropping `created_at`, `order_id`, `warehouse`
from bodies and the database hash) would have reported instead.

### How the checks work

- **The subject is non-deterministic**: two plain baseline runs of the same
  1,000 requests must differ in `created_at`, `order_id`, `warehouse`,
  `quote_id`, `quoted_at` and `unit_cents`, or the run fails
  (`results/nondeterminism.json`).
- **No real downstream call during replay**: pricing is stopped before every
  replay; the run fails if anything listens on its port before, during or
  after the load (`one_run`, `real_downstream_listening` in `runs.jsonl`).
- **Negative controls (canaries)**: control replays at 1 client that let one
  real source through on purpose: real clock (`CTL_CLOCK=pass`, field
  `created_at`), real random bytes (`CTL_RANDOM=pass`, `order_id`), the vDSO
  left in place for go (`--keep-vdso`, both), and the replay pointed at the
  real pricing service (`quote_id`). A canary is caught when its field is new
  (absent from the recording) in every create request. The run fails if a
  canary is not caught, or if an ordinary control replay of the same cell
  already has that field new in every create, since the canary could then not
  tell (`results/canaries.json`). "Not identical" is not the test: an ordinary
  go control replay differs anyway.
- **Counters**: the controls count every wall-clock read and random byte they
  answered from the log or from the real source (`ctl` in `runs.jsonl`). The
  run fails if a control replay reads the real clock or real random bytes
  (other than the canary that lets that source through), opens
  `/dev/urandom`, if any load has an error, or if the database does not end
  with one row per create request.
- **Trace**: in identity runs and canaries, both controls write one line per
  controlled read (`CTL_TRACE`: kind, thread number in order of first read,
  thread id, call, size); timing runs go without it, so its writes are not
  part of the measured cost. Each replay's trace is compared with its
  recording's position by position: same thread or not (`trace` in
  `runs.jsonl`). That count shows whether the interleaving differs, not which
  request got which value: threads are numbered by first read, so one early
  change renumbers every later read, and a thread serves a connection, not
  one request. Call names are not compared, since the controls write one name
  per kind of read.
- **Database traffic** is compared with the recording message for message in
  both directions, split into query traffic (every client message except
  `Terminate`) and connection teardown (`Terminate`), so a replay that sends
  fewer messages does not count as identical; the startup packets are also
  counted on their own (`outbound` in `runs.jsonl`).
- **The inbound proxy is transparent**: what the client received in each
  recording equals what the proxy recorded.
- Every difference is classified by field and marked *reordered* (the replayed
  value occurs in the recording but went to another request), *new* (it does
  not occur in the recording) or *changed* (a field with fewer than 50
  distinct values, where that test means nothing).

## How to run

```
measurements/record-replay/run.sh --quick   # every method once, 3 replays per cell, a few minutes -> results-quick/ (git-ignored)
measurements/record-replay/run.sh           # 5 timing repetitions, 5 recordings and 100 replays per cell, about 25 minutes -> results/
```

In a full run, replay i of a cell replays recording i mod 5, so each of the 5
recordings is replayed 20 times and compared with itself.

`run.sh` creates the Lima VM `mf-record-replay` (Ubuntu 26.04 arm64, `vz`, 4
CPUs, 4 GiB, no mounts) on first use and reuses it after. It copies `src/` and
`vm/` in over `limactl shell`, provisions and builds inside the VM
(`vm/provision.sh`), runs `vm/bench.py` detached there, copies the results back
and stops the VM. Nothing is installed on the host. The host is kept awake
with `caffeinate`. The output lands in `results.incoming/` and replaces
`results/` only if `pmset -g log` shows no host sleep during the run (exit 3
otherwise) and the bench finished within 90 minutes (20 for `--quick`; past
that its process group is stopped, exit 4). The sleep check comes first, since
a long host sleep also passes the limit. `results/host.txt` records the run's
start and end, the power source and `limactl list` at both ends, which shows
what ran beside it.

```
measurements/record-replay/test/exits.sh    # about two minutes, no VM
```

runs the host side of `run.sh` without a VM, through `RR_TEST_*` variables;
`run.sh` refuses to start (exit 2) if any of them is set without
`RR_TEST_VM`, so a stray one cannot switch off a real run's checks. The test
proves exit 3 for a host sleep inside the run, exit 4 for a bench past its
limit with its processes gone, exit 3 rather than 4 when both happen, each
with the output left in staging, and exit 2 before any VM is touched; the two
first against a control that differs only in that condition and exits 0.

## Results

One full run, 2026-11-24 05:38-05:59 host time, on an Apple M4 Max (14 cores,
36 GiB, macOS 26.6.2, Lima 2.3.0) on battery (70% to 58%), with no host sleep
in between (`results/host.txt`). Other measurement VMs were running on the same
machine. Raw data: `results/runs.jsonl` (one line per run, 1,243 runs, each
with its start and end time), condensed in `results/summary.json` and
`results/summary.md`. The table is `results/summary.md` verbatim:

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

Values are median (minimum-maximum). The control-serial replay runs with 1
client. "Identical" for baseline compares 4 plain re-runs of the 1,000 requests
with the first one.

### What recording costs

The timing figures come from their own runs (`phase: "timing"` in
`runs.jsonl`), not from the 1,000-request identity runs. Before any of them,
both builds ran once untimed (`phase: "warmup"`). Each timing run starts the
service, which opens its 16 database connections before it serves (both
builds), sends 300 untimed requests, then times 2,000. Every method ran 5
times; the order of the build and client combinations and the order of the
methods within one were rotated from one repetition to the next. The rotation
is cyclic, so each method always follows the same one (runsc after baseline,
boundary after runsc, control after boundary): a carry-over from the method
before cannot be told apart from a method's own cost. Recording and replay of
one method ran back to back. All timing runs took place between
05:38:49 and 05:42:21 host time.

The committed run predates two changes in `vm/bench.py` that the next full run
will carry: an untimed run now opens every block of one build and client
count (`phase: "block-start"`), and the controls' diagnostic trace is off in
timing runs. In the committed run, with four methods and five repetitions,
the 1-client baseline was the first run of its block twice, and those were
its two slowest runs in both builds; over all 20 blocks the first run was
among the two slowest of its five in 10, where 8 would be expected, so a
position effect is not established. The control figures include the trace's
writes (about 2.5 per request for py, 8.2 for go), whose cost was not
measured.

Where the ranges over the 5 repetitions do not overlap, the data resolve a
difference:

- **py, 1 client**: recording costs about 40% of throughput. Baseline 1,947
  rps (1,410-2,078); boundary recording 1,179 (1,090-1,280); control recording
  1,165 (1,138-1,256). The p99 ranges overlap (baseline 0.86-1.82 ms,
  boundary 1.39-2.22, control 1.37-1.90): not resolved.
- **go, 1 client**: boundary recording 1,556 rps (1,357-1,600) against 2,459
  (2,059-2,792), about 37% less; the control recording 1,097 (901-1,189), about
  55% less.
- **go, 16 clients**: the control recording 5,991 rps (5,105-6,232) against
  11,951 (8,664-13,643), about 50% less. Boundary recording, 8,398
  (7,232-9,887), overlaps the baseline range: not resolved.
- **py, 16 clients**: neither boundary (3,154, 2,634-3,204) nor control (3,421,
  2,595-3,568) is resolved from the baseline (3,406, 3,151-3,917).
- **runsc** (no recording) is slower than baseline in all four combinations:
  py 1,156 and 1,597 rps against 1,947 and 3,406; go 1,636 and 6,326 against
  2,459 and 11,951.
- Serialising the recording (control-serial) brings 16 clients down to about
  the 1-client rate: 1,296 rps for py, 1,125 for go.

p99 is computed over 2,000 timed requests, so it is the 21st-slowest request.
The single slowest requests reach 195 ms (`max_ms`, `slowest_start_s` and
`wall_s` in `runs.jsonl`). The stalls are spread over the whole run, not
gathered at its start: 38 of 140 timing runs had a request over 50 ms, and it
started in the first fifth of the timed part in 12 of them and in the second
half in 21. A 150 ms stall is about a tenth of a 1.4 s run, so stalls widen
the throughput ranges. Their cause is not established; pauses of the VM on a
busy host are a hypothesis, which a run with no other VM active will bear on.
With other VMs running and the run on battery, read differences that the
ranges do not resolve as no finding.

### What made replays differ

These are the remaining sources of difference, from `results/summary.md` and
`results/summary.json` (`replay.<cell>.sources`). "n/100" is the number of
replays it occurred in; per-replay counts are summed over 100 replays and
divided by 100. 712 of the 1,000 requests create an order.

| source | where | frequency |
|---|---|---|
| wall clock (`created_at`) | boundary, both builds | 100/100 replays, all 712 created orders per replay |
| random identifier (`order_id`) | boundary, both builds | 100/100, all 712 per replay |
| random warehouse choice | boundary, both builds | 100/100, about 570 per replay; in the rest the replay drew the same one of five by chance (`warehouse_same`, median 141.5 to 142.5 against 142 expected) |
| ordering of 16 concurrent clients: the database sequence (`seq`), and which downstream quote went to which order (`quote_id`, `quoted_at`, `unit_cents`, `total_cents`) | every 16-client cell: boundary and control, both builds | 100/100; `seq` in 636 to 650 requests per replay, the quote fields in 458 to 636; masking does not hide it, so the masked rate is also 0/100 |
| py control at 16 clients: clock, identifier and warehouse values handed to the wrong request | py control, 16 clients | 100/100; `created_at` in 649 of 712 per replay (406 new, 243 reordered), `order_id` in 538 (all reordered), `warehouse` in 448 |
| go control: clock values and warehouse choice | go control at 1 client, 16 clients and serial | 100/100; `created_at` new in 44.9 per replay at 1 client (median 27.5, range 4-389) and 36.3 serial (median 32, range 2-350); 705 at 16 clients (642 new, 63 reordered); `warehouse` in 569 to 572, the rate of chance |
| go control at 16 clients: random values to the wrong request | go control at 16 clients | 100/100; `order_id` reordered in 488.1 requests per replay (439-544), none new |
| database content | every cell that had a body difference | 100/100 in exactly those cells; py control at 1 client and py control-serial: 0/100 |
| go database startup packets: the same five parameters in another order | every go cell (outside the identity criterion, below) | boundary 100/100 at 1 client, 99/100 at 16; control 50/100 at 1 client, 7/100 at 16, 46/100 serial |

**py control at 16 clients.** Both controls keep one log per kind of read,
in global order: the n-th read of the clock gets the n-th recorded value,
whichever thread makes it. With 16 handlers running, the n-th read is often
another request's than in the recording. `order_id` shows this: it differed
in 538 requests per replay, and every one of those values is a recorded
`order_id` of another request, none new. The trace shows that the
interleaving differs: the thread at a position matched in 179 of 1,778 clock
reads and 50 of 715 random reads (medians), with 17 threads, against every
position with 2 threads at 1 client and serialised. The warehouse follows
the same pattern: `random.choice` draws from one generator seeded once at
start (the 2,496-byte `getrandom` in the trace, which is CPython's seed
size), so the k-th draw goes to whichever request draws k-th.

**go control.** This tracer with a single global-order log did not give an
exact replay of the go service, at any client count. What the results show:

- At 1 client, the recordings hold 7,510 to 7,511 wall-clock reads and the
  replays make 7,510 to 7,512; each makes 712 `getrandom` calls. The thread
  at a position matches in only 1,562 of the clock reads and 144 of 712
  random reads (medians), over 4 to 7 threads (`trace` in `summary.json`).
  `order_id` never differed at 1 client or serialised: one `getrandom` call
  per request, in request order.
- `created_at` got a value that is not in the recording in 44.9 requests per
  replay at 1 client on average, but the spread is skewed: median 27.5,
  range 4 to 389. Up to 2 reads per replay ran past the end of the log and
  got time 0 (`wall_exhausted`).
- The warehouse matched the recorded one in 143 of 712 creates (median), the
  rate of chance (one in five, 142). With the 16 `AT_RANDOM` bytes left real
  (`CTL_ATRANDOM=pass`, 10 replays, the `atrandom` rows of
  `results/canaries.json`), it matched in 142.5 (128-159): replaying
  `AT_RANDOM` makes no measurable difference to the handlers' draws.
- On a single goroutine it does: `results/probes/atrandom.json` runs
  `src/go/cmd/randprobe` (32 draws of `rand.IntN(5)` on the main goroutine)
  under the tracer. With `AT_RANDOM` replayed, 3 of 3 replays printed the
  recorded draws; with it left real, 0 of 3 did.

Hypotheses, not shown by these results:

- The handler's `time.Now` shares the global clock log with wall-clock reads
  made on other threads (the runtime and library goroutines); with the thread
  order changing, some handler reads take another read's value. The trace
  records the call (`clock_gettime`) and the thread, not the call site, so it
  cannot separate the handler's reads from the others.
- `math/rand/v2` top-level functions draw from the per-thread ChaCha8 state of
  the runtime (`runtime.rand` uses `mp.chacha8`, seeded per thread in
  `mrandinit`: `src/runtime/rand.go:160-194`, `src/math/rand/v2/rand.go:256-265`
  in Go 1.26). Which thread runs a handler changes from run to run, as the
  trace shows for the controlled reads, and the runtime draws from the same
  state for its own purposes, so the handler's draws differ even though the
  seed comes from the replayed bytes.
- Hypothesis, not tested: the order of the startup parameters comes from the
  runtime's randomness at service start, which the replayed `AT_RANDOM` bytes
  partly reproduce. What was measured: the order matched the recording in 50,
  93 and 54 of 100 control replays,
  against 0 and 1 of 100 boundary replays, where nothing is replayed. The
  committed run kept no database traffic for the `atrandom` replays, so the
  match rate with `AT_RANDOM` left real was not measured; the next run records
  it (`atrandom_experiment` in `summary.json`). That the driver (lib/pq) takes
  the order from iterating a Go map was not checked in its source.

### Database traffic and connection teardown

Outside the identity criterion, the PostgreSQL traffic from the service is
compared with the recording message for message in both directions (`outbound`
in `runs.jsonl`; `replays_with_db_query_traffic_identical` and
`replays_with_db_teardown_identical` in `summary.json`):

- **Query traffic** (every client message except `Terminate`) was identical in
  100/100 replays for py control at 1 client and py control-serial. It differed
  in every other cell: py sends values inside simple queries (`Q`), go binds
  them (`B`).
- **Startup packets** (go): the service opens 16 connections every time, and
  every startup packet is 92 bytes with the same five parameters (`database`,
  `user`, `client_encoding`, `datestyle`, `extra_float_digits`); the order of
  the parameters varies, 5 orderings among the 16 packets of the recording in
  `results/examples/recordings-control-c1.tar.gz`. The startup differences per
  replay are always even (at most 20 of 32), as a reordering of the same
  packets gives. They occurred in 100/100 boundary replays at 1 client and
  99/100 at 16, and in 50, 7 and 46 of 100 control replays at 1 client, 16
  and serial (the hypothesis above). This is a further source of difference
  on the service side.
- **Connection teardown** (`Terminate`): none of the 25 py recordings has any,
  and 484 of the 500 py replays have 16, the others none. go sends none in
  record or replay. `results/probes/terminate.json` points at the inbound
  proxy, in a single run per arm: py recorded through the inbound proxy, which
  still holds its connections to the service when the service is stopped,
  sent 0 `Terminate` on 16 database connections; recorded with the load sent
  straight to the service, whose client has closed its connections by then, it
  sent 16. The weight rests on the main data; the probe repeats each arm 5
  times from the next run on. Why open inbound connections at exit stop
  psycopg2 from closing its database connections is a hypothesis: the
  service's handler threads are daemon threads, and with one still running the
  interpreter exits without finalising the pool.
- `BackendKeyData` (`K`), which the server generates at random, differs in
  every replay.

Downstream requests from the service matched a recorded request byte for byte
in every 1-client and serial control replay (71,200 exact matches per cell).
In the boundary replays none matched exactly: the request carries the random
`order_id`, so every one was answered by the fallback (`downstream_matches` in
`summary.json`).

### Controls that held

All of these are enforced: the run exits non-zero if one fails
(`results/failures.json` is empty).

- **Non-determinism**: two plain runs differed in 999 of 1,000 bodies for both
  builds (`results/nondeterminism.json`).
- **Real sources**: no control replay read the real clock or real random bytes
  or opened `/dev/urandom` (`checks` in `summary.json`, `ctl` per run in
  `runs.jsonl`). Pricing was not listening during any replay except the
  downstream canary.
- **Load and rows**: 0 load errors over 1,243 runs, and every run ended with
  one database row per create request.
- **Recordings**: each of the 5 recordings per cell was replayed 20 times
  (`recordings` in `summary.json`); py control at 1 client and py
  control-serial were identical in 20 of 20 for every recording.
- **Canaries**: in all 21 canary replays (real clock, real random and real
  downstream for each build, plus the vDSO kept for go, 3 replays each) the
  canary's field was new in all 712 creates: `created_at` with the clock
  real, `order_id` with random real, both with the vDSO kept, `quote_id`
  with the real downstream (`classes` in `results/canaries.json`). In the
  ordinary 1-client control replays, `order_id` and `quote_id` were never new
  and `created_at` at most in 389 (go) and 0 (py). The committed run enforced
  only "not identical", which cannot fail for go; the per-field rule above is
  enforced from the next run on. The 10 go `atrandom` replays are an
  experiment, reported above; the committed `canaries.json` marks them
  `caught`, which from the next run on they no longer are.

### vDSO on arm64

The VM's kernel (7.0, arm64) exports `__kernel_clock_gettime`,
`__kernel_gettimeofday` and `__kernel_getrandom` from the vDSO
(`results/probes/vdso.json`). With the vDSO left in place, the tracer saw 0
wall-clock reads and 4 `getrandom` calls over 100 requests of the go service.
With it removed, it saw 824 and 70. A control that only intercepts system calls
therefore sees neither the clock nor random bytes on this kernel unless it also
removes the vDSO. The go/vdso canary confirms that the replay differs then.

Monotonic clock reads are not controlled: 4,377 per 100 requests for go
(`other_clock_reads`). They do not reach a response body here.

### Methods that could not run

- **rr 5.9.0** cannot record in this VM. The commands and full output are in
  `results/probes/rr.txt`:
  - `rr record /bin/true` gives `Unknown aarch64 CPU type implementer: 0x61`.
  - With `--microarch 'Apple M2'`, it needs `perf_event_paranoid <= 3`, and it
    is 4.
  - With the setting at 1, it fails with `Unable to open performance counter
    with 'perf_event_open'`.
  - `/sys/bus/event_source/devices` lists only `breakpoint kprobe software
    tracepoint uprobe`. The `vz` VM exposes no hardware performance counters,
    and rr needs them.
- **Hermit** was not attempted, because it supports x86-64 only. That is a
  documented limit of the tool and was not checked on this machine.
- **Library preloading for go**: the static binary loads no libraries, so go
  uses the ptrace tracer instead.

### What this does not cover

- Timings on a quiet host on mains power. This run was on battery with other
  VMs active; only the differences its ranges resolve are reported above.
- A database recorded and replayed at the wire level instead of a real database
  reset to empty. The control replays still run real PostgreSQL, whose own
  random key data (`K`) differs.
- Inbound ordering control at 16 clients without serialising. No method here
  reproduces concurrent interleaving, so `control-serial` is the only
  ordering-controlled row, and it gives up concurrency to get there.
- `results/examples/recordings-control-c1.tar.gz` holds the control recordings
  at 1 client for inspection. It is not used by any check.
