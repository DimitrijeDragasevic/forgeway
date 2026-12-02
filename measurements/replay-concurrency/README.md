# Replay-concurrency: the Go startup differences and replay with 16 requests in flight

Plan: [docs/plans/fork-replay-measurements.md](../../docs/plans/fork-replay-measurements.md),
slice 8. It builds on slice 3,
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

Slice 3's order service and pricing stand-in, copied into `src/` with these
switches added and nothing else changed:

- `src/go/cmd/service`: with `RC_LOCK_STARTUP=1` the service holds the loop
  that opens its 16 database connections on one OS thread
  (`runtime.LockOSThread`).
- `src/py/service.py`: with `RC_WAREHOUSE=system` the warehouse is drawn with
  `random.SystemRandom` (`os.urandom`, so `getrandom`) instead of
  `random.choice` (one Mersenne Twister shared by every thread, seeded once at
  start).
- `src/py/service.py`: with `RC_INFLIGHT_OUT=path` the service counts the
  requests it is handling at once (under a lock, reading no clock or random
  source) and writes the largest count to `path` when it stops (Job 2).

The request mix is slice 3's identity load (`requests_file` in `vm/bench.py`,
seed 20261124): 70% create, 20% recent orders, 10% totals.

## Method

### Job 1: where the Go startup differences come from

Why the order can differ: lib/pq v1.10.9 keeps a connection's options in a
Go map and iterates it twice for each connection (`conn.go`):
`Connector.open` copies the options into a new map, and `startup` writes the
parameters in the order it iterates the copy. A Go map iteration starts at an
offset drawn with `runtime.rand`, which draws from the ChaCha8 state of the M
(runtime thread) the goroutine runs on. In a map of at most 8 entries (one
group) the entries sit in insertion order and the offset alone sets the
iteration order, so the order on the wire is the original order rotated by
the two draws together. Each M is seeded from the process's seed, which the
runtime takes from `AT_RANDOM`, in the order the Ms are created. So with
`AT_RANDOM` replayed, a startup message can still come out in another order
when either draw is made on another M than in the recording, or on the same M
with its generator at another position, because it made another number of
draws before.

Between the two draws, `Connector.open` looks for `$HOME/.pgpass` (a
`newfstatat` system call) and then dials the database, where the goroutine
can block and resume on another M. So the tracer samples each connection at
two points:

- **P**, the stat of the `.pgpass` path: after the copy's draw, with no
  system call between them, and before the dial;
- **S**, the write of the startup message: after the second draw, with no
  system call between them.

Between a draw and its sample the goroutine can still park in one way: an
allocation that starts a garbage-collection cycle (which waits for its mark
workers) or that is made to assist one. It could then resume on another M,
which no sample would show. So every startup run sets `GOGC=off` (with the
default memory limit, no cycle starts) and `GODEBUG=gctrace=1`, and the
check requires both settings and no GC cycle in the service's output. This is
the one runtime condition that differs from slice 3's startup.

A sample is the goroutine (register x28, where the Go runtime keeps it on
arm64), the id of its M and that M's generator state (seed, position,
counter), read at field offsets taken from the binary's DWARF data
(`src/go/cmd/goffsets`, written to `~/rc/bin/service-go.goff` at
provisioning). A connection's P sample is the one its goroutine took since
its previous S sample; the check below requires exactly one.

The 8-entry bound matters: with a 9th option the map leaves its single group,
and the order then also depends on the map's hash seed. The service's DSN
gives lib/pq 8 options (host, port and `extra_float_digits` set by
`NewConnector`; `dbname`, `sslmode` and `user` from the URL;
`client_encoding` and `datestyle`). A `PG*` environment variable or a password
from `.pgpass` would add one, so the bench starts the service with an
environment built from nothing (no `PG*` variable) and an empty home
directory, and checks both.

Each run is startup only: the service starts under the tracer behind the
boundary recorder (or its replay), opens its 16 connections, and is stopped as
soon as it listens. No request is sent. Three arms:

| arm | what runs |
|---|---|
| plain | slice 3's control: the tracer replays the clock, random bytes and `AT_RANDOM` |
| observed | plain, and the tracer also stops every `write` and `newfstatat` (`CTL_STARTUP`) to take the P and S samples |
| locked | observed, with `RC_LOCK_STARTUP=1` |

A full run makes 40 recordings per arm and 25 replays of each, so 1,000
replays per arm; a quick run 2 recordings and 3 replays of each. The arms are
interleaved, so that no arm has a stretch of the run's time to itself: round
*i* makes recording *i* of each arm, then its replays with the arms taking
turns run by run, and the arm that goes first moves on by one every round
(`startup_schedule` in `vm/analysis.py`).

The replays of one recording are not independent: a recording that caught an
uncommon startup order is seldom repeated by any of its replays. So the rate
an arm reports is the share of its recordings with at least one differing
replay, with a 95% Wilson score interval over the recordings, not the replays.
The differing replays per recording and the labels are reported beside it.

The startup messages compared are the ones the database proxy received
(`pg.jsonl`), in connection order. The service opens its connections one after
another, so connection order is write order. A replay differs from its
recording when any of its 16 messages differs. Each differing connection of
an observed replay gets a source, from its samples against the recording's:

