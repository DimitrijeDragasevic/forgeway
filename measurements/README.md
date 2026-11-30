# Measurements

Results of the measurement slices of [the plan](../docs/plans/fork-replay-measurements.md). Each slice has its own README with the method and every figure; this page gives the question, the headline and the limits of each. All runs are on one Apple M4 Max, in a Lima virtual machine. Figures are medians (minimum to maximum) unless stated, and each is copied from the `results/` file named beside it. Timings are for this host under the conditions listed, not constants.

| Slice | Status |
|---|---|
| [compute-fork](#compute-fork) | merged |
| [record-replay](#record-replay) | merged |
| [browser-determinism](#browser-determinism) | merged |
| [real-app stage A](#real-app-stage-a-restore-and-start) | merged |
| [real-app stage B](#real-app-stage-b-fork-of-the-running-application) | merged |
| [real-app stage C](#real-app-stage-c-record-and-replay) | merged |
| [real-app stage D](#real-app-stage-d-pages-in-the-browser-modes) | merged |
| [database-fork](database-fork/README.md) | merged; results in its README |
| [browser-animation](browser-animation/README.md) | merged; one full run (2026-11-27); the commit question is unanswered |
| [restore-network](restore-network/README.md) | merged; results in its README |
| [replay-concurrency](replay-concurrency/README.md) | merged; results in its README |
| [restore-load](restore-load/README.md) | merged; results in its README |
| [fork-filesystems](fork-filesystems/README.md) | merged; results in its README |

## compute-fork

Slice README: [compute-fork/README.md](compute-fork/README.md).

**Question.** How long from "restore" until a running service answers its first request, compared with starting it cold, and does the restored copy keep what it had in memory?

**Headline** ([results/summary.md](compute-fork/results/summary.md), caches warm, Go build):

- Time to first answer, cold start against restore: Podman + CRIU 163 ms [159–167] against 183 ms [174–192]; Firecracker 11,615 ms [9,288–13,628] against 192 ms [161–283]. The Python build gives 179 ms and 200 ms for CRIU, 15,802 ms and 241 ms for Firecracker.
- State kept: every restored copy had its state, CRIU 108 of 108 (Go) and 106 of 106 (Python), Firecracker 1038 of 1038 for each build ("State kept").
- Memory: each further copy adds 202.4 MiB with CRIU and 4.3 MiB with Firecracker, after reads only ("At equal copy counts, and what each further copy adds").
- Firecracker reached 50 copies in every series. 10 of 250 Go copies in the plain series took 1,000 ms or more to answer ("Many copies of one snapshot").

**Limits** (README, "What this does not cover").

- Firecracker ran nested inside the Lima VM, so its restore and cold-boot times cannot be set against CRIU's as on a KVM host.
- CRIU stopped at 13 or 14 copies in every series, at the memory reserve of the 4 GiB VM; neither method was measured beyond its count.
- Memory is measured after reads; writes make pages private.
- No open connections across a snapshot; copies keep the source's instance id and random state.
- Run conditions ([results/versions.txt](compute-fork/results/versions.txt)): one full run on 2026-11-24, 20:44 to 22:26 host local time, commit 3f3a724, on mains power at start and end, no Sleep entry, no other measurement VM running. Two Colima VMs and Docker Desktop's VM, started days before the run and not restarted, were also running; the run's check covered only `mf-*` machines, and their load was not recorded.

## record-replay

Slice README: [record-replay/README.md](record-replay/README.md).

**Question.** What does it cost a service to have everything it takes from outside recorded, and when the recording is replayed, how often is the result exactly the same?

**Headline** ([results/summary.md](record-replay/results/summary.md), 100 replays per cell; "identical" means byte-identical response bodies and database content):

- Recording cost, Python build, 1 client: 2602 rps (2229-2662) with no recording, 1531 rps (1340-1675) with boundary recording. Go build, 16 clients: 17385 rps (15889-18999) against 10168 rps (9536-10749). Python build, 16 clients: 3785 rps (3683-4063) with no recording against 3952 rps (3382-4234) with boundary recording; the ranges overlap, so no cost is resolved.
- Exact replay was reached only for the Python build with one request in flight at a time: control at 1 client 100/100 identical, control-serial at 16 clients 100/100. The boundary method alone gives 0/100, and 100/100 only with service-generated fields masked (1 client).
- Go build: 0/100 identical in every replay cell, control and control-serial included.
- Python control at 16 clients: 0/100.

**Limits** (README, "What this does not cover").

- One run of 5 repetitions; only differences its ranges resolve are reported. The identity side also varies between runs: the Go control startup packets matched in 95 of 100 replays at 1 client here ("Sources of difference", go-control-c1), and the README reports a lower share in an earlier full run of the same code, which is not in `results/`.
- The control replays run real PostgreSQL, whose own random key data differs; a database recorded at the wire level is not covered.
- Concurrent interleaving is not reproduced; control-serial gives up concurrency to get exact replays.
- Run conditions ([results/host.txt](record-replay/results/host.txt)): 2026-11-24, 14:10 to 14:28 host local time, on mains power at start and end, no Sleep entry; commit stated in README, not recorded in `results/`. Other host activity was not controlled (README, "Results"). Two Colima VMs and Docker Desktop's VM, started days before the run and not restarted, were also running; the run's check covered only `mf-*` machines, and their load was not recorded.

## browser-determinism

Slice README: [browser-determinism/README.md](browser-determinism/README.md).

**Question.** Does a browser produce the same result on every run of the same page, and which controls are needed to make it do so?

**Headline** ([results/table.md](browser-determinism/results/table.md), 100 runs per cell; cells are runs identical to the first run / largest group / distinct outcomes):

- With no controls (mode 1) `timers` and `random` give 1 / 1 / 100 on screenshot and serialised page; `static` gives 100 / 100 / 1 in every mode.
- `slow` is already deterministic under the ordered replay alone: 8 of 8 recordings give one outcome in every run in modes 2o, 2ot, 3, 2os, 3s, 4v, 4f, 4 and 5. Only Playwright's HAR replay (modes 2, 3h, 5h) gives 0 of 8, with the largest group of identical runs 68–88 in mode 2 ("Spread over recordings").
- Virtual time with frame control (mode 4) gives 100 / 100 / 1 on all four signals for `timers` and for `app` in 7 of 7 recordings. `random` needs the injected random sources of mode 5, where it gives 100 / 100 / 1; mode 4 gives 1 / 1 / 100.
- The repeat run replayed the first run's recordings with the same controls ([results/repeat/comparison.md](browser-determinism/results/repeat/comparison.md)): of 235 cells, 148 match on every signal.
- 3 `app` cells (one recording, modes 4v, 4, 5) were left out because every try stalled ([results/checks.txt](browser-determinism/results/checks.txt)).

**Limits** (README, "What this does not cover").

- One machine (a Lima guest with software rendering), two builds of one Chromium version (the full build and chrome-headless-shell, both 159.0.8154.6), five pages; a page that fetches only after virtual time has passed is not among them. Identical pixels across machines, GPUs or other builds are not tested.
- The 3 left-out cells were judged after a 5000 ms wait of real time; a longer wait was not tried.
- One series of 40 live visits per page; a class that did not occur in it is not measured.
- How the timing-dependent figures move on an idle host is not measured; they differ between the two runs.
- Run conditions: two full runs of commit 5dfca3e on 2026-11-25; the host was in use and partly on battery (pmset log, not committed) (see [Run conditions](browser-determinism/README.md#run-conditions); each run's `host-power.txt` has its power and machine samples). Two Colima VMs and Docker Desktop's VM, started days before the run and not restarted, were also running; the run's check covered only `mf-*` machines, and their load was not recorded.

## real-app stage A: restore and start

Slice README: [real-app/README.md](real-app/README.md); [Results](real-app/README.md#stage-a-real-profile). Stage A is the path a team has today: restore the dump, start the server, load the first signed-in page.

**Question.** What does a real web application (Next.js and PostgreSQL 16, the owner's own, with its development database) cost to bring up from its dump in a VM with no route to the internet, and what does it hold afterwards?

**Headline** ([results/real/full/summary.md](real-app/results/real/full/summary.md); 5 repetitions, the build once):

- `pg_restore` takes 6.4 s (6.2 to 6.5); process start to the complete workspace page, logged in, takes 1,108 ms (1,091 to 1,153); the same page again, warm, takes 28.4 ms (28.1 to 28.5).
- The server holds 254.8 MiB RSS after two sessions and 0 database connections after 120 s idle.
- Across 20 pairs of sessions over the same state, steps B to F gave identical bodies 20 of 20.
- All 233 checks pass; the application sent 0 packets out.

**Limits** (README, "Deviation", "Not covered").

- The dump is 11 migration files behind the source; they are applied inside the VM as a separate timed step, so the database is not what a fresh migration would give.
- Stage A restores the dump; it is not a fork of the running application (stage B).
- Run conditions ([results/real/full/host.txt](real-app/results/real/full/host.txt)): run 20261130-132725-14346, 2026-11-30, 13:27 to 14:09 host local time, commit a159f73, on mains power at start and end, no sleep entry, no other Lima machine running in 85 samples, the guest and its packages unchanged from start to end, no core dump during the stage. Colima's and Docker Desktop's machines are outside that check, and whether they ran was not recorded.

## real-app stage B: fork of the running application

Slice README: [real-app/README.md, stage B](real-app/README.md#stage-b); [Results](real-app/README.md#stage-b-real-profile).

**Question.** How long does a copy of the whole running application take, its server and its own copy of the database, made while the source runs signed in with its database connections held, from the fork command to the signed-in page answered from its own database? What does each further copy cost in memory and disk?

**Headline** ([results/real/stage-b/full/summary.md](real-app/results/real/stage-b/full/summary.md); 15 copies per server and database method, medians with minimum to maximum, in ms):

| database | `cold` (fresh start) | `criu` | `fc` (Firecracker restore) |
|---|---|---|---|
| `dump` | 10,112 (9,921 to 10,468) | 9,586 (9,444 to 10,050) | 10,299 (10,074 to 10,642) |
| `snap` | 599 (582 to 708) | 214 (191 to 316) | 803 (649 to 1,106) |
| `cpreflink` | 1,182 (1,160 to 1,234) | 897 (771 to 946) | 1,407 (1,149 to 1,686) |
| `neon` | 936 (902 to 1,150) | 525 (481 to 687) | 1,093 (907 to 1,305) |

- `fc_both`, with the database inside the microVM: 2,085 (1,808 to 2,461). Every copy kept the session from before the fork (195 of 195).
- Writes: each of the 65 write tests wrote in its copy and left the source and the second copy unchanged. `fc` on `snap` met a dead restored database connection on its first attempt in 5 of 5 and wrote on the retry; no other server and method's write test did. Why is not established; those copies restored 9 of the source's connections and the other `fc` copies 1 or 2, but `criu` on `cpreflink` also restored up to 9 and met none.
- Memory at the signed-in page, PSS plus hugetlb, the uffd handler left out: 201 to 262 MiB for `cold` and `criu`, 387 to 408 MiB for `fc`, 516 MiB for `fc_both`. A microVM copy's memory grows after its page (`fc_both` to 1,338 to 1,414 MiB of hugetlb), and the pool reserves 592 MiB per `fc` copy and 1,770 MiB per `fc_both` copy; a capacity estimate uses the reserved bound plus the copy's PSS (README, "Stage B, real profile").
- Exclusive disk per copy: 0.4 MB on `snap` and `cpreflink` for `cold` and `criu`, about 78 MB on `neon`, about 1.2 GB on `dump`; 806 to 883 MB for `fc` outside `dump`.

**Limits** (summary.md and the README's [stage B section](real-app/README.md#stage-b)).

- One machine, nested under Lima on Apple silicon with 4 KiB host pages: Firecracker runs with 2 MiB hugetlbfs and Uffd restores there. Bare metal and x86 clouds were not measured.
- `fc_both` ran in a later fork group than the other servers and the Neon pairs ran last, so comparisons across them include whatever changed between those times.
- Seven `fc` copies (4 `dump`, 3 `neon`) answered once with a response that was not the page first; their times include that 58 to 130 ms. The cause is not established.
- The uffd handler's PSS is page cache the kernel can drop, so the at-page memory with it (725 to 765 MiB for `fc`, 1,051 MiB for `fc_both`) is not a fixed cost.
- Run conditions ([results/real/stage-b/full/host.txt](real-app/results/real/stage-b/full/host.txt)): 2026-11-28, 13:18 to 14:51 host local time, commit b7f2964, on mains power throughout, no sleep entry, no other VM running in 187 census samples, the guest unchanged from start to end; 2551 of 2551 checks pass. The route out was open only for the install and build (11 destinations) and closed and checked before the dump was copied in. The census's "RSS in MiB" column for the run's VM is wrong (a known harness defect; no check uses it).

## real-app stage C: record and replay

Slice README: [real-app/README.md, stage C](real-app/README.md#stage-c-record-and-replay); [Results](real-app/README.md#stage-c-real-profile).

**Question.** Does a recorded visitor session give the same answers when it is replayed against a fresh fork, and against the recording alone with no database? What does recording cost in page latency?

**Headline** ([results/real/stage-c/full/summary.md](real-app/results/real/stage-c/full/summary.md); 10 recordings of the 6-step session):

- Replay against a fresh copy with the clock and random control: 50 of 60 responses identical. The 10 that differ are all step A (0 of 10): 10 listed-header and 10 declared-part units, 0 unexplained segments. The clock control accounts for the gain (20 difference units with it, 80 without); the random control had no visible effect (20 with and without it).
- The same replay without the control: 0 of 60. Replay against the recording alone, with no database, is also 0 of 60 with or without the control: every one of its 60 replayed steps answered with another status than recorded, with 230 unexplained segments. It shows the application's error path, not a working replay.
- Recording adds -0.3 to 7.7 ms per step of the session ("What recording costs").
- Clock alignment ("Clock alignment in the replays with full control"): the fresh copy with control was out of line in 0 of 10 replays. The no-database replay with control was out of line in 10 of 10, with 0 reads past the end and 1486 recorded reads left unused: it made 311 clock reads against 1797 for the fresh copy.
- Stand-in ("The stand-in"): in each arm without a database, 60 of 60 connections had one message as recorded and the next differing.

**Limits** (summary.md and the README's [stage C section](real-app/README.md#stage-c-record-and-replay)).

- The control is slice 3's preload library, not its tracer: a read it does not intercept stays real. The random control had no visible effect, so it is not shown to work.
- The boundary's inbound hop is not used, so its cost is slice 3's figure.
- The copy is made by restore, not by a fork.
- Run conditions ([results/real/stage-c/full/host.txt](real-app/results/real/stage-c/full/host.txt)): run 20261130-140923-36221, 2026-11-30, 14:09 to 15:00 host local time, commit a159f73, on mains power at start and end, no sleep entry, no other Lima machine running in 104 samples, the guest and its packages unchanged from start to end, no core dump during the stage; 445 of 445 checks pass. Colima's and Docker Desktop's machines are outside that check, and whether they ran was not recorded.

## real-app stage D: pages in the browser modes

Slice README: [real-app/README.md, stage D](real-app/README.md#stage-d-the-pages-in-the-browser-modes); [Results](real-app/README.md#stage-d-real-profile). The modes are those of [browser-determinism](browser-determinism/README.md#modes).

**Question.** Do the application's pages render identically run after run in the browser modes of slice 4?

**Headline** ([results/real/stage-d/full/summary.md](real-app/results/real/stage-d/full/summary.md); 2 pages, 100 runs per cell, 8 recordings each):

- With no controls (mode 1) the screenshot differs between runs: 23 / 33 / 6 on page A and 7 / 25 / 9 on page B (identical / largest group / distinct outcomes). Page A's serialised page, request order and console are 100 / 100 / 1; page B's serialised page is 18 / 61 / 7 and its request order 38 / 62 / 2.
- Modes 4, 5 and 5h give 100 / 100 / 1 on all four signals in every one of their 16 cells each (2 pages, 8 recordings).
- Tryout: 384 cells, none stalled or left out.

**Limits** (summary.md and the README's [stage D section](real-app/README.md#stage-d-the-pages-in-the-browser-modes)).

- The login is sent by the page's own `fetch`, not through the form.
- A page's requests to other hosts fail with the route closed, in the live visits too.
- The browser's own icon requests are answered outside the recorded order (finding; "Icon requests" in the summary).
- Two pages only: the login page and one data page.
- Run conditions ([results/real/stage-d/full/host.txt](real-app/results/real/stage-d/full/host.txt)): run 20261130-150055-63325, 2026-11-30, 15:00 to 17:20 host local time, commit a159f73, on mains power at start and end, no sleep entry, no other Lima machine running in 279 samples, the guest and its packages unchanged from start to end, no core dump during the stage; 61 of 61 checks pass. The host's 1-minute load average rose from 1.99 at the start to 4.50 at the end. Colima's and Docker Desktop's machines are outside that check, and whether they ran was not recorded.
