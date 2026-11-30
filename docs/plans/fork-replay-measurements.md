# Fork and replay measurements

Status: every slice is measured and the index is written. This file says what is measured and how; results live in `measurements/`, and the status table at the end says the state of each slice.

The product plan (`product-plan.md`, section 3.1) builds on three capabilities: fork a running system with its data, replay recorded traffic exactly, and show a measured before and after on every change. None of them has been measured by us. Every number in the research reports is published by a vendor or a project. These measurements replace those numbers with our own, on one machine, with scripts anyone can re-run.

## Questions

1. How fast can a database with data be forked, and what does a fork cost in disk and write speed?
2. How fast can a running service be restored from a snapshot compared with a cold start, and does it keep its state?
3. What does recording everything a service takes from outside cost, and how often does a replay give exactly the same result?
4. Does a browser render the same page identically on every run, and which controls make it do so?
5. Do the answers to the first four hold on a real application with real data?

## Rules for every slice

**Machine.** Apple M4 Max, 14 cores, 36 GB memory, macOS 26. All Linux work runs in a Lima virtual machine the slice creates itself, named `mf-<slice>`, Ubuntu arm64 on the `vz` driver, at most 4 CPUs and 4 GB memory (8 GB for slice 5, for the reason given there). Tools are installed inside that machine, not on the host.

**Leave the owner's machines alone.** Docker Desktop, the Colima profiles `default`, `pp-amd64` and `pp-arm64`, and every container in them belong to other work. A slice does not start, stop, reconfigure or run anything in them.

**Reassistant as a real subject.** By the owner's decision of 2026-11-24, Reassistant (the owner's web application with a PostgreSQL database) may be used as a real application to measure on. Its development database was read once with `pg_dump`; a slice receives the dump file and never runs anything against the project's containers itself. Nothing in that project, its repository or its database is changed, and nothing of it runs against production or reaches an outside service. The dump and anything that shows its content (rows, pages, screenshots, table and column names) stay outside this repository; `results/` holds only sizes, counts, timings and hashes for it.

**Layout.** A slice owns `measurements/<slice>/` and nothing else:

- `README.md`: the question, the method, how to run it, the results table, and what the measurement does not cover.
- `run.sh`: one command that reproduces the numbers. It creates the virtual machine when it is missing and reuses it when it exists. `run.sh --quick` is a reduced run that exercises every method once.
- `results/`: the raw output of the full run that the README's table comes from, with the versions of every tool used. A run records the commit it ran from and a hash over the slice's files that take part in the run; the README is not among them, because its results table is written after the run.

**Numbers.** Every timing is repeated at least 5 times and reported as median, minimum and maximum. A README states only what its `results/` files show. A method that cannot run on this machine is reported with the exact reason and the command that showed it, not left out.

**Shared machine.** The slices run at the same time while they are being built, so timings taken then are provisional. The final numbers come from a full run made alone: one slice at a time, with no other slice's virtual machine running, after the slice's review findings are fixed, so that the committed results come from the code that is merged.

**Host awake.** The virtual machines pause whenever the Mac sleeps, and a Mac on battery that has idle-slept keeps returning to sleep even while `caffeinate -i` is held. A full run starts only on mains power and counts only if `pmset -g log` shows no `Sleep` entry between its start and its end; a run that overlaps one is discarded and repeated. `results/` records the run's start and end time, the power source (`pmset -g batt`) and the state of every Lima machine at the start and at the end (`limactl list`). `limactl list` reads only the default Lima home, so it does not show the Colima VMs or Docker Desktop's VM.

**Guest system quiet.** Ubuntu's automatic package jobs (`apt-daily`, `apt-daily-upgrade`, `unattended-upgrades`) change the guest while it is being measured. An audit of every accepted final on 2026-11-29 read each guest's apt history and unattended-upgrades logs. It found one final hit: during browser-determinism's repeat, an automatic upgrade changed 21 packages at 13:44:52 to 13:45:17 UTC, so that run is void. Its first run is qualified because an automatic package-list refresh ran inside its window, although no package changed. Real-app stages A, C and D have no evidence either way, because their VMs are not booted outside their harness and their commits recorded no apt state. Real-app stage B, database-fork and replay-concurrency already masked these units, and every other final was clean inside its window. From the slice "guest-quiet" on, every slice masks the three units before it measures and refuses a run whose guest package state, or apt and dpkg logs, differ between the start and the end.