- **thread**: the M differs at P or at S (a draw came from another M's
  generator);
- **draws**: the M is the same at both points and the generator state
  differs at P or at S (the same M, at another position of its stream). This
  does not rule out scheduling: an M that starts a thread draws twice from
  its own generator to seed the new M (`mrandinit`, `runtime/rand.go`), so an
  M that started a different number of threads before the draw also shows as
  draws;
- **none**: all the samples are the same, or one is missing.

Each differing replay then gets exactly one label:

- **thread** or **draws**: every differing connection has that source;
- **mixed**: both among its connections;
- **unattributed**: at least one differing connection has source none;
- **unobserved**: a replay of the plain arm, which takes no samples.

A state the same as recorded at a sample point means the draw before it was
the same, since nothing between the draw and the sample draws. So
*unattributed* means the samples contradict this account: the order differs
although both draws were made on the same M from the same position. The
account assumes the goroutine is not preempted between a draw and its sample;
a preemption there would put the draw on an M the sample does not show. Go
preempts a goroutine that has run for 10 ms since it was last scheduled. The
goroutine parks when the dial waits and at every read of a handshake, which
restarts that clock, but the time a ptrace stop holds its thread counts as running, so the
clock can be near its end when a draw is made, however short the stretch to
the sample. Nothing here measures how close it gets.

Per arm the summary also counts every connection by five features (the
order, and the M and the state at P and at S, each same, differs or, for a
sample, missing), so it shows how
often an M or state differs while the order does not. The plain arm gives the
rate without the observer: stopping every write and stat changes the
program's timing, and so possibly the rate. The locked arm tests whether
holding the loop on one thread removes the differences.

### Job 2: a log per load client, 16 requests in flight

Python service only (the Go control is not identical even with one request in
flight, slice 3). The load tool (`boundary load`) runs N clients; client c
sends the requests whose index is c mod N, in order, over one keep-alive
connection from local port `base + c`. The service serves each connection on
a thread of its own (`ThreadingHTTPServer`) and reports the most requests it
handled at once (`RC_INFLIGHT_OUT`, above). The preload (`src/ctl/preload.c`)
with `CTL_KEY=client` learns, at a thread's first `recv` on a socket whose
peer port is in `[base, base + N)`, which client the thread serves, and keys
every later clock and random read of that thread with it; replay answers a
keyed read from that client's own sequence. Reads of other threads stay in
the global sequence. The port base moves on by 36 with every load run and
never returns, so no run starts from a port an earlier run's connection may
still hold in `TIME_WAIT`; the ports stay below Linux's ephemeral range, which
leaves room for 632 load runs (a full run makes 208; `vm/bench.py:307-309`), and the bench fails past
that. Within a run, a client whose connection is closed reconnects from the
same port to the same service, so the same four-tuple: the bind succeeds
(`SO_REUSEADDR`), and whether the connect does is the kernel's choice; a
failed one is a load error, which fails the run's checks.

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
replays per arm); a quick run the same 1,000 requests, 1 recording and 2 replays
(In flight, under Checks, says why a quick load run is not shorter).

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
in `failures.json` if any fails. Each check below has an offline test in
`vm/test_analysis.py` that feeds it its bad case and shows the failure; the
values it checks come from the tracer, the preload and the service in the VM,
which no offline test runs (see the last section).

- **The recording is the one made**: the recording directory's hash, taken
  when it is made, must be unchanged just before and just after every replay
  of it.
- **The control held**: every replay reads no real clock value, no real
  random byte, opens no `/dev/(u)random`, reads nothing past the end of its
  log (the control would answer with zeros), and in the Go build replays
  `AT_RANDOM`. What a replay leaves unread of its log is reported per arm
  (`unread_wall`, `unread_random`), not checked: such a replay still answered
  every read it made from the log, and reading less is part of how it
  diverged.
- **Startup**: every Job 1 run shows 16 startup messages, each carrying
  exactly the 5 parameters lib/pq sends of those 8 options (`user`,
  `database`, `extra_float_digits`, `client_encoding`, `datestyle`), each
  once; the service ran
  with no `PG*` variable and no `.pgpass` in its home. In the observed and
  locked arms the tracer's k-th startup write is the proxy's k-th message,
  has exactly one P sample, and both samples carry a readable M and state. In
  the locked arm every sample of a run, at both points, is on one M.
- **Attribution**: every replay has exactly one label, `identical` for a
  replay that does not differ and one of the five others for one that does,
  and those add up to the differing replays.
- **Every recording replayed**: each Job 1 recording has at least one
  replay. One with none stays in the rate's denominator and fails the run,
  where left out it would shrink the denominator unseen.
