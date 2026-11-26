# Replay-concurrency: the Go startup differences and replay with 16 requests in flight

Plan: [docs/plans/fork-replay-measurements.md](../../docs/plans/fork-replay-measurements.md),
follow-up "Exact replay for Go and under concurrency". It builds on slice 3,
[record-replay](../record-replay/README.md), whose subject and controls it
reuses.

## Question

Two questions that slice 3 left open:

1. **Go startup.** With the 16 `AT_RANDOM` bytes replayed, the Go service
   still sent its database startup parameters in another order than recorded
   in about 5 of 100 control replays. Where does each of those differences
   come from?
2. **16 requests in flight.** Slice 3's control gave identical replays of the
   Python service only with one request in flight. With 16, its single log in
   global order hands the n-th recorded clock value or random byte to
   whichever request reads n-th. Does a log kept per load client give
   identical replays at 16 in flight, and which differences are left?

## Subject

Slice 3's order service and pricing stand-in, copied into `src/` with two
switches added and nothing else changed:

- `src/go/cmd/service`: with `RC_LOCK_STARTUP=1` the service holds the loop
  that opens its 16 database connections on one OS thread
  (`runtime.LockOSThread`).
- `src/py/service.py`: with `RC_WAREHOUSE=system` the warehouse is drawn with
  `random.SystemRandom` (`os.urandom`, so `getrandom`) instead of
  `random.choice` (one Mersenne Twister shared by every thread, seeded once at
  start).

The request mix is slice 3's identity load (`requests_file` in `vm/bench.py`,
seed 20261124): 70% create, 20% recent orders, 10% totals.

## Method

### Job 1: where the Go startup differences come from

Why the order can differ: lib/pq builds each startup message by iterating a
Go map, and a Go map iteration starts at an offset drawn with `runtime.rand`,
which draws from the ChaCha8 state of the M (runtime thread) the goroutine is
running on. Each M is seeded from the process's seed, which the runtime takes
from `AT_RANDOM`, in the order the Ms are created. So with `AT_RANDOM`
replayed, a startup message can still come out in another order when it is
built on another M than in the recording (**thread**), or on the same M with
that M's generator at another position, because it made another number of
draws before (**draws**).

Each run is startup only: the service starts under the tracer behind the
boundary recorder (or its replay), opens its 16 connections, and is stopped as
soon as it listens. No request is sent. Three arms:

| arm | what runs |
|---|---|
| plain | slice 3's control: the tracer replays the clock, random bytes and `AT_RANDOM` |
| observed | plain, and the tracer also stops every `write` (`CTL_STARTUP`); for each one that carries a whole startup message it logs the M's id and its generator state (seed, position, counter), read from the goroutine through register x28 at field offsets taken from the binary's DWARF data (`src/go/cmd/goffsets`, written to `~/rc/bin/service-go.goff` at provisioning) |
| locked | observed, with `RC_LOCK_STARTUP=1` |

A full run makes 4 recordings per arm and 25 replays of each, so 100 replays
per arm; a quick run 1 recording and 3 replays.

The startup messages compared are the ones the database proxy received
(`pg.jsonl`), in connection order. The service opens its connections one after
another, so connection order is write order. A replay differs from its
recording when any of its 16 messages differs. Each differing replay gets
exactly one label:

- **thread**: every differing connection was written from another M;
- **draws**: every differing connection was written from the same M, with
  its generator in another state;
- **mixed**: both of the above among its connections;
- **unattributed**: at least one differing connection with the same M and
  the same state, or a replay of the plain arm, which observes nothing.

Per arm the summary also counts every connection by three yes/no features
(order, M, state each the same as recorded or not), so it shows how often the
M or state differs while the order does not. The plain arm gives the rate
without the observer: stopping every write changes the program's timing, and
so possibly the rate. The locked arm tests whether holding the loop on one
thread removes the differences.

The M and state are read at the write, not at the map iteration a few
statements before it. A goroutine moved to another M between the two would be
labelled by the wrong M; nothing between them blocks, but the scheduler may
still preempt it there.

### Job 2: a log per load client, 16 requests in flight

Python service only (the Go control is not identical even with one request in
flight, slice 3). The load tool (`boundary load`) runs N clients; client c
sends the requests whose index is c mod N, in order, over one keep-alive
connection from local port `base + c`. The service serves each connection on
a thread of its own (`ThreadingHTTPServer`). The preload (`src/ctl/preload.c`)
with `CTL_KEY=client` learns, at a thread's first `recv` on a socket whose
peer port is in `[base, base + N)`, which client the thread serves, and keys
every later clock and random read of that thread with it; replay answers a
keyed read from that client's own sequence. Reads of other threads stay in
the global sequence. The port base moves on with every run, so no run reuses
a port that may still be in `TIME_WAIT`.