**VM census.** `measurements/lib/vm-census.sh` is the shared census of Virtualization.framework VMs on the host, the one file outside `measurements/<slice>/` that slices use. It judges the other VMs together against 0.25 core averaged over each sample interval of at least 10 s (`vm-census.sh limit`; idle, Docker Desktop's VM and the two Colima VMs measured 0.090 to 0.105 core together), and identifies the slice's own VM by the VM process holding `LIMA_HOME/<vm>/disk` (`lsof -t`); a slice with several machines of its own passes them as one comma list (`mf-a,mf-b`), all of their disks read with one `lsof -F pn` call. browser-animation, restore-network, replay-concurrency, restore-load, fork-filesystems and real-app stage B reject a full run on a new VM, on the other VMs over the limit, or on a failed sample, and record the anonymous report in their host file. QEMU-based VMs are not seen. The slices run before the census (compute-fork, record-replay, browser-determinism, real-app stages A, C and D) state in their READMEs that those three VMs were running and that their load was not recorded; database-fork states that its census covers only `mf-*` Lima machines and that whether those three VMs ran during its final is not recorded.

**Gate.** `measurements/<slice>/run.sh --quick` exits 0 from a clean checkout, and the full `run.sh` has completed once with its output committed in `results/`.

**Hand-back.** The virtual machine is left in place and stopped, so the final run does not have to rebuild it.

## Slice 1: database-fork

**Question.** How long from "fork this database" until the fork answers a query, how much extra disk does it use, and how do both change with the size of the data and the number of forks that already exist?

**Subject.** PostgreSQL 18 with `pgbench` data at about 1 GB and about 10 GB, and one real application database: Reassistant's development database (1.7 GB on PostgreSQL 16: 874 MB of table data and 811 MB of indexes in 56 tables), restored from a dump; restored into PostgreSQL 18 with pgbench scale-10 tables added, it measured 1,359,902,399 bytes (`pg_database_size`, database-fork README). The scripts take a dump as a parameter, so the same run can be made on any database.

**Methods.**

1. `pg_dump` piped into `pg_restore`: the baseline every team already has.
2. `CREATE DATABASE … TEMPLATE … STRATEGY=WAL_LOG`.
3. `CREATE DATABASE … TEMPLATE … STRATEGY=FILE_COPY` with `file_copy_method=clone` on a filesystem that shares blocks between copies (XFS with reflink, or Btrfs).
4. A filesystem snapshot of the data directory and a second server started on it.
5. Neon run locally, if it can be made to run on arm64.

**Measure, per method and data size.** Time until the fork answers a query that reads a row; extra disk used right after the fork and after `pgbench` has written to it for 60 seconds; time for the 1st, 10th and 100th fork, both as forks of one source and as a chain of forks of forks; `pgbench` write throughput on a fresh fork compared with the source.

**Also record.** What each method needs from the source: for example, whether sessions connected to the source block the fork, and whether the fork is a consistent point in time while the source is being written to.

## Slice 2: compute-fork

**Question.** How long from "restore" until a running service answers its first request, compared with starting it cold, and does the restored copy keep what it had in memory?

**Subject.** A small HTTP service that holds state in memory (a counter and a loaded data set of about 200 MB), in two builds: a static Go binary and a Node or Python process.

**Methods.**

1. Cold container start: the baseline.
2. Checkpoint and restore of the process with CRIU.
3. Snapshot and restore of a microVM (Firecracker or Cloud Hypervisor), if the virtual machine exposes `/dev/kvm`. Lima's `vz` driver can enable nested virtualisation on this chip.

**Measure.** Time from the restore command to the first successful response; the same for the 1st, 10th and 50th copy restored from one snapshot; memory used by N copies, to see how much is shared; whether the restored copy returns the counter value and the data it held when the snapshot was taken; size of the snapshot on disk.

**Slow copies.** Some restored microVM copies take a second or more to give their first answer. Each such copy is described by what was measured for it: whether the first address-resolution frame after the restore was dropped and the entry became valid only after the retransmission timer (from a kernel trace, with the measured delay), and how long the copy's vCPU thread waited for a CPU. For each slow copy the run reports the resolution delay, the vCPU wait and what remains, and says which of the two, taken away, would put the copy under one second: either one, only both together, or neither. The vCPU waits of the copies under one second are given beside them for comparison, and for the copies whose vCPU waited the run records what had the virtual machine's CPUs in that time. A copy that gives no answer within the limit is counted as a failed copy, stays in the tables, and is asked once more when its series ends, to tell a hung copy from a slow one; it does not reject the run. The trace and the CPU readings are taken for every second copy. The headline timings and the share of slow copies come from copies with no diagnostic of any kind, and series with every diagnostic off show whether the diagnostics change that share. The run also reports the time to first answer against the number of copies alive.

## Slice 3: record-replay

**Question.** What does it cost a service to have everything it takes from outside recorded, and when the recording is replayed, how often is the result exactly the same?

**Subject.** A small service with a PostgreSQL database and one call to another HTTP service, whose answers depend on the clock and on random numbers (timestamps, generated identifiers, a random choice). Two builds: a static Go binary, and a Node or Python process on libc.

**Methods.**

1. No recording: the baseline.
2. Recording at the boundary through a proxy for inbound requests, database traffic and the downstream call, in the style of Keploy.
3. Boundary recording plus a controlled clock and controlled random numbers: by library preloading for the libc build, and by seccomp user notification or ptrace for the Go build. Note what the vDSO does to clock control.
4. Whole-process tools that exist: `rr`, and gVisor's `runsc` as a measure of what intercepting every system call costs.

**Measure.** Requests per second and 99th-percentile latency in record mode and in replay mode against the baseline; over 100 replays of a 1,000-request recording, the share of replays whose response bodies and final database content are byte-identical to the recorded run, with 1 client and with 16 concurrent clients; for every replay that differs, the source of the difference.

## Slice 4: browser-determinism

**Question.** Does a browser produce the same result on every run of the same page, and which controls are needed to make it?

**Subject.** Pages served locally: a static page with a web font; a page with timers and animation; a page whose requests return with random delay and order; a page that renders values from `Math.random`, `Date` and `crypto`; and one real open-source web application driven through a scripted flow.

**Modes.** Each mode differs from the one it builds on by a stated set of controls, so that a change in the result can be credited to one control. The time zone is set explicitly in every mode.

1. Playwright with headless Chromium and its default launch flags, no controls, in the full build and in the `chrome-headless-shell` build.
2. Network answers replayed from a recording, measured two ways: Playwright's own HAR replay, which releases answers in no fixed order, and a replay that releases them in the recorded order, none before its recorded delay, and one at a time: each answer goes out after the previous one has been handed to the browser and a fixed gap of host time has passed. Answers released in the right order with no time between them do not reach the page in that order every time, so the gap is a control of its own: the slice measures a series of gaps and states the one it uses (5 ms). The recorded order is the order in which the recording received the answers. It is kept separately for two kinds of answer: those that the parser and scripts consume (documents, stylesheets, scripts, `fetch` and XHR), and answers to images, fonts and media, which the renderer asks for during style and layout. Answers of the second kind keep the recorded order among themselves and are not held for requests of the first kind: under frame control with virtual time one strict order over all answers cannot be replayed, and the slice shows that case with a control. The modes below build on the ordered replay.
3. Replay plus an injected clock and injected random sources. Also measured on Playwright's own HAR replay, as the stack a team can assemble from stock Playwright features alone.
4. Chromium's own virtual time and frame control through the DevTools protocol, in the `chrome-headless-shell` build: each alone and both together.
5. Mode 4 plus injected random sources, on the ordered replay and on Playwright's own HAR replay.

**Recordings.** The recording that the replay modes play back is a measured input: the order in which a live visit receives its answers differs from visit to visit, and some results depend on that order. Each run records 40 live visits per replayed page and commits a table of the distinct orders and how often each occurred, with every distinct order kept. An order is classified by two features that are defined for any page: a renderer-made answer (image, font or media) comes before a page-made answer, and a `fetch` or XHR answer comes before a script answer. A cell's figures belong to its recording: each replay mode runs on up to 8 distinct recorded orders per page, chosen by a rule in code that takes the most frequent order, then the most frequent order of each class that occurred, then the next most frequent. Every recording used is committed, each result is reported per recording with the recording's class beside it, and the run reports per page, mode and signal how many recordings gave one outcome in every run and the range of the largest group. What decides the differences between recordings of one class is not known, and the run does not claim a figure per class. Before the long runs, each chosen recording is tried 3 times in every mode. If every try passed, the cell is measured. If every try ended in the ordered replay's own stall, which is possible only in the modes that hold answers under virtual time, the cell is left out of the long runs and reported as a result. A cell with a try that failed in any other way, such as a browser that did not start, is tried 3 times once more, and the cell is judged on the stalls and passes of both sets together. What then stops the run, naming the cell and what failed, is a cell that mixes stalls and passes, a cell that stalls in a mode that holds no answers, or a failure of another kind in the second set. The tryout is made before the control series, so a stop comes at the start of a run. The same modes are also tried on every other distinct order of the series, and the run reports per class how many orders stalled in every try and how many in none. Controls on made-up orders show by construction the cases a live series may not contain, each with the frequency of that order in the run's live series. The first run records a hash of each recording; the repeat run replays those recordings, checks the hashes before it starts, and stops if the cells it leaves out differ from the first run's, so a difference between the two runs is not a difference between recordings.

**Measure.** 100 runs per page, mode and chosen recording. Compare the screenshot hash, the hash of the serialised page, the ordered list of network requests and the console output. For each signal, report the number of distinct outcomes among the 100 runs, the size of the largest group of identical runs, and the share identical to the first run, and say what differed between the groups. The share identical to the first run is not enough alone: it drops to 1 in 100 whenever the first run is the odd one. Record which browser build each control works in.

## Slice 5: real-app

**Question.** Do the capabilities of slices 1 to 4 hold on a real application? How long from "fork" until a second complete copy of it, server and its own copy of the database, answers a signed-in page from its own data? Does a recorded visitor session give the same answers when it is replayed against a fresh fork? Do its pages render identically run after run?

**Subject.** Reassistant at one pinned commit: a Next.js server on Node 22 with its PostgreSQL 16 development database (1.7 GB), restored from the dump. The development database is 11 migration files behind the pinned source, and the application does not serve its data pages on it as restored. The unapplied files are therefore applied to the restored copy inside the virtual machine, as a step of the profile that is timed apart from the restore; slice 1 measures the dump as taken. The restored database is described by its object counts by type (tables, views, sequences, indexes, constraints, foreign keys, triggers, functions), and each restore is checked against them. Before any migration file is applied, a schema check compares the database as restored with the source's migration files, and the run fails if any count differs from the values the profile states. A visitor account is created in the restored copy, and a scripted signed-in session walks the pages that read the data. The build needs the route out, so it runs once, in an install window with the route open; its time is a single sample, not a median of five, and the number of destinations the window reached is recorded. The application then runs with no route out of the virtual machine; every run checks that with probes, and records the check and the number of packets and name lookups the application tried to send between the checks, counted apart from the harness's own probes. Prepared copies of the database are compared with each other over every column and with the columns of date and time types left out, because the prepare step records the time it ran.

**Layout.** The harness in `measurements/real-app/` knows nothing about the application. Everything specific to it (the source, the build and start commands, the visitor account, the scripted session) is an application profile, a directory passed to `run.sh`. Reassistant's profile names its pages and tables, so it stays outside this repository beside the dump, and `results/` gives its pages and steps letters instead of names. Every word a run writes into results or to the terminal must be in a fixed vocabulary; a run whose output holds any other word is rejected. A leak check compares each run's output, and every commit of the slice, with the names the restored database and the profile define. It does not look for a name that is an ordinary word, decided by rule for every application: the host's English word list and plurals, a shared list of generic computing words, and keys named after such a word; so no application needs exemptions of its own (`measurements/real-app/README.md`, "The leak check"). A small sample application with its profile is part of the slice, so that `run.sh --quick` runs from a clean checkout. This slice's virtual machine has 8 GB of memory, because it holds a build of the application, the database and several running copies.

**Stages.**

- A. The path a team has today: restore the dump, start the server, load the first signed-in page. Time of each step, memory of the server, database connections held, statements per step of the session, and the share of responses that are byte-identical between two runs of the session against the same database state with no control at all.
- B. Fork of the whole application while it runs and holds database connections: the database by each method of slice 1 that works on this database and version, the server by cold start and by each restore method of slice 2, and both at once as one microVM snapshot. Time from the fork command until the copy answers the signed-in page from its own database; memory and disk for each further copy; whether the session from before the fork is still signed in on the copy; what the server's database connections do after a restore; whether a write through one copy stays out of the source and out of the other copies.
- C. The session recorded at the boundary as in slice 3 and replayed against a fresh fork taken at the recorded starting point, and against the recording alone with no database. Share of responses identical, the source of every difference, how many remain with the clock and random numbers controlled, and what recording costs in page latency.
- D. The session's pages through the browser modes of slice 4, 100 runs per page per mode.

Stage A is built while slices 1 to 4 finish. Stages B to D are built while the remaining final runs are made: stage B in one worktree, stages C and D in another, both starting from stage A's harness. They reuse the merged slices' code, and the code of slices 1 and 4 once those are merged; their final runs follow slice 1's merge, because stage B uses slice 1's methods and what slice 1 found about which of them work on this database.

## Slice 6: browser-animation

**Question.** Does a page with CSS `@keyframes` animations render identically, in screenshot and serialised page, under Chromium's virtual time with frame control when each frame's time is stepped from the navigation commit, and does that hold across separate browser processes? The build measured (159.0.8154.6) emits no `commit` lifecycle event, so the slice stepped from the navigation's first lifecycle event, `init`, which is not verified to be the commit point; the question is unanswered.

**Subject.** Two local pages: four boxes animating `transform`, `opacity`, `left` and `background-color` (one with `steps()`), and the same layout with nothing animated as the control for the screenshot method. `chrome-headless-shell` with `--deterministic-mode`, one browser process per run.

**Variants.** They differ only in the `frameTimeTicks` given to `HeadlessExperimental.beginFrame`: none (`unstepped`, the control); stepped from the timestamp of the navigation's first lifecycle event (`init`; the plan named the `commit` event, which this build does not emit, and whether `init` is the commit point is not verified); stepped from the virtual-time base (`base`, slice 4's anchor but not its schedule). Every variant runs one schedule: 1024 ms of virtual time for load with no frame, then 41 frames 16 ms apart, the last with the screenshot.