- **In flight**: the largest number of requests outstanding at once must
  equal the arm's clients at both ends: at the load tool, from its send and
  answer times (one that ends when another starts does not overlap it), and
  at the service, from its own count. Fewer means the run did not have the
  concurrency it reports (at the client, or because the service took the
  requests one by one), more that a client sent two at a time.
  The two ends count different windows of the same request, and the service's is the shorter:
  - **Load tool** (`boundary load` records the times, and `max_in_flight` in `vm/analysis.py` counts them). Each client times a request from just before
    `Client.Do` to the end of reading the body. The window includes sending the request, the service reading
    and parsing its headers, and delivering and reading the reply. A client's first request also includes the
    connect, and the service's one accepting thread starting a thread for that connection. Later requests reuse
    the keep-alive connection and its thread.
  - **Service** (`service.py`, `counted`). A request counts from the start of `do_GET` or `do_POST`, after
    the request line and headers are parsed. The count goes down when the handler returns, after it has written
    the reply to the socket. The service cannot count more than 16: each client keeps one keep-alive connection
    and sends its next request only after reading the reply, and each connection has one thread.
  - **Why they can differ.** The service window sits inside the load tool's, so the service can only count
    fewer. It reaches 16 only if all 16 handlers run between entry and return at the same instant, while the
    load tool already counts a request still in transit at either end. The code allows any shortfall. Both
    quick runs that failed showed a shortfall of one. That needs only one request in transit while the other
    15 are in their handlers.
  - **Quick runs of 100 requests failed this check now and then.** It failed in 2 of the 4 quick runs not
    disturbed on purpose (below, under Results), each time with 15 at the service against 16 at the load tool.
    Those quick runs made 100 requests per load run. No output of the two that failed was kept. The final runs
    used the check unchanged, and it has not changed since.
  - **Run size.** Recordings with 16 clients in the three full runs that kept recordings (`responses.jsonl` in
    `recordings.tar.gz` of `results/`, `superseded/20261127-105111-job1-four-recordings/` and
    `rejected/20261127-104721-host-tests-beside-run/`) give these load-tool figures:
    - full runs, 1,000 requests: 854 to 928 separate spells with all 16 outstanding, 205 to 314 ms in all;
    - a passing quick run at 4237cf8, 100 requests: 33 to 58 spells, 14 to 20 ms in all. These come from that
      run's git-ignored `results-quick/` and are not committed.

    Each spell is a chance for the service to see 16, and a 100-request run has fewer than a fourteenth as many.
    In the `runs.jsonl` of the superseded and the first rejected run, and the `runs.jsonl.gz` of `results/` and
    of `rejected/20261127-133915-guest-upgrade-restarted-postgres/`, all 589 runs with 16 clients had 16 at
    both ends.
  - **Why 100 requests is too short.** A quick run has 9 load runs with 16 clients (3 arms, 1 recording and
    2 replays each). Half of the quick runs failing means about 7% of those load runs. If each spell reached 16
    at the service on its own with the same chance, a load run of about 45 spells failing 7% of the time gives
    each spell a miss rate of about 0.944 (0.944^45 is about 0.07). At about 890 spells, as in a full run, the
    same rate gives a failure about e^-51 of the time, which fits none of the 589 failing. The model is a
    reading of four quick runs, not a measurement; no run here tests it, nor whether other work on the host
    makes a miss more common. A quick run therefore makes load runs of a full run's 1,000 requests
    (`QUICK` in `vm/bench.py`) and fewer of them, with the check as strict as before.
- **Keyed**: a per-client arm must have made reads under every client's key
  (the preload records which keys it saw), and under no other. The global arm
  keys nothing by construction (the preload keys only with `CTL_KEY=client`),
  so it has no such check.
- **Recordings and replays of Job 2**: a recording has no load error and ends
  with one row per create; every replay has one response per request, none a
  transport error (599), and ends with one row per create answered 200; no
  replay has the real pricing service listening; every keyed-c1 replay is
  identical (responses and database), as slice 3's control was at one client.

The guest is guarded as well, by `bench.py` with functions of `vm/analysis.py` and their offline tests.
- **Start.** The bench refuses to start (exit 7) beside an apt or dpkg process, and when `pgrep` could not tell:
  any exit status other than 1 with no process listed or 0 with one listed (`package_jobs`).
- **End.** After the last run, or when a run fails, the bench compares three readings with those it took
  before the first run: the guest's boot id, PostgreSQL's start time and the SHA-256 of dpkg's package
  database. Any change fails the bench (exit 7), with one reason per change as the console's last line
  (`guest_changes`).
- **Provisioning.** `vm/provision.sh` stops and masks the guest's own upgrade units (`apt-daily.timer`,
  `apt-daily-upgrade.timer` and `unattended-upgrades.service`). It runs `dpkg --configure -a` to finish an
  upgrade left unconfigured, and fails unless `systemctl is-enabled` reports every unit masked
  (`unmasked_units`) and `dpkg --audit` lists nothing. It reads each unit's state on its own, so a unit
  systemctl does not know is named as having no state.
