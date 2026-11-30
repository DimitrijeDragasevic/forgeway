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
measurements/record-replay/run.sh           # 5 timing repetitions, 5 recordings and 100 replays per cell, about 20 minutes -> results/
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
that its process group is stopped, exit 4). That stop reaches only the
bench's process group: processes that left it, such as PostgreSQL or a `runsc`
sandbox, keep running until `run.sh` stops the VM on exit. The sleep check
comes first, since a long host sleep also passes the limit. `results/host.txt`
records the run's start and end, the power source and `limactl list` at both
ends, which shows what ran beside it, and the code that made the run: the
commit, the number of uncommitted changes in this directory and in
`../lib/guest-quiet.sh` and `../lib/guest-quiet.py` (which run in every run),
one SHA-256 over the `sha256sum` lines of this directory's tracked files outside
`results/` and `README.md`, and the two helper files' own SHA-256s. A full run
with any of those changes uncommitted is refused before any VM is touched
(exit 2); a quick run is not, and records the count.

Before provisioning, `run.sh` masks Ubuntu's automatic package units in the
guest (`apt-daily.timer`, `apt-daily-upgrade.timer`,
`unattended-upgrades.service`) and waits out a package job that is still
running, with the shared helper `../lib/guest-quiet.sh`; a guest that cannot be
quieted, or is not quiet just before the bench, runs no bench (exit 11). Just
before the bench it takes the guest's package state (the dpkg status hash,
apt's and dpkg's logs, unattended-upgrades' logs, apt's periodic stamps, and
the runs of the two apt services) and compares it after the bench. A state
that changed or could not be read keeps the output in staging, a quick run's
too, and prints the reasons (exit 12, after the sleep and limit checks).
`host.txt` ends with the verdict line.