**Measure.** 100 runs per page and variant. Per cell and signal (screenshot, serialised page, both): runs identical to run 0, the largest group, distinct outcomes, and the largest group against the control's as same, differs, tie or n/a. A run's session is its process (boot id, pid, start time); no two runs may share one, and every cell's outcomes come from at least 2 sessions. `summary.json` commits every group's digests and sessions and the build (sources hash, Node, Playwright, browser version from each run's browser); `harness/compare.js` checks a later series against `results/`, refuses a different build, and states whether the two series ran in different VM boots. There is no repeat mode in `run.sh`.

## Slice 7: restore-network

**Question.** What does a Firecracker restore cost once the copy's network is set up inside the timed window, and how much does a pool of ready-made namespaces take away? What happens to a TCP connection the guest held to a database when it is restored beside a forked database on the same address, and do a client retry or a snapshot that holds the database too fix it? Can CRIU checkpoint a Go 1.24+ service whose listener asks for MPTCP by default, with and without `GODEBUG=multipathtcp=0`?

**Subject.** A small Go service (`go 1.24`) holding a counter and one connection to a stand-in database that counts, in a Firecracker microVM (as in slice 2) and natively for CRIU.

**Methods.**

1. Restores with the copy's network set up inside the window (cold: 14 steps, namespace to DNAT, with the guest's neighbour entry pinned as in slice 2) against a namespace made ahead and only claimed in the window (pool); single copies and series of 10. In both modes the clock starts with the restore command and the first request waits until the network is set up or claimed; every timed window is preceded by the same 2 s settle; a copy that does not answer is asked again before its series is removed; whether the pin held is read at each first answer.
2. A held database connection: the database outside the microVM, forked to a new process at the snapshot's value on the same address, called without retry (stale) and with retry; the database inside the microVM, so the snapshot holds both ends (cosnap); two copies side by side.
3. CRIU dump and restore of the native service, default and `GODEBUG=multipathtcp=0`, with the listener's protocol read from the socket and from `ss -M`, and again from `ss -M` after the restore.