- **Around the bench.** `run.sh` also runs the shared guest check (`../lib/guest-quiet.sh`) just before the
  bench and just after it. That check compares dpkg's status hash, apt's `history.log` and `term.log`,
  `dpkg.log`, both unattended-upgrades logs, the stamps under `/var/lib/apt/periodic`, the invocation ids of
  `apt-daily.service` and `apt-daily-upgrade.service` and the journal of those two services, and the units'
  mask and timer states ([../lib/README.md](../lib/README.md#guest-quiet-no-automatic-package-job-under-a-measurement)
  has the details). A guest whose
  units are not masked, or that is running a package job, runs no bench (exit 11). A changed or unreadable
  state rejects the run, a quick one too (exit 12), and `host.txt` records the verdict.

## Results

The figures below come from `results/`, the full run on 2026-11-27 from 14:38:01 to 14:45:52 host time, at
commit ed903c5 with source hash `10773f60…776e0aa5`.

- **Outcome.** The bench exited 0 (`exit-status`), and every check passed: `failures.json` is empty, and
  `console.log` ends with "all checks passed".
- **Guest check.** This final ran with the units masked by `provision.sh` and `bench.py`'s own guard, but
  before `run.sh`'s shared guest check was added. A later audit of the guest's logs found no package job or
  package change in its window: clean.
- **Sources.** Each figure is from `summary.json` unless another file is named. Where a figure is a range, it is
  the `summary.json` triple: the lowest value, the middle one and the highest.
- **Time zone.** `host.txt` gives host times with no UTC offset. The offset, UTC+01:00, comes from a host-load
  sampler run outside the harness, whose timestamps carry it and whose log is not in `results/`. `console.log`
  gives the guest's times in UTC, an hour behind `host.txt`'s.
- **Source hash.** `results/` was made at commit ed903c5 under source hash `10773f60…776e0aa5`. Later commits
  changed the harness, so `results/` is of the run at `ed903c5` and not of today's tree. `fba4887` changed only the
  text of `REASON.txt` files under `rejected/`. `dd156b6` made exit 6's searches run in the C locale, over bytes, and
  cover names. `98a82ec` changed `run.sh`, `vm/bench.py` and `vm/analysis.py`: the start guard checks `pgrep`'s exit
  status, a Job 1 recording with no replay fails the run, an unattended upgrade cut off before its End-Date counts
  as installing nothing, and a quick load run makes a full run's 1,000 requests. `607b63d` makes `run.sh` take the
  guest's package state after provisioning and compare it after the bench (exit 11 for a guest not quiet at the
  start, exit 12 for a changed state) and fixes the unit-masking checks in `vm/provision.sh`. `228bb30` and the
  shared `lib/` changes (`48fc2f5`, `b5693ee`, `d787b01`, `7804c60`, `e58351d`) change the guest-quiet helper and
  the census helper that `run.sh` calls. The source hash then covered the
  `REASON.txt` files, and it covers `run.sh` and `test/exits.sh`; since a later commit it leaves out
  `rejected/` and `superseded/`. `git log ed903c5..HEAD -- measurements/replay-concurrency` lists every commit
  since the final. The source hash of the current tree therefore differs from the recorded one.

### Earlier runs

None of these gives a figure here.

- **Superseded.** The full run at commit 68db571, from 10:51:11 to 10:54:20, passed every check. Its output is
  kept unchanged in `superseded/20261127-105111-job1-four-recordings/`, with the reason in `REASON.txt`: its Job
  1 made 4 recordings per arm and ran the arms in blocks, which is not enough to measure a rate per arm.
- **Rejected beside host tests.** The full run before it, at the same commit from 10:47:21 to 10:50:14, also
  passed every check. It is kept in `rejected/20261127-104721-host-tests-beside-run/`, with the reason in
  `REASON.txt`: another measurement's offline test suites ran on the host during it.

The harness changed after the superseded run, in these ways:

- Job 1 makes 40 recordings per arm, with the arms interleaved, and reports the share of recordings with a
  differing replay with its Wilson interval (Method).
- The bench writes its runs compressed, as `runs.jsonl.gz`, where that run wrote `runs.jsonl`.
- `run.sh`'s exit-6 search opens every `.gz`, not only every `.tar.gz`, so it searches `runs.jsonl.gz` too.
- The guest's own upgrades are off and the bench guards the guest (Method, Checks). `versions.txt` lists
  each unattended upgrade the guest has made, with the packages it planned and installed. It also lists the
  units' states and `provision.sh`'s notes of any `dpkg --configure -a` that finished something.

This harness had two quick runs at commit 740bb20, with source hash `afa5bbb0…5818cc`. A quick run writes the
git-ignored `results-quick/`.
- **The first quick.** It ran from 13:23:47 to 13:24:04 and exited 1, with one failed check.
  - The recording of keyed-c16 had at most 15 requests in flight at the service, against the 16 claimed.
  - The load tool's own send and answer times gave 16 at once for that recording.
  - Both of that recording's replays, and every other run with 16 clients, had 16 at both ends.
- **The rerun.** It ran unchanged from 13:25:47 to 13:26:05. It exited 0 with every check passed, and every run
  with 16 clients had 16 in flight at both ends.

Offline tests of other measurements may have run on the same host beside the first quick. Nothing in its
output records them.

The first full run of this harness failed. It ran at commit 431d293 from 13:39:15 to 13:46:18 and exited 7. Its
output is in `rejected/20261127-133915-guest-upgrade-restarted-postgres/`, with the reason in `REASON.txt`.
- **What happened.** Job 1 finished. During Job 2, Ubuntu's `apt-daily-upgrade` timer in the guest started an
  unattended upgrade, and the upgrade restarted PostgreSQL. The bench failed on its next connection.
