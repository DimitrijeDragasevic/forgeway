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
`GET /stats` read state back. The load is 1,000 requests from a fixed seed:
70% create, 20% recent, 10% stats (`vm/bench.py`, `requests_file`).

## Methods

| method | what it records and replays |
|---|---|
| baseline | nothing; the service talks to PostgreSQL and pricing directly |
| runsc | baseline inside gVisor `runsc` (systrap platform): the cost of intercepting every system call; no recording |
| boundary | a Keploy-style boundary recorder (`src/go/cmd/boundary`): inbound HTTP, the downstream call and PostgreSQL traffic message by message. Replay sends the recorded requests, answers the downstream call from the recording with pricing stopped, and runs against the real database reset to empty |
| control | boundary plus a controlled wall clock and controlled random bytes: library preloading for py (`src/ctl/preload.c`), ptrace and seccomp for go (`src/ctl/tracer.c`, which also removes the vDSO and replays the 16 `AT_RANDOM` bytes) |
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
- **Negative controls (canaries)**: replays that let one real source through on
  purpose must come out different, or the run fails (`results/canaries.json`):
  real clock (`CTL_CLOCK=pass`), real random bytes (`CTL_RANDOM=pass`), the vDSO
  left in place for go (`--keep-vdso`), and the replay pointed at the real
  pricing service.
- **Counters**: the controls count every wall-clock read and random byte they
  answered from the log or from the real source (`ctl` in `runs.jsonl`); in
  the control replays both "real" counts are 0.
- **The inbound proxy is transparent**: what the client received in each
  recording equals what the proxy recorded.
- Every difference is classified by field and marked *reordered* (the replayed
  value occurs in the recording but went to another request), *new* (it does
  not occur in the recording) or *changed* (a field with fewer than 50
  distinct values, where that test means nothing).

## How to run

```
measurements/record-replay/run.sh --quick   # every method once, 3 replays per cell -> results-quick/ (git-ignored)
measurements/record-replay/run.sh           # 5 repetitions, 100 replays per cell -> results/
```

`run.sh` creates the Lima VM `mf-record-replay` (Ubuntu 26.04 arm64, `vz`, 4
CPUs, 4 GiB, no mounts) on first use and reuses it after. It copies `src/` and
`vm/` in over `limactl shell`, provisions and builds inside the VM
(`vm/provision.sh`), runs `vm/bench.py` detached there, copies the results back
and stops the VM. Nothing is installed on the host.

## Results

One full run, 2026-11-24 04:42-05:03 host time, on an Apple M4 Max laptop on
battery (97% to 87%), with no host sleep in between (`results/host.txt`). Other
measurement VMs were running on the same machine. Raw data: `results/runs.jsonl`
(one line per run), condensed in `results/summary.json` and
`results/summary.md`. The table is `results/summary.md` verbatim:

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

Values are median (minimum-maximum). Each figure comes from 5 recordings or
baseline runs and 100 replays. "Identical" for baseline compares 4 plain
re-runs with the first one. The spread is wide: the slowest py baseline run at
1 client was 168 rps against a median of 1,200, and single p99 values reach
several seconds. Read the timings as provisional, with differences smaller than
about a factor of 2 not significant. What they do show:

- **Boundary recording costs little.** For go it recorded 1,648 rps against
  a 1,550 baseline at 1 client, and 8,421 against 9,259 at 16 clients. For py
  at 1 client, boundary recorded 642 rps against 1,200, but control, which
  includes the same recorder, recorded 1,073. That is no cost consistently
  above the noise.
- **The go clock and random control is expensive.** It runs ptrace with a
  seccomp filter and the vDSO removed, so every wall-clock read becomes a
  trapped system call: go recorded 539 rps against 1,550 at 1 client and 5,078
  against 9,259 at 16. The py preload control costs no more than boundary does.
- **gVisor alone costs more than recording**: go at 16 clients runs at 1,474
  rps inside runsc against 9,259 without it.
- **Replay is about as fast as recording or faster.** The downstream answers
  come from memory and the database starts empty. The exception is py control
  at 16 clients: 2,374 rps in replay against 2,950 in recording, with p99 at
  70 ms against 12 ms.

### What made replays differ

These are the remaining sources of difference, with how often each occurred.
"n/100" is the number of replays it occurred in; per-request counts are from
`results/summary.md`, summed over 100 replays and divided by 100.