**Measure.** The window split into network, Firecracker start, API socket, snapshot load and first answer, and each cold setup step, with failed copies (and how many answered when asked again) and lost pins per mode; how a stale call fails and whether the database applied it (not judged when the database's counts were not read); whether retry and cosnap give the right answer from the right database; whether each MPTCP variant can be dumped and restored, and with which protocol the restored listener comes back, with CRIU's error lines.

## Slice 8: replay-concurrency

**Question.** With `AT_RANDOM` replayed, where do the Go build's remaining startup-order differences come from (another M, or the same M at another position of its generator)? Does a log kept per load client give identical replays of the Python service with 16 requests in flight, and which differences are left?

**Subject.** Slice 3's order service and pricing stand-in, with `RC_LOCK_STARTUP` (Go: the connection loop on one OS thread), `RC_WAREHOUSE=system` (Python: `SystemRandom`) and `RC_INFLIGHT_OUT` (Python: the service's own count of requests in flight); slice 3's tracer and preload extended with a goroutine/M/ChaCha8 sample and a per-client key.

**Methods.**

1. Startup only, three arms (plain, observed, locked), 4 recordings × 25 replays each, with `GOGC=off` and the GC trace on so no collection runs. lib/pq draws a map-iteration offset twice per connection, with the dial between; the tracer samples the goroutine's M and generator state at the `.pgpass` stat (after the first draw, before the dial) and at the startup write. The service runs with no `PG*` variable and an empty home, so its option map stays at 8 entries and the hash seed plays no part.
2. Load, four arms (keyed-c1, global-c16, keyed-c16, keyed-c16-system), 1,000 requests, 2 recordings × 25 replays each; the preload keys each thread's clock and random reads by the load client whose source port it first receives on.