- **What it left.** Stopping the VM cut the upgrade short, so the guest kept only part of it: the
  `versions.txt` of each later run lists at most 30 of the 52 packages it planned as installed. That count is
  an upper bound: those runs counted an entry of apt's history cut off before its `End-Date` as installed,
  where `vm/analysis.py` now counts it as installing nothing. No package was left
  half-configured. The next provisioning's `dpkg --audit` listed nothing, so its `dpkg --configure -a` had
  nothing to finish and wrote no provision note. The guest keeps that partial upgrade.
- **Earlier figures.** The superseded run's Job 2 ran on the guest's packages from before that upgrade. Its
  figures are not compared with this run's.

The guest's upgrade units were then masked and the guard added. Three quick runs at commit 4237cf8 followed.
They have the same source hash as `results/`, since ed903c5 changed only this README.
- **The quick.** It ran from 14:02:48 to 14:03:19 and exited 1, with one failed check: a replay of global-c16
  had at most 15 requests in flight at the service, against the 16 claimed. Its log showed the three units
  masked, no provision note, and the guard's readings the same at start and end.
- **Two runs to test the guard.** Each restarted PostgreSQL in the guest during a quick run.
  - In the first, the restart came after the bench had ended. The run exited 0 with every check passed. Its
    output is the current `results-quick/`.
  - In the second, the restart came one second after the bench's first readings. The run exited 7, and the
    console's last line was the guard's reason: "PostgreSQL restarted during the run (or does not answer at its
    end)". Afterwards `dpkg --audit` listed nothing, and no package was in a state other than installed.
  - The output of both is kept outside the repository.

Of these runs, the four quick runs not disturbed on purpose (both at 740bb20, the quick at 4237cf8 and the
first guard test, whose restart came after its bench) failed the in-flight check twice. No output of the two
that failed was kept (Checks, In flight).

### Job 1: where the Go startup differences come from

Per arm, of 40 recordings and their 1,000 replays:

| arm | recordings with a differing replay | 95% Wilson interval | differing replays | labels of the differing replays |
|---|---|---|---|---|
| plain | 38 | 0.835 to 0.986 | 208 | unobserved 208 |
| observed | 37 | 0.801 to 0.974 | 168 | draws 163, thread 5 |
| locked | 35 | 0.739 to 0.945 | 102 | draws 102 |

Differing replays of each recording's 25 (`per_recording`):

| arm | rec0 to rec9 | rec10 to rec19 | rec20 to rec29 | rec30 to rec39 |
|---|---|---|---|---|
| plain | 1, 6, 5, 3, 1, 4, 2, 4, 2, 2 | 1, 0, 1, 2, 4, 6, 2, 6, 3, 25 | 4, 2, 2, 3, 23, 0, 1, 5, 2, 4 | 25, 2, 1, 23, 2, 1, 3, 2, 21, 2 |
| observed | 24, 3, 2, 0, 3, 2, 2, 1, 25, 1 | 3, 1, 4, 5, 4, 1, 4, 4, 0, 3 | 1, 3, 1, 2, 2, 1, 22, 2, 2, 3 | 6, 3, 3, 5, 6, 3, 5, 2, 4, 0 |
| locked | 1, 3, 6, 0, 2, 5, 2, 2, 1, 1 | 0, 1, 1, 4, 3, 3, 2, 2, 0, 3 | 2, 0, 2, 2, 3, 4, 4, 1, 2, 2 | 2, 5, 1, 1, 2, 2, 0, 21, 1, 3 |

- **Nearly every recording has a differing replay, in every arm.** The three intervals overlap, so this run does
  not tell the arms apart by that share. The share sits near its ceiling: outside the clustered recordings
  (below) about 10% of replays differ, and if each replay differed independently with that chance, about 0.93
  of recordings with 25 replays would have one, in any arm. A difference between arms as large as 208 against
  102 differing replays cannot show in that share. The replay counts are the comparison between arms worth
  reading, and they are not tested for significance either.
- **The counts of differing replays cluster by recording.** A few recordings have 21 to 25 differing replays,
  and the rest 0 to 6 each. In `runs.jsonl.gz`, the differing replays of each such recording sent one and the
  same alternative sequence of orders, with two exceptions (plain rec30: 24 of 25; locked rec37: 20 of 21).

  | arm | recordings with 21 or more | their differing replays | the other recordings' differing replays |
  |---|---|---|---|
  | plain | 5 | 117 | 91 in 35 |
  | observed | 3 | 71 | 97 in 37 |
  | locked | 1 | 21 | 81 in 39 |

  So the difference between the arms comes mostly from these clustered recordings, each of which caught a
  startup order that its replays seldom repeat: they hold 117 differing replays in plain, 71 in observed and 21
  in locked, while the other recordings hold 91, 97 and 81.
- **Every difference the observer saw has a source.** No replay was labelled mixed or unattributed. In each
  differing connection of the observed and locked arms, the M or the generator state differs from the
  recording at P or at S, as Method's account says it must.
- **Almost all are draws**: the same M as recorded, with its generator at another position.
  - Every differing replay of the locked arm, and 163 of the observed arm's 168, is labelled draws. The other 5
    observed replays are labelled thread.
  - Of the observed arm's 2,052 differing connections, 2,000 were draws at both points.
  - The other 52 had another M: 49 at both points, and 3 at S only. All 52 fall in the 5 replays labelled thread,
    since no replay is mixed.