The output is committed, so before it is accepted `run.sh` searches every
staged file; the staged file names and link targets (each after a `/`, so a
first component such as a member's `home/...` counts as a path under
`/home/`; a name may hold a newline); the decompressed contents of each gzip file
(named `*.gz`, or starting with gzip's magic bytes; an empty file holds
nothing), such as the recordings archive; and, in each tar archive among
those and each one concatenated after it, its members' names, link targets
and contents, gzip files and tar archives in turn (up to 8 deep). It searches them for the local user name (Lima names the VM's user
after the host's), the host's LocalHostName, `/Users/`, `/home/`, the host's
time zone name (from `/etc/localtime`), each part of the zone after its region
(the city, and a three-part zone's middle part) as a whole word, also with
spaces for underscores, and the battery's id (`host.txt` keeps the battery's
name with the id removed). A zone that names no place, such as UTC, gives no
zone pattern, and the output may give a zone only as a UTC offset. A match
keeps the output in staging and lists each file under its pattern's number,
never the matched text. A check that did not run does the same (exit 13, after
the checks above): a name that cannot be read, a search that fails, a gzip
file that does not decompress in full (truncated, or with bytes after its end,
or a `*.gz` file that is not gzip) and a tar archive that does not unpack, each named by file only. Other archive
formats are not opened. The search runs in the C locale: in a UTF-8 locale the
host's grep finds no match on a line after a byte that is not valid UTF-8, and
every pattern is ASCII.

`results/summary.json` and `results/summary.md` can be regenerated only inside
the VM, with `python3 ~/rr/vm/bench.py --out ~/rr/out --summarize-only`, and
only while `~/rr/work` still holds that run's files: the baseline comparison
reads the response files there, which are not in `results/`, and the next run
overwrites them.

```
measurements/record-replay/test/exits.sh    # about four minutes, no VM
```

runs the host side of `run.sh` without a VM, through `RR_TEST_*` variables;
`run.sh` refuses to start (exit 2) if any of them is set without
`RR_TEST_VM`, so a stray one cannot switch off a real run's checks. It runs
`run.sh` from a committed copy of this directory and `../lib` in a scratch
repository, and proves the clean-tree refusal (exit 2, no bench) for a full
run with an uncommitted change in `vm/bench.py` and in `../lib/guest-quiet.py`,
against a quick run with the same change, which runs. The test
proves exit 3 for a host sleep inside the run, exit 4 for a bench past its
limit with its processes gone, exit 3 rather than 4 when both happen, each
with the output left in staging, and exit 2 before any VM is touched; the two
first against a control that differs only in that condition and exits 0.
Against the guest stand-ins of `../lib/guest-quiet-standins`, it proves that
the units are masked before the bench and the guest's state is compared after
it (exit 0, the unchanged verdict in `host.txt`), exit 11 with no bench run
when the units cannot be masked, and exit 12 with the output left in staging
when the packages change under a full run or an unattended upgrade under a
quick one. With a stand-in for the host's time zone, never the machine's, it
proves exit 13 for output that names the user, the host, a home path, the
zone or its city, or the battery's id, in a file, in a gzip file's decompressed
bytes and after a byte that is not UTF-8, each file listed under its pattern
only, while the same output's near misses (the city inside longer words, the
battery's name with its id removed) are listed under none; for a city with an
underscore written either way; for both later parts of a three-part zone; for
a link's target, a file's name, a gzip file inside a tar.gz, archive members
under `home/` and `Users/`, a gzip file in the second of two concatenated tars
and one whose name holds a newline; and, as a check that did not run, for a
zone, user name or host name that cannot be read (stand-ins), a failing search
(a grep stand-in), a truncated gzip file, one with bytes after its end, a
truncated one inside a tar.gz, a `*.gz` file that is not gzip and a tar that
does not unpack, while an empty `*.gz` file is not counted as unread. The shared helper's own tests are `../lib/test-guest-quiet.py`. It also runs `test/pipe_guard.py`,
which fails on any shell pipeline in this slice's `.sh` files whose last stage
stops reading early (among them `| grep -q`, `| grep -m`, `| head`, `| sed q`, `| awk exit`,
`| read`; the full list is in the docstring of `test/pipe_guard.py`): under `pipefail` such a pipeline fails with status 141 when the writer
is still writing after a match. The safe form is `out=$(cmd) && grep -q pat <<<"$out"`; a
line that is safe on purpose carries `# pipe-ok: <reason>`. It reads only `.sh`
files, so shell inside other files is not covered.

## Results

One full run, 2026-11-24 14:10-14:28 host time, on an Apple M4 Max (14 cores,
36 GiB, macOS 26.6.2, Lima 2.3.0) on mains power, with no host sleep in between
(`results/host.txt`). No other measurement VM was running at its start or end
(`limactl list` in `results/host.txt`); other activity on the host was not
controlled. Two Colima VMs and Docker Desktop's VM, started days before the run and not
restarted, were also running; the run's check covered only `mf-*` machines, and
their load was not recorded. The run predates the masking of the guest's automatic package jobs and the package-state check, so `results/host.txt` holds no guest verdict; a later read of the guest's apt logs, apt periodic stamps and dpkg log found no package job and no package change inside the run (clean). It was made from the tree committed as cae4746, which `results/` does not record. That `run.sh`
copied the bench's pid file into the output; `results/bench.pid` was deleted
by hand after the run. Later commits changed the harness, so `results/` is of the run at `cae4746` and not of today's tree. Among what they
changed are where `run.sh` writes the pid file, comments, the pipe handling and shellcheck warnings in `run.sh` and `vm/provision.sh` (`3c03136` and `3a5a024`, which also added `test/pipe_guard.py`), and the owner recorded in
`results/examples/recordings-control-c1.tar.gz`, which was repacked with owner
0 and no names, every file's content, mode and time unchanged. `0d7aa58` also replaced the battery's hardware id in `results/host.txt` with "id removed", and made `run.sh` drop the id before writing. `249ea2e` makes `run.sh` mask the guest's automatic package jobs and reject a run whose guest packages changed, and `afb697d` refuses a full run with uncommitted changes and records the commit and source hash. `b0a75d0`, `0dbd229` and `9020199` widened the scan of the output (host names, links, nested archives, every part of the zone, unreadable gzip files). The shared guest-quiet helper (`48fc2f5`, `d787b01`, `b5693ee`) changed under `run.sh`'s check. `git log cae4746..HEAD -- measurements/record-replay`
lists every commit since the final. Raw data:
`results/runs.jsonl` (one line per run, 1,278 runs, each
with its start and end time), condensed in `results/summary.json` and
`results/summary.md`. The table is `results/summary.md` verbatim:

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
before cannot be told apart from a method's own cost. Each block of one build
and client count starts with an untimed plain run (`phase: "block-start"`),
so no timed run is the first of its block. Over the 20 blocks, the first timed
run was among the two slowest of the five repetitions of its own method in 6,
against 8 expected by chance (two in five): no position effect shows. The controls' diagnostic trace is off
in every timing run. Recording and replay of one method ran back to back. All
timing runs took place between 14:10:42 and 14:13:56 host time.

Where the ranges over the 5 repetitions do not overlap, the data resolve a
difference:

- **py, 1 client**: recording costs about 40% of throughput. Baseline 2,602
  rps (2,229-2,662); boundary recording 1,531 (1,340-1,675), 41% less; control
  recording 1,570 (894-1,598), 40% less. p99 rises from 0.64 ms (0.62-0.94) to
  1.06 (0.90-1.45) for boundary, where the ranges overlap, and to 1.03
  (0.94-3.95) for control, resolved only at the edge (0.943 against 0.938 ms).
- **go, 1 client**: boundary recording 1,989 rps (1,846-2,076) against 3,459
  (3,092-3,655), 43% less; the control recording 1,442 (1,192-1,578), 58% less.
  p99 rises from 0.50 ms (0.49-0.59) to 0.80 (0.73-0.86) and 1.14 (0.94-1.59).
- **go, 16 clients**: boundary recording 10,168 rps (9,536-10,749) against
  17,385 (15,889-18,999), 42% less; the control recording 6,499 (5,688-7,530),
  63% less. p99 rises from 2.39 ms (2.03-2.60) to 3.43 (3.24-3.81) and 5.41
  (4.62-6.29).
- **py, 16 clients**: neither boundary (3,952 rps, 3,382-4,234) nor control
  (3,617, 2,787-4,060) is resolved from the baseline (3,785, 3,683-4,063), in
  throughput or in p99.
- **runsc** (no recording) is slower than baseline in all four combinations:
  py 1,424 and 1,833 rps against 2,602 and 3,785; go 2,052 and 6,347 against
  3,459 and 17,385 (41% to 63% less).
- Serialising the recording (control-serial) brings 16 clients down to about
  the 1-client rate: 1,587 rps for py and for go.

p99 is computed over 2,000 timed requests, so it is the 21st-slowest request.
The slowest single request in any timing run took 47.7 ms (`max_ms` in
`runs.jsonl`); 10 of 140 timing runs had one over 20 ms, none over 50 ms. One
repetition stands apart: the py control recording at 1 client with 894 rps
was slow as a whole, not through one request. It took 2.24 s (`wall_s`)
against 1.25 to 1.29 s in the other four, its median request 1.007 ms
(`p50_ms`) against 0.665 to 0.670, and its p99 3.95 ms; its slowest request,
47.7 ms, accounts for about 0.05 s of the difference. What slowed it is not in
the results.

### What made replays differ

These are the remaining sources of difference, from `results/summary.md` and
`results/summary.json` (`replay.<cell>.sources`). "n/100" is the number of
replays it occurred in; per-replay counts are summed over 100 replays and
divided by 100. 712 of the 1,000 requests create an order.

| source | where | frequency |
|---|---|---|
| wall clock (`created_at`) | boundary, both builds | 100/100 replays, all 712 created orders per replay |
| random identifier (`order_id`) | boundary, both builds | 100/100, all 712 per replay |
| random warehouse choice | boundary, both builds | 100/100, about 570 per replay; in the rest the replay drew the same one of five by chance (`warehouse_same`, median 140 to 144 against 142 expected) |
| ordering of 16 concurrent clients: the database sequence (`seq`), and which downstream quote went to which order (`quote_id`, `quoted_at`, `unit_cents`, `total_cents`) | every 16-client cell: boundary and control, both builds | 100/100; `seq` in 639 to 651 requests per replay, the quote fields in 460 to 634; masking does not hide it, so the masked rate is also 0/100 |
| py control at 16 clients: clock, identifier and warehouse values handed to the wrong request | py control, 16 clients | 100/100; `created_at` in 648 of 712 per replay (404 new, 244 reordered), `order_id` in 539 (all reordered), `warehouse` in 454 |
| go control: clock values and warehouse choice | go control at 1 client, 16 clients and serial | 100/100; `created_at` new in 42.9 per replay at 1 client (median 31.5, range 5-384) and 177.8 serial (median 55, range 11-571); 704 at 16 clients (642 new, 63 reordered); `warehouse` in about 570, the rate of chance |
| go control at 16 clients: random values to the wrong request | go control at 16 clients | 100/100; `order_id` reordered in 494.4 requests per replay (454-541), none new |
| database content | every cell that had a body difference | 100/100 in exactly those cells; py control at 1 client and py control-serial: 0/100 |
| go database startup packets: the same five parameters in another order | every go cell (outside the identity criterion, below) | boundary 100/100 at 1 and at 16 clients; control 5/100 at 1 client, 5/100 at 16, 6/100 serial |

**py control at 16 clients.** Both controls keep one log per kind of read,
in global order: the n-th read of the clock gets the n-th recorded value,
whichever thread makes it. With 16 handlers running, the n-th read is often
another request's than in the recording. `order_id` shows this: it differed
in 539 requests per replay, and every one of those values is a recorded
`order_id` of another request, none new. The trace shows that the
interleaving differs: the thread at a position matched in 177 of 1,778 clock
reads and 51 of 715 random reads (medians), with 17 threads, against every
position with 2 threads at 1 client and serialised. The warehouse follows
the same pattern: `random.choice` draws from one generator seeded once at
start (the 2,496-byte `getrandom` in the trace, which is CPython's seed
size), so the k-th draw goes to whichever request draws k-th.

**go control.** This tracer with a single global-order log did not give an
exact replay of the go service, at any client count. What the results show:

- At 1 client, the recordings hold 7,510 to 7,511 wall-clock reads and the
  replays make 7,510 to 7,512; each makes 712 `getrandom` calls. The thread
  at a position matches in only 1,604 of the clock reads and 149 of 712
  random reads (medians), over 4 to 6 threads (`trace` in `summary.json`).
  `order_id` never differed at 1 client or serialised: one `getrandom` call
  per request, in request order.
- `created_at` got a value that is not in the recording in 42.9 requests per
  replay at 1 client on average, but the spread is skewed: median 31.5,
  range 5 to 384. Up to 2 reads per replay ran past the end of the log and
  got time 0 (`wall_exhausted`).
- The warehouse matched the recorded one in 142 of 712 creates (median), the
  rate of chance (one in five, 142). With the 16 `AT_RANDOM` bytes left real
  (`CTL_ATRANDOM=pass`, 5 replays of each of the 5 recordings,
  `atrandom_experiment` in `summary.json`), it matched in 144 (125-160):
  replaying `AT_RANDOM` makes no measurable difference to the handlers' draws.
- On a single goroutine it does: `results/probes/atrandom.json` runs
  `src/go/cmd/randprobe` (32 draws of `rand.IntN(5)` on the main goroutine)
  under the tracer. With `AT_RANDOM` replayed, 3 of 3 replays printed the
  recorded draws; with it left real, 0 of 3 did.
- The order of the database startup parameters does depend on the replayed
  `AT_RANDOM` bytes. With them replayed, the startup packets matched the
  recording in 95 of 100 control replays at 1 client; with them left real, in
  0 of 25. Per recording:

  | recording | ordinary replays, startup matched | `AT_RANDOM` left real, startup matched |
  |---|---|---|
  | 0 | 18/20 | 0/5 |
  | 1 | 20/20 | 0/5 |
  | 2 | 19/20 | 0/5 |
  | 3 | 20/20 | 0/5 |
  | 4 | 18/20 | 0/5 |

  If leaving `AT_RANDOM` real made no difference, all 5 experiment replays of
  a recording would mismatch with chance (1 - p)^5, where p is that
  recording's ordinary match rate: at most 0.00001 here, so each recording
  tells the two cases apart on its own (`per_recording`, `can_tell` in
  `summary.json`). A recording whose ordinary replays rarely match could not,
  and is marked so. The boundary replays, where nothing is replayed, matched
  in 0 of 100 at either client count.

  The bytes are not all the order follows: with them replayed, 5 of 100
  replays at 1 client still sent the parameters in another order (5 at 16
  clients, 6 serialised), and what caused those is not known. The rate also
  varied between full runs: an earlier full run of the same `src/` (with an
  earlier `vm/bench.py`; it is not in `results/`) matched in 50, 93 and 54 of
  100 control replays at 1 client, 16 and serialised, against 95, 95 and 94
  here.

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
- The driver (lib/pq) takes the order of the startup parameters from iterating
  a Go map, whose iteration order comes from the runtime's randomness, which
  is how the `AT_RANDOM` bytes would reach it. This was not checked in the
  driver's source.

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
  replay are always even (at most 24 of 32), as a reordering of the same
  packets gives. They occurred in 100/100 boundary replays at 1 and at 16
  clients, and in 5, 5 and 6 of 100 control replays at 1 client, 16 and
  serial (the experiment above). This is a further source of difference on
  the service side.
- **Connection teardown** (`Terminate`): none of the 25 py recordings has any,
  and 468 of the 500 py replays have 16, the others none. go sends none in
  record or replay. `results/probes/terminate.json` points at the inbound
  proxy, in 5 runs per arm, alternating: py recorded through the inbound
  proxy, which still holds its connections to the service when the service is
  stopped, sent 0 `Terminate` on 16 database connections in all 5; recorded
  with the load sent straight to the service, whose client has closed its
  connections by then, it sent 16 in all 5. Why open inbound connections at
  exit stop psycopg2 from closing its database connections is a hypothesis:
  the service's handler threads are daemon threads, and with one still
  running the interpreter exits without finalising the pool.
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
- **Real sources**: outside the canaries, no control replay read the real
  clock or real random bytes, and none opened `/dev/urandom` (`checks` in
  `summary.json`, `ctl` per run in `runs.jsonl`); the 12 canary replays that
  let the clock or random bytes through read the real source by design, and
  with the vDSO kept the reads bypass the counters altogether. Pricing was not listening during any replay except the
  downstream canary.
- **Load and rows**: 0 load errors over 1,278 runs, and every run ended with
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
  and `created_at` at most in 384 (go) and 0 (py), so each canary's field
  tells it apart. The `AT_RANDOM` replays are an experiment, reported above,
  not a canary.

### vDSO on arm64

The VM's kernel (7.0, arm64) exports `__kernel_clock_gettime`,
`__kernel_gettimeofday` and `__kernel_getrandom` from the vDSO
(`results/probes/vdso.json`). With the vDSO left in place, the tracer saw 0
wall-clock reads and 4 `getrandom` calls over 100 requests of the go service.
With it removed, it saw 824 and 70. A control that only intercepts system calls
therefore sees neither the clock nor random bytes on this kernel unless it also
removes the vDSO. The go/vdso canary confirms that the replay differs then.

Monotonic clock reads are not controlled: 4,458 per 100 requests for go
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

- Whether the figures repeat. The timings come from one run of 5
  repetitions, and only the differences its ranges resolve are reported
  above. The identity side varies between runs too: the go control startup
  packets matched in 95 of 100 replays at 1 client here and in 50 of 100 in
  an earlier full run of the same `src/` (above).
- A database recorded and replayed at the wire level instead of a real database
  reset to empty. The control replays still run real PostgreSQL, whose own
  random key data (`K`) differs.
- Inbound ordering control at 16 clients without serialising. No method here
  reproduces concurrent interleaving, so `control-serial` is the only
  ordering-controlled row, and it gives up concurrency to get there.
- `results/examples/recordings-control-c1.tar.gz` holds the control recordings
  at 1 client for inspection. It is not used by any check.
- The masking and the guest's package readings are proven only against
  stand-ins; they run for real only in the VM. A change to the guest made by
  something other than apt and dpkg (a snap refresh, for example) is not seen.