**Measure.** Per differing replay exactly one label (thread, draws, mixed, unattributed, unobserved), and per connection the order, M and state at both points as same/differs; per load replay the differing fields as moved/new/changed, `seq`, reads and database rows. Checks: control held including no read past the log, recordings unchanged, startup options pinned, no GC cycle at startup, samples aligned, in flight at both the load tool and the service, every client key read, every load replay answered, keyed-c1 identical.

## Slice 9: restore-load

**Question.** How long does a Firecracker restore take to give its first answer when the host is busy, and how does that grow with a load of known size? How often does a copy's vCPU wait for a CPU, and how often is a copy slow (1,000 ms or more, or no answer)? Slice 2's final run was made alone; its series beside other machines showed vCPU waits and one copy that took 115 s.

**Subject.** Slice 2's restore (1 vCPU, 256 MiB, Firecracker v1.18) with restore-network's pool, in `mf-restore-load` (4 CPUs, 4 GiB, nested KVM), beside three load VMs `mf-restore-load-1..3` (4 CPUs, 1 GiB each).

**Measure.** Two arms, steps shuffled per repeat: in-VM (`none`, `cpu-1..4`, `mem-40/60/80` inside the restore VM) and beside (`none`, `cpu-4/8/12` in the load VMs). Per step: time to first answer, the vCPU's run-queue wait at the first answer, copies over 1/10/100 ms of wait, slow and failed copies, the host's busy share and load average, and the load's work rate against its calibration. 5 repeats of 10 copies.