- **The lock does not remove the differences.** With the connection loop held on one OS thread, 35 of 40
  recordings still had a differing replay. All 1,263 differing connections were on the recorded M at both
  points, with its generator at another position.
- **Each arm's replays sent their parameters in 5 distinct orders.** No replay left a clock value or random byte
  of its log unread.
- **Another draw does not always give another order.** These connections kept the recorded order although a
  state differed:

  | arm | connections, M as recorded | connections, M differs |
  |---|---|---|
  | observed | 608 | 27 (26 at both points, 1 at S only) |
  | locked | 328 | none |

### Job 2: a log per load client, 16 requests in flight

| arm | identical replays (of 50) | differing responses per replay (of 1,000) | creates identical but for `seq` (of 35,600) | databases identical but for `seq` (of 50) | most in flight, load tool / service |
|---|---|---|---|---|---|
| keyed-c1 | 50 | 0, 0, 0 | 35,600 | 50 (50 identical whole) | 1 / 1 |
| global-c16 | 0 | 996, 998, 999 | 45 | 0 | 16 / 16 |
| keyed-c16 | 0 | 989, 996, 999 | 7,659 | 0 | 16 / 16 |
| keyed-c16-system | 0 | 979, 987, 997 | 35,600 | 50 | 16 / 16 |

All 52 runs of each arm with 16 clients had 16 in flight at both ends (`runs.jsonl.gz`). No response's status
differed from the recording in any arm. Each replay made 1,000 requests: 712 creates, 199 recent-order reads
and 89 totals reads (`requests_file` in `vm/bench.py`, seed 20261124).

- **One global log at 16 in flight (global-c16)** hands recorded values to other requests. Across the 35,600
  creates:

  | field | creates in which it differs |
  |---|---|
  | `seq` | moved in 35,066 |
  | `order_id` | moved in 35,056 |
  | `quote_id` | moved in 34,862 |
  | `quoted_at` | moved in 34,862 |
  | `unit_cents` | moved in 34,821 |
  | `total_cents` | new in 20,873, moved in 13,948 |
  | `created_at` | new in 20,741, moved in 14,607 |
  | `warehouse` | changed in 28,036 |

  `customer`, `item` and `qty` were the same in all of them.
- **A log per client (keyed-c16)** puts every field taken from the clock or from a read of random bytes back
  where it was recorded.
  `order_id`, `quote_id`, `unit_cents`, `total_cents`, `created_at` and `quoted_at` were the same in all 35,600
  creates. Only two fields still differ:
  - `seq` moved in 35,094;
  - `warehouse` changed in 27,941. That is the value `random.choice` draws from the one Mersenne Twister every
    thread shares, which the per-client log does not reach.
- **With the warehouse from `random.SystemRandom` (keyed-c16-system):**
  - Every create was identical but for `seq` (moved in 35,047).
  - Every one of the 50 databases was identical to its recording as a set of rows without `seq`.
  - Still, no replay was identical. Over the 50 replays these reads differed:
    - 9,873 of the 9,950 recent-order reads;
    - all 4,450 totals reads.

    Both reads depend on the order in which the 16 clients' inserts reach the database. That this order causes
    the differences is inferred from it; the comparison does not classify the cause. The other two arms at 16
    clients differed in nearly as many: 9,869 and 4,449 in global-c16, 9,863 and 4,450 in keyed-c16.
- **The keyed reads.** A load run made these reads under the client keys:
  - keyed-c1 and keyed-c16: 2,424 each;
  - keyed-c16-system: 3,515 to 3,559, which includes the `getrandom` reads that `SystemRandom` adds.

### Run conditions

- **Code** (`host.txt`): commit ed903c5, 0 uncommitted changes, and the source hash `10773f60…776e0aa5`. The
  guest's hash was the same before and after the bench. The census helper the run used has SHA-256
  `4a788abc…`.
- **Software** (`versions.txt`): Ubuntu 26.04.1, Linux 7.0.0-38, Go 1.26.8, Python 3.14.4, PostgreSQL 18.6.
  The guest's UTC offset was +0000.
- **The guest** (`versions.txt`, `console.log`):
  - `systemctl is-enabled` reported all three upgrade units masked, and `provision.sh` wrote no notes.
  - The one unattended upgrade listed is the one the failed run's VM stop cut short: started 2026-11-27 12:45:17
    UTC, 52 packages planned, at most 30 installed (above).
  - The guard's three readings were the same at the bench's start and end: boot id `0efffa3f…`, PostgreSQL
    started at 13:37:56 UTC, and dpkg's database with SHA-256 `ddd01f2c…`.
- **Power and sleep** (`host.txt`): mains power at start and end, and no host sleep. The battery read 93% at
  the start and 89% at the end, both times on AC and not charging.
  - The host was on battery before the run. The run started only after 300 s of continuous mains power, from
    14:32:50 to 14:37:51. That is from the power samples of a wrapper run outside the harness that started
    `run.sh`, whose log is not in `results/`.
- **Lima** (`host.txt`): no Lima machine other than this slice's was running at start or end.
- **Census** (`host.txt`): the verdict was pass.
  - 33 samples, none failed.
  - 3 other virtual machines, all running at the start, and none new.
  - The others together used at most 0.113 core (14:38:02 to 14:38:18), against the 0.25 core limit, and 0.097
    core on average over 480 s.