| arm | log | clients | warehouse |
|---|---|---|---|
| keyed-c1 | per client | 1 | `random.choice` |
| global-c16 | global (slice 3's) | 16 | `random.choice` |
| keyed-c16 | per client | 16 | `random.choice` |
| keyed-c16-system | per client | 16 | `random.SystemRandom` |

Recording runs with pricing and the boundary recorder; replay with pricing
stopped and the recorder's mock answering the downstream calls. The service
talks to PostgreSQL directly, and the database is emptied before every run. A
full run makes 1,000 requests, 2 recordings per arm and 25 replays of each (50
replays per arm); a quick run 100 requests, 1 recording and 2 replays.

A replay is compared with its recording response by response and by the
final rows of the `orders` table. Each create field that differs is counted
as *moved* (the value was recorded for another request), *new* (not recorded)
or *changed* (a field with fewer than 50 distinct recorded values, where that
test means nothing). The summary also counts creates identical but for `seq`,
differing recent-order and totals reads, and databases identical as a set of
rows when `seq` is left out. With the per-client log, `seq`, the recent
orders and the totals still depend on the order in which the 16 clients'
inserts reach the database, which nothing here controls.

### Checks

`vm/analysis.py` holds every check; the bench exits 1 and lists the failures
in `failures.json` if any fails. Each one has an offline test in
`vm/test_analysis.py` that shows it catching its bad case.

- **The recording is the one made**: the recording directory's hash, taken
  when it is made, must be unchanged just before and just after every replay
  of it.
- **The control held**: every replay reads no real clock value, no real
  random byte, opens no `/dev/(u)random`, and in the Go build replays
  `AT_RANDOM`.
- **Startup**: every Job 1 run shows 16 startup messages. In the observed and
  locked arms the tracer's k-th observed write is the proxy's k-th message and
  carries a readable M and state. In the locked arm all 16 writes of a run
  come from one M.
- **Attribution**: every replay has exactly one label, `identical` for a
  replay that does not differ and one of the four source labels for one that
  does, and the source labels add up to the differing replays.
- **In flight**: the largest number of requests outstanding at once, from the
  load tool's send and answer times (one that ends when another starts does
  not overlap it), must equal the arm's clients: fewer means the run did not
  have the concurrency it reports, more that a client sent two at a time.
- **Keyed**: a per-client arm must have made reads under a client key, the
  global arm none.
- **Recordings and replays of Job 2**: a recording has no load error and ends
  with one row per create; no replay has the real pricing service listening;
  every keyed-c1 replay is identical (responses and database), as slice 3's
  control was at one client.

## How to run

```
measurements/replay-concurrency/run.sh --quick   # every arm of both jobs, a few runs each -> results-quick/ (git-ignored)
measurements/replay-concurrency/run.sh           # the full run -> results/
measurements/replay-concurrency/test.sh          # offline tests, no VM, about a minute
```

`run.sh` creates the Lima VM `mf-replay-concurrency` (Ubuntu 26.04 arm64,
`vz`, 4 CPUs, 4 GiB, no mounts) on first use and reuses it after. It copies
the tracked files of this directory except `results/` and `README.md` into
`~/rc/code` over `limactl shell`, checks that the copies hash to the same
SHA-256 as on the host, provisions and builds inside the VM
(`vm/provision.sh`), runs `vm/bench.py` detached there, checks the hash again,
copies the output back and stops the VM. Nothing is installed on the host,
which is kept awake with `caffeinate`.

A full run needs mains power and no uncommitted change in this directory,
and is refused otherwise (exit 2, before the VM is touched). The output lands
in `results.incoming/` and replaces `results/` only if `pmset -g log` shows no
host sleep during the run (exit 3), the bench finished within 2 hours (25
minutes for `--quick`; past that its process group is stopped, exit 4), the
code in the VM still hashes as on the host (exit 5), and nothing in it, archives
included, names the local user (exit 6). Otherwise the exit status is the
bench's: 0, or 1 when a check failed.

Output, in `results/`:

| file | what it holds |
|---|---|
| `host.txt` | start and end, the commit, uncommitted changes, the source hash and the VM's hash before and after, power and Lima's machines at both ends, host sleeps |
| `versions.txt` | kernel, OS, Go, Python, psycopg2, PostgreSQL, glibc, gcc, and the DWARF offsets the tracer used |
| `runs.jsonl` | one line per run: arm, mode, recording, hashes, control counters; Job 1 the 16 startup messages and the observations, Job 2 the load summary, requests in flight and the comparison with the recording |
| `summary.json` | per arm: Job 1 the labels, the connection counts by feature, differing replays per recording and distinct parameter orders; Job 2 the comparison totals and ranges |
| `failures.json` | the failed checks (empty when none) |
| `recordings.tar.gz` | every recording |
| `console.log`, `exit-status` | the bench's output and exit status |

`test.sh` runs `vm/test_analysis.py` and `test/exits.sh`. The latter runs the
host side of `run.sh` without a VM, through `RC_TEST_*` variables, on a copy of
this directory committed in a throwaway repository, with a stand-in `limactl`
that only lists; `run.sh` refuses to start (exit 2) if any of the variables is
set without `RC_TEST_VM`. It proves each exit status above against a control
that differs only in that condition, and that an accepted full run's
`host.txt` names the commit and the hash.

## What this does not cover

- The Go build under load. Job 2 is the Python build only.
- Timings. Nothing here is timed as a result; the observer and the lock change
  timing on purpose.
- Which goroutine or runtime path made the draws that put an M's generator at
  another position; Job 1 shows that it did, not why.
- Thread scheduling, and the order in which concurrent inserts reach the
  database.
- Whether a recorder outside this harness could key its log the same way: the
  per-client key is the load tool's source port, which only a harness
  controls. A real recorder would need another key, such as the connection or
  the request.
- The hash check before the bench (exit 5 before anything runs) and the C
  sources are exercised only in the VM; `test/exits.sh` covers the check
  after the bench.