**Other VMs.** The census takes the restore VM and the load VMs as its own machines, as one comma list. It samples before any of them starts, just before and just after each start or stop of them (with a lock, so no sample is read during one), every 30 s, and at the end. An interval spanning a start or stop is averaged over that start or stop; any other interval from the measurement's first sample on must be at most 45 s. A failed first sample refuses a full run; new-vm, other-vm-cpu, census-failed or a longer gap reject it. The census covers other VMs only; the host's other work is stated, not judged.

## Slice 10: fork-filesystems

**Question.** Slice 1's block-sharing forks on XFS with reflink, on ZFS and on Btrfs, in one VM at equal work: which gives the lowest disk cost after the same writes, and what does each cost at the fork and in time to first answer?

**Subject.** Slice 1's pgbench subject (`pgbench-1gb`, scale 68; quick `pgbench-q1`, scale 5) and golden copy, on one Lima VM `mf-fork-filesystems` of slice 1's image and shape (Ubuntu 24.04 arm64, vz, 4 CPUs, 4 GiB, 20 GiB root). It has four raw data disks:

- XFS (`mkfs.xfs -m reflink=1,rmapbt=0`, 4 KiB blocks, noatime);
- a WAL filesystem made the same way;
- a ZFS pool (ashift 12, compression off, atime off, ARC max 1 GiB);
- Btrfs made as slice 1 made it (`-m single -d single`, `noatime,max_inline=0`, no compression).

Provisioning refuses the run when ZFS (`modprobe zfs`, userland and module versions matching), XFS reflink or Btrfs is not as required.

**Methods.** Five configurations, each with a fork unit and a never-forked baseline under `idle_ckpt`:

- `btrfs_snap`: a subvolume snapshot;
- `btrfs_reflink` and `xfs`: `cp -a --reflink=always` of the running data directory;
- `zfs8k` and `zfs128k`: snapshot and clone, with recordsize 8K or 128K on the source and the clone.

WAL is on its own filesystem and is reflink-copied inside the timed fork. There are 5 repetitions (quick 2) in a rotated order, after one unrecorded warm-up per configuration.

**Measure.** Every unit runs the same work: `pgbench -n -c 4 -j 4 -t N`, with N = 30,000 per client (quick 9,000), about the size of slice 1's `-T60` load. Btrfs is measured again here at `-t N`, so its figures are not directly comparable with slice 1's. For each fork and baseline the slice records:

- the disk cost after the writes, as allocated bytes from each filesystem's own reading: XFS from its free-space btrees, with statfs as a cross-check; ZFS from the pool's `allocated` after `zpool sync`, with the clone's used and written; Btrfs from `btrfs filesystem df` data plus metadata and system;
- the fork's exclusive bytes;
- time to first answer;
- the write test's transactions, elapsed time and tps, and the WAL it wrote.

**Checks.** Slice 1's rules for these units, plus the XFS cross-check, no fork file left after the drop, noise floors, and no write test (fork or source) at or above the checkpoint trigger computed from the recorded `max_wal_size`, `checkpoint_completion_target` and `wal_segment_size`. Any failure fails the run.

**Other VMs.** The census takes `mf-fork-filesystems` as its own machine. It samples before the VM starts, at bench start, at each poll and at the end. A failed first sample refuses a full run; new-vm, other-vm-cpu or census-failed reject it.

## Order and status

Slices 1 to 4 touch different directories and are built in parallel in separate worktrees. Each hand-back is reviewed before its final full run, because a review finding that changes the harness makes an earlier full run void. The slice then fixes the findings, makes its final full run alone, and is merged, in the order they finish. Slice 5 follows the same steps for stage A, for stage B, and for stages C and D. Tests and quick runs of different slices may run at the same time, each on its own virtual machine; only a final full run needs the machine alone, and a test or quick run starts only while no final run holds the machine. A slice takes its machine steps in order without waiting between them, and stops at the first step that fails. A fix round that answers only low-severity findings is checked by reading its diff and re-running its offline tests, without a further review. After the last merge, `measurements/README.md` is written as the index of results.