- **Swap**, from two readings of `sysctl vm.swapusage` just before and just after the run, taken outside the
  harness and not in `results/`: 25,034.06 MiB used of 26,624.00 MiB before, and 25,002.06 MiB after.
- **Host load**, from a host-load sampler run outside the harness every 15 s, whose log is not in `results/`.

  | window | samples | 1-minute min | 1-minute median | 1-minute max |
  |---|---|---|---|---|
  | the mains wait (14:32:50 to 14:37:51) | 20 | 4.09 | 5.02 | 6.99 |
  | the run (14:38:01 to 14:45:52) | 31 | 3.87 | 4.96 | 5.90 |

  - The run's first sample gives a 15-minute average of 4.89, and its highest 1-minute average came at 14:39:58,
    during Job 1.
  - These figures include the run's own load. Its VM used, in the census intervals wholly inside each stretch
    (`console.log` logs each round and arm as it ends):
    - 1.11 to 1.18 cores during Job 1, which ended at 14:43:06;
    - 1.09 and 1.18 cores during the one-client work of keyed-c1, 14:43:06 to 14:43:46;
    - 1.43 to 1.51 cores during the 16-client arms, 14:43:46 to 14:45:43;
    - 1.08 cores in the interval spanning the end of Job 1, and 0.75 core in the last interval, 14:45:35 to
      14:45:52, in which the bench finished.
  - The census counts only the other virtual machines. These results cannot split the rest of the host's work
    from the run's own.

## How to run

```
measurements/replay-concurrency/run.sh --quick   # every arm of both jobs, a few runs each -> results-quick/ (git-ignored)
measurements/replay-concurrency/run.sh           # the full run -> results/
measurements/replay-concurrency/test.sh          # offline tests, no VM, about a minute
```

`run.sh` creates the Lima VM `mf-replay-concurrency` (Ubuntu 26.04 arm64,
`vz`, 4 CPUs, 4 GiB, no mounts) on first use and reuses it after. It copies
the tracked files of this directory except `results/`, `rejected/`,
`superseded/` and `README.md` into `~/rc/code` over `limactl shell`, checks
that the copies hash to the same SHA-256 as on the host (the source hash
covers the same files: the README and the three directories of kept output
are not run, so a change to them leaves the hash as it was), provisions and builds inside the VM
(`vm/provision.sh`), runs `vm/bench.py` detached there, checks the hash again,
copies the output back and stops the VM. Nothing is installed on the host,
which is kept awake with `caffeinate`. Lima gives the guest the host's time
zone, and PostgreSQL reports its zone to every client, which the recordings
keep, so `vm/provision.sh` sets the guest and PostgreSQL to UTC on every run,
and `bench.py` stops with exit 7 before any run if either is not UTC.

A full run needs mains power, no uncommitted change in this directory, in
the census helper `../lib/vm-census.sh` or in the guest-quiet helper
`../lib/guest-quiet.sh` and `../lib/guest-quiet.py`, and a first census sample of the
host's virtual machines that succeeds, and is refused otherwise (exit 2, before
the VM is touched). Any run is refused the same way when `limactl list` fails,
since it then cannot show whether the VM exists. The census
([`../lib/README.md`](../lib/README.md)) covers the Virtualization.framework
virtual machines on the host, Colima's and Docker Desktop's included: one
sample before the VM starts, one when the bench starts, one at each 15 s poll
and one at the end. A guest that is not quiet as the bench is to start (its
package jobs not masked, an apt or dpkg job running or unfinished) runs no
bench (exit 11). The output lands in `results.incoming/` and replaces
`results/` only if `pmset -g log` shows no host sleep during the run (exit 3),
the guest's package state is unchanged from the bench's start to its end and
could be read (exit 12, a quick run too; Checks), the bench finished within 2 hours (25 minutes for `--quick`; past that its
process group is stopped, exit 4), the code in the VM still hashes as on the
host (exit 5), the output was copied out of the VM in full (exit 8), the bench
finished (exit 7: it exited with a status other than 0 or 1, as `bench.py`
does with 7 on an uncaught error, or left no `summary.json`, which it writes
last), and nothing in it names the local user or the host's time zone, whole
or its city part alone, in any case (exit 6; a zone is recorded only as a UTC
offset, and a host in UTC has no zone name to look for; every `.gz` in it,
at any depth, is searched whole once decompressed, a `.tar.gz` with its member
headers (owner and member names), and one that cannot be read (`tar -tzf`, or
`gzip -t` for any other `.gz`) counts as naming them; `bench.py` writes its
archive with no owner name. An archive inside an archive is not opened, and
the bench writes none; the searches run in the C locale, since in a UTF-8
locale the host's grep finds no match on a line after a byte that is not valid
UTF-8, and every name is ASCII), and, in a full run, the census
found no virtual machine that was not running at the start, no sample interval
in which the other machines together passed its CPU limit, and no failed
sample (exit 9; a quick run records the census and is not judged by it). When
more than one fails, the first in that order is the exit status. Otherwise the
exit status is the bench's: 0, or 1 when a check failed. "Uncommitted change"
is what `git status` lists under this directory: changed and untracked files,
not ignored ones.