| source | where | frequency |
|---|---|---|
| wall clock (`created_at`) | boundary, both builds | 100/100 replays, all 712 created orders per replay |
| random identifier (`order_id`) | boundary, both builds | 100/100, all 712 per replay |
| random warehouse choice | boundary, both builds | 100/100, about 570 per replay; the rest drew the same one of the five by chance (expected 4/5 = 570) |
| ordering of 16 concurrent clients: the database sequence (`seq`), and which downstream quote went to which order (`quote_id`, `quoted_at`, `unit_cents`, `total_cents`) | every 16-client cell: boundary and control, both builds | 100/100; `seq` in 635 to 649 requests per replay, the quote fields in 445 to 635; masking does not hide it, so the masked rate is also 0/100 |
| Go `math/rand/v2` top-level functions draw from a per-thread ChaCha8 generator: `runtime.rand` uses `mp.chacha8`, seeded per OS thread in `mrandinit` from `bootstrapRand` (`src/runtime/rand.go:160-194`, `src/math/rand/v2/rand.go:256-265` in Go 1.26). Which thread serves a request is not controlled, so the warehouse differs even with every system call replayed | go control and go control-serial | 100/100, about 569 per replay |
| Go runtime wall-clock reads interleave with the handler's, so the replayed clock values are consumed in a different order and some `created_at` values land on a read the recording did not make | go control: 1 client 100/100 (47 per replay), serial 100/100 (87 per replay), 16 clients 100/100 (643 per replay) | up to 6 reads per replay ran past the end of the log and got time 0 (`wall_exhausted`) |
| database content | every cell that had a body difference | 100/100 in exactly those cells; py control at 1 client and py control-serial: 0/100 |

The only cells that are 100/100 identical with no field excluded are **py
control at 1 client** and **py control-serial**. Masking the three
service-generated fields would report go boundary at 1 client, go control at 1
client, go control-serial and py boundary at 1 client as 100/100 too, which
hides the Go generator and clock-order defects listed above.

**Outside the criterion**, the PostgreSQL wire traffic was never identical
message for message. Neither result above depends on it, but a byte-level
database replay would see it (`outbound` in `runs.jsonl`):

- `BackendKeyData` (`K`), which the server generates at random, differs in
  every replay.
- py: the closing `Terminate` (`X`) differs in 96 to 99 of 100 replays per
  cell. Even in the identical py control 1-client cell, the database traffic
  matched in only 4 of 100 replays.
- go: `Bind` (`B`) differs in 100/100, and the startup messages differ in 55 to
  100 of 100.

Downstream requests from the service matched a recorded request byte for byte
in every 1-client and serial control replay (71,200 exact matches). In the
boundary replays none matched exactly: the request carries the random
`order_id`, so every one was answered by the fallback (`downstream_matches` in
`summary.json`).

### Controls that held

- **Non-determinism**: two plain runs differed in 999 of 1,000 bodies for both
  builds (`results/nondeterminism.json`).
- **Real sources**: no control replay read the real clock or real random bytes.
  `wall_real` and `random_real` are 0 in every control replay in `runs.jsonl`.
  Pricing was not listening during any replay except the downstream canary.
- **Canaries**: all 21 canary replays came out different, as they must. That
  is real clock, real random and real downstream for each build, plus the vDSO
  kept for go, 3 replays each (`results/canaries.json`).

### vDSO on arm64

The VM's kernel (7.0, arm64) exports `__kernel_clock_gettime`,
`__kernel_gettimeofday` and `__kernel_getrandom` from the vDSO
(`results/probes/vdso.json`). With the vDSO left in place, the tracer saw 0
wall-clock reads and 3 `getrandom` calls over 100 requests of the go service.
With it removed, it saw 748 and 70. A control that only intercepts system calls
therefore sees neither the clock nor random bytes on this kernel unless it also
removes the vDSO. The go/vdso canary confirms that the replay differs then.

Monotonic clock reads are not controlled: 4,568 per 100 requests for go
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

- The timings come from one run on battery with other VMs active. They are
  provisional.
- A database recorded and replayed at the wire level instead of a real database
  reset to empty. The control replays still run real PostgreSQL, whose own
  random key data (`K`) differs.
- Inbound ordering control at 16 clients without serialising. No method here
  reproduces concurrent interleaving, so `control-serial` is the only
  ordering-controlled row, and it gives up concurrency to get there.
- `results/examples/recordings-control-c1.tar.gz` holds the control recordings
  at 1 client for inspection. It is not used by any check.