| Slice | Status |
|---|---|
| database-fork | merged; final full run made alone on 2026-11-28 15:06 to 2026-11-29 09:57 host local time on mains power, at commit `e9a1658`, accepted for all three subjects (pgbench 1 GB, pgbench 10 GB, the private dump) with all checks passed; results in `measurements/database-fork/results/`, figures in its [README](../../measurements/database-fork/README.md); the census covers only `mf-*` Lima machines, and whether the Colima or Docker Desktop VMs ran is not recorded |
| compute-fork | merged; final full run made alone on 2026-11-24 from 20:44 to 22:26 at commit `3f3a724`, accepted with 0 failed checks; results in `measurements/compute-fork/results/`; later commits changed the harness, so the source hash the run recorded is that of commit `3f3a724`, not of the current tree (its [README](../../measurements/compute-fork/README.md#results) lists them) |
| record-replay | merged; results of the final full run in `measurements/record-replay/results/` |
| browser-determinism | merged; full run made alone on 2026-11-29 from 21:27:57 to 2026-11-30 00:06:00 and its repeat from 00:06:23 to 02:41:16, both of commit `3810c56` under one machine lock on mains power, accepted with 496 checks and 9 control checks passed and none failed in each, the guest's package state unchanged, the repeat replaying the first run's recordings and leaving out the same six cells; neither window holds a `Sleep` entry |
| real-app (stage A) | merged; final full run of the real profile made alone on 2026-11-30 from 13:27 to 14:09 at commit `a159f73` (run 20261130-132725-14346), accepted with 233 checks passed and none failed, on mains power with no `Sleep` entry, the guest's packages unchanged and no core dump during the stage; the application sent no packet out; results in `measurements/real-app/results/real/full/`, each measured figure repeated 5 times (20 for the pairs of sessions; the build once, in the install window) |
| real-app stage B | merged; final full run made alone on 2026-11-28, 13:18 to 14:51 host local time on mains power, at commit `b7f2964`, accepted with 2551 of 2551 checks and no other VM running; results in `measurements/real-app/results/real/stage-b/full/` and the [index](../../measurements/README.md#real-app-stage-b-fork-of-the-running-application): fastest to the signed-in page is `criu` on `snap` at 214 ms median, `fc` restores 803 ms on `snap`, `fc_both` 2,085 ms; every copy kept its session and every write stayed in its copy |
| real-app stages C and D | merged; final full runs of the real profile made alone on 2026-11-30 on mains power at commit `a159f73`, the guest's packages unchanged and no core dump during either stage: stage C from 14:09 to 15:00 (run 20261130-140923-36221), accepted with 445 checks passed and none failed, 60 of 60 replays; stage D from 15:00 to 17:20 (run 20261130-150055-63325), accepted with 61 checks passed and none failed, 196 long cells of 100 runs; results in `measurements/real-app/results/real/stage-c/full/` and `stage-d/full/`; findings in the README: clock reads out of line under full control (Node's real-time Date-header timer, at most 2 past the end allowed and reported), the browser's own icon requests answered outside the recorded order, and the stand-in's password exchange differing under full control |
| browser-animation | merged; final full run made alone on 2026-11-27 from 01:47:17 to 01:48:58 host local time (UTC+1) on mains power, at `d247a7f` (same tree as `cba4816` after the merge-message rebuild), accepted with 34 checks passed and none failed, 6 cells of 100 runs; results in `measurements/browser-animation/results/`; findings in the README: the `unstepped` control gave 77 distinct screenshots in 100 runs, `base` and `init` one each but different from each other; `init` fell at the base and its frame times did not drive the page (no damage after frame 13), so the commit question is unanswered |
| restore-network | merged; final full run made alone on 2026-11-27 from 01:36 to 01:41 at commit `b1ed27d` (rebuilt as `9f0f751`, identical tree), accepted with no failed check and no other VM over the census limit; the host was not idle (1-minute load 4.81 to 7.64 on 14 CPUs, as the README states); results in `measurements/restore-network/results/`: cold network setup a median 24.79 ms of a 274.31 ms window, a pool claim 0.01 ms; a held database connection is reset after a fork, one retry fixes it, a database inside the snapshot keeps it; CRIU cannot dump a Go listener that asks for MPTCP, and `GODEBUG=multipathtcp=0` fixes it |
| replay-concurrency | merged; final full run made alone on 2026-11-27 from 14:38:01 to 14:45:52 host local time on mains power, at commit `ed903c5`, accepted with 0 failed checks and no other VM over the census limit (0.113 core at most), the guest's unattended upgrades masked and its guard readings unchanged; earlier runs kept with their reasons: the 68db571 final (Job 1 from 4 recordings per arm) in `superseded/`, a run beside other host tests and a run cut by the guest's own upgrade restarting PostgreSQL in `rejected/`; results in `measurements/replay-concurrency/results/`: Job 1 (Go startup, 40 recordings of 25 replays per arm) gave a differing replay in 38, 37 and 35 of 40 recordings (plain, observed, locked; intervals overlap) and 208, 168 and 102 differing replays of 1,000, the difference coming mostly from a few recordings per arm and not tested for significance; Job 2: 1 request in flight replayed identically 50 of 50; at 16 in flight no arm did, while with a per-client log and `SystemRandom` all 35,600 creates matched and all 50 databases were identical except `seq`; the quick's in-flight check failed in 2 of 4 quicks (15 of 16 at the service). Harness fixes from review (98a82ec, merged): a quick load run now makes a full run's 1,000 requests, kept output is left out of the source hash and the VM copy, a recording with no replay fails the run, and the start guard reads pgrep's exit status; the committed results are unchanged. VM quick runs from `2145f60` on 2026-11-30, 08:07 to 08:12: 5 of 5 passed, every 16-client run at 16 in flight at both the service and the client (at 100 requests, 2 of 4 had failed); a small sample, not a measured failure rate |
| restore-load | merged; final full run made alone on 2026-11-27, measuring from 08:51:13 to 09:37:42 host local time on mains power, at commit `d29bd69`, accepted with 0 failed checks, 0 failed or slow copies of 600 and no other VM over the census limit (0.122 core at most); the host was not idle (1-minute load 3.46 to 15.30 on 14 CPUs including the run's own load, and about 2 cores of host work no VM accounts for, as the README states); results in `measurements/restore-load/results/`: with load inside the restore VM the median first answer stays at 195 to 208 ms up to 2 busy vCPUs of 4 and with up to 80% of its memory used, then 245 ms at 3 and 453 ms at 4, where the copy's vCPU waited a median 211 ms; beside it, 211 ms with no load, 198 ms at 4 busy vCPUs, 265 ms at 8 and 338 ms at 12, where the host was saturated but the copy's vCPU waited under 9 ms |
| fork-filesystems | merged; final full run made alone on 2026-11-27 from 09:47:09 to 10:14:04 host local time on mains power, at commit `8381058`, accepted with every check passed and no other VM over the census limit (0.126 core at most); an earlier full run failed its ZFS control bound and is kept in `measurements/fork-filesystems/rejected/` with its reason; results in `measurements/fork-filesystems/results/`, figures in its [README](../../measurements/fork-filesystems/README.md) |
| guest-quiet | merged 2026-11-29 (7787589): every slice masks the automatic package units and refuses a run in which the guest's packages changed, with a shared check (`measurements/lib/test-guest-quiet-guard.py`) that fails a slice harness without it. Real-app's network guard now loads before the data disk is mounted or scrubbed, on a new VM and in the cleanup, and `net.sh data` itself refuses while the guard is not loaded |
| reruns after guest-quiet | done. browser-determinism: full run (2026-11-29 21:27:57 to 2026-11-30 00:06:00) and repeat (00:06:23 to 02:41:16) of `3810c56`, alone under one lock on mains power, both accepted with the guest package state unchanged; the earlier repeat is void (README). Real-app: finals of stages A, C and D on the real profile from `a159f73`, alone under the machine lock on 2026-11-30 and all accepted (rows above), on the VMs made new on 2026-11-29 over the kept data disks `mf-real-app-data` and `mf-real-app-cd-data`; in each stage the core dump probe stored none, the scrubs removed none and the journal recorded none |
| census memory on a live VM | done on 2026-11-30 with one throwaway VM (2 GiB, 2 vCPUs, deleted afterwards) and a process holding 1 GiB touched inside it; the census figure equals `footprint` of the VM process to the MiB at all readings and `ps` rss reads 373 to 377 MiB higher; it follows what the guest has touched but never falls: idle 1,027 MiB (`ps` 1,404; guest used 468), 1 GiB held 2,023 MiB (`ps` 2,400; guest used 1,494), 30 s after release 2,024 MiB (`ps` 2,401; guest used 462), still 2,024 after 60 s more, because the VM gives no freed memory back to the host, so the figure is the VM's high-water mark and not its current guest memory; the census is unchanged, a slice reading it as current guest use after a peak reads too high |
| real-app leak rule | merged: ordinary words pass the leak check by a rule shared by every application (host word list and plurals, `generic-words.txt`, keys named after a generic word), so the real profile passes with its allow list emptied; of its 1,061 catalog names 987 are checked (989 with the allow list); reviewed, two rounds narrowing the rule; not yet used by a VM run |
| vm-census | shared helper merged and wired into browser-animation, restore-network, replay-concurrency, fork-filesystems and restore-load, which passes its four machines as one comma list (their disks read with one `lsof -F pn` call); reviewed (1 important finding and nits fixed, then the list form's review and its 11 items); a helper that exits without printing its own failed line is recorded as a failed sample in all three, so the run is rejected instead of joining the intervals across it; first used by a final in restore-network's run of 2026-11-27; on 2026-11-29 its memory figure changed from macOS `ps` rss, which counts a resident page once per mapping and file pages included, so it read up to 39,333 MiB for stage B's 12 GiB VM, to each VM process's own memory read with `footprint`; results committed before that carry the `ps` figure, which no slice judges, and `measurements/lib/README.md` explains it |
| Final runs alone, index written | record-replay, compute-fork, browser-determinism, real-app stages A to D, browser-animation, restore-network, restore-load, fork-filesystems and replay-concurrency and database-fork made; index (`measurements/README.md`) written for every slice; finished |