Output, in `results/`:

| file | what it holds |
|---|---|
| `host.txt` | start and end, the commit, uncommitted changes, the source hash and the VM's hash before and after, the guest package-state verdict, the census helper's hash, the guest-quiet helper's two hashes, power and Lima's machines at both ends, the census report with the other virtual machines unnamed, host sleeps |
| `versions.txt` | kernel, the guest's UTC offset, OS, Go, Python, psycopg2, PostgreSQL, glibc, gcc, the DWARF offsets the tracer used, the upgrade units' states, `provision.sh`'s notes, and each unattended upgrade the guest made (start, packages planned, of them installed) |
| `runs.jsonl.gz` | compressed with `gzip -n`, so the same runs give the same bytes; one line per run: arm, mode, recording, hashes, control counters and what a replay left unread; Job 1 the 16 startup messages, the service's environment names, Go runtime settings, GC cycles and home files, and the samples; Job 2 the load summary, requests in flight at both ends, how the requests were answered and the comparison with the recording |
| `summary.json` | per arm: Job 1 the recordings with a differing replay and their 95% Wilson interval, the labels, the connection counts by feature, differing replays per recording, distinct parameter orders and unread values; Job 2 the comparison totals and ranges, requests in flight and unread values. Written last |
| `failures.json` | the failed checks (empty when none) |
| `recordings.tar.gz` | every recording |
| `console.log`, `exit-status` | the bench's output and exit status |

`python3 -I vm/analysis.py results/runs.jsonl.gz` prints the summary again
from the runs alone: `summary.json` less its `parameters`.

`test.sh` runs `vm/test_analysis.py`, `test/exits.sh`, `test/pipe-guard.sh`,
`test/provision-units.sh` and the tests of the census and guest-quiet helpers
`run.sh` uses (`../lib/test-vm-census.sh`, `../lib/test-guest-quiet.py`).
Besides the checks, `vm/test_analysis.py` runs `bench.py`'s `main()` with
every call that reaches the guest replaced (a stand-in `psycopg2`, since the
real one is in the VM only): an apt or dpkg process or a `pgrep` that could
not tell stops it before any run, and a guest changed under the bench fails
it whether its runs ended or raised. It also holds a quick load run to a full
run's 1,000 requests.
`test/provision-units.sh` runs `vm/provision.sh`'s masking with stand-ins for
`sudo`, `systemctl`, `dpkg` and `apt-get`: a unit systemctl does not know is
named as having no state, and a failed mask stops provisioning with
systemctl's error shown.
`test/pipe-guard.sh` fails if a shell script of the slice pipes a command into
`grep -q`, which can end the writer with SIGPIPE and, under `pipefail`, fail
the pipeline although the match was found. `test/exits.sh` runs the
host side of `run.sh` without a VM, through `RC_TEST_*` variables, on a copy of
this directory and `../lib` committed in a throwaway repository, with a
stand-in `limactl` that only lists, stand-ins for the `ps`, `lsof` and `footprint` the
census reads, and the guest stand-ins of `../lib/guest-quiet-standins/` for
each arm's guest; `run.sh` refuses to start (exit 2) if any of the variables is
set without `RC_TEST_VM`. It proves each exit status above against a control
that differs only in that condition, that an accepted full run's
`host.txt` names the commit and the hash, that a change under `rejected/` or
`superseded/` neither changes the hash nor is copied in, that a VM which `limactl list`
names before it dies of SIGPIPE is found, not created again, that exit 6
finds the local user after a byte that is not valid UTF-8 under a UTF-8
locale, in a file and in a `.gz`, and that a run
stopped by SIGTERM while a census sample is in progress leaves no process of
that sample behind.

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
- A preemption between a map draw and its sample (see Job 1). The labels
  assume none, and nothing here detects one or bounds how often it happens;
  one would show as a wrong thread or draws source, or as unattributed.
- The C and Go sources offline. They build only in the VM, so the tracer's P
  and S samples, the preload's record of the keys it saw and the service's
  in-flight count are exercised only by a run in the VM; the offline tests
  feed the checks stand-in values for them.
- The hash check before the bench (exit 5 before anything runs) is exercised
  only in the VM; `test/exits.sh` covers the check after the bench.
- A user name or zone name inside an archive inside an archive (exit 6 opens
  one level), or encoded: the recordings keep database and downstream messages
  in base64, which exit 6 does not decode. That PostgreSQL reports its zone as
  UTC rests on `bench.py`'s refusal to start otherwise.
- Setting the guest and PostgreSQL to UTC is exercised only in the VM; the
  offline tests cover the check `bench.py` makes of it.
- Masking the guest's upgrade units, and the readings the guest guards compare
  (boot id, PostgreSQL's start time, dpkg's database, apt's and
  unattended-upgrades' logs, the journal), are exercised only in the VM; the
  offline tests cover the decisions made from them, with stand-ins. A package job
  started by anything other than those units, such as PackageKit, is seen only
  if it changes dpkg's database or restarts PostgreSQL during the run, or runs
  as apt or dpkg at its start.
- Whether a reconnect within a load run succeeds while its four-tuple is in
  `TIME_WAIT`: the kernel decides, and a failure shows only as a load error.
