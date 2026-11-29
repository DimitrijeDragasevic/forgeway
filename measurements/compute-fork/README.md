# compute-fork

**Question.** How long from "restore" until a running service answers its first request, compared with starting it cold, and does the restored copy keep what it had in memory? How much memory do many copies of one snapshot share? (Slice 2 of `docs/plans/fork-replay-measurements.md`.)

## Results

The results are in `results/summary.md`, with `results/summary.json` and the raw `results/samples.jsonl` they are computed from. They come from one full run of `run.sh` on 2026-11-24, of the harness at commit `3f3a724`, whose source hash `results/versions.txt` records as `c5524bddb6dfd7ec1a0e99e959f731556c9806794963f2b7df378c43e02b6112`. Later commits changed no measured behaviour. Among them, `76fbf10` and `11ea289` changed only pipe handling in `vm/setup.sh` (the version check) and comments, and added `vm/test_pipe_guard.py`; `228b5c9` changed only the stand-ins of `vm/test_run_sim.py`; one made the scan of the output for the local user and the battery's id run in the C locale, which changes only the locale that scan runs in, and added its two tests to `vm/test_run_sim.py`; others edited only `results/`, this README and, as text only, the docstring of `vm/test_pipe_guard.py`. `git log 3f3a724..HEAD -- measurements/compute-fork` lists every commit since the final. The source hash of the current tree therefore differs from the recorded one. `results/versions.txt` names its commit, its start and end times, the host (Apple M4 Max, on mains power at start and end, no sleep during the measurement) and the software versions, and `results/lima-machines-during-run.txt` shows no other `mf-*` machine running during it. Two Colima VMs and Docker Desktop's VM, started days before the run and not restarted, were also running; the run's check covered only `mf-*` machines, and their load was not recorded. The run ended with 0 failed checks, 0 failed copies, 0 missing diagnostic readings and 0 pins lost (`summary.md`, first paragraph). The final ran before the guest's automatic package jobs were masked and its package state checked. A later audit of the VM's apt history, dpkg and unattended-upgrades logs and its apt journal found no package job in the window; the last, an apt-daily run, ended about 2 h before it: clean. Every figure below is copied from the `summary.md` section named in its row; times are median [minimum–maximum] (n).

| What | Podman + CRIU, go | Podman + CRIU, python | Firecracker, go | Firecracker, python | `summary.md` section |
|---|---|---|---|---|---|
| Cold start to first answer, caches warm | 163 ms [159–167] (5) | 179 ms [173–191] (5) | 11,615 ms [9,288–13,628] (5) | 15,802 ms [14,242–22,860] (5) | Time from command to first successful response |
| Restore to first answer, caches warm | 183 ms [174–192] (5) | 200 ms [185–212] (5) | 192 ms [161–283] (5) | 241 ms [224–262] (5) | same |
| Restore to first answer, caches dropped | 204 ms [193–215] (5) | 225 ms [221–232] (5) | 241 ms [203–250] (5) | 260 ms [251–280] (5) | same |
| Restore command returned, caches warm | 200 ms [190–211] (5) | 226 ms [206–230] (5) | 6 ms [6–8] (5) | 8 ms [6–15] (5) | Time from restore command to the command returning |
| Copies of one snapshot reached per series (target 50, 4 GiB VM) | 14 in all 5 | 13, 13, 14, 14, 14 | 50 in all 5 | 50 in all 5 | Many copies of one snapshot |
| Copy to first answer (headline: CRIU copies; Firecracker *plain* series) | 193 ms [161–321] (70) | 195 ms [167–265] (68) | 215 ms [149–1,312] (250) | 311 ms [224–1,429] (250) | same, line under the table |
| Copies of 1,000 ms or more, same copies | 0 of 70 | 0 of 68 | 10 of 250 | 17 of 250 | same |
| Copies with a pinned neighbour entry: 1,000 ms or more | not run | not run | 0 of 250 | 2 of 250 | Firecracker copies with the guest's neighbour entry pinned |
| Copies keeping their state (counter, instance, SHA-256, `/verify`) | 108 of 108 | 106 of 106 | 1,038 of 1,038 | 1,038 of 1,038 | State kept |
| PSS of all copies at 10 copies | 2,028 MiB [2,027–2,028] (5) | 2,104 MiB [2,103–2,105] (5) | 277 MiB [275–279] (5) | 277 MiB [277–277] (5) | At equal copy counts |
| PSS each further copy adds, after reads only | 202.4 MiB [202.4–202.4] (5) | 209.8 MiB [209.6–209.9] (5) | 4.3 MiB [4.3–4.4] (5) | 3.6 MiB [3.6–3.6] (5) | same |
| PSS added per copy when 8 copies each write 64 MiB | 64.1 MiB [64.1–64.1] (3) | 64.0 MiB [64.0–64.0] (3) | 68.4 MiB [68.3–68.5] (3) | 68.4 MiB [67.9–68.6] (3) | Memory after writes |
| Snapshot on disk | 202.1 MiB [202.1–202.2] (5) | 209.0 MiB [209.0–209.0] (5) | 512.0 MiB [512.0–512.0] (5) | 512.0 MiB [512.0–512.0] (5) | Snapshot on disk |
| Time to create the snapshot | 700 ms [614–745] (5) | 730 ms [716–761] (5) | 278 ms [263–280] (5) | 248 ms [170–276] (5) | same |
| `/verify` re-hash of 200 MiB after a restore, all builds | 71 ms [69–112] (214) | (both builds) | 2,025 ms [1,527–5,753] (2,076) | (both builds) | What a cold start is made of |

What the slow Firecracker copies show (`summary.md`, sections *Firecracker copies with the guest's neighbour entry pinned* and *Address resolution in the traced copies*):

- Every slow copy of the *during* and *plain* series had a tap0 TX drop, and all but two had a rise in the ARP table's unresolved discards; no copy of the *after* series was slow. Of the 10 traced slow copies of the *during* series, 9 carry the label *resolution delay*: the first ARP solicitation after Firecracker attached tap0 was dropped, and the guest's address was resolved about one retransmission interval (about 1 s) later.
- With the guest's neighbour entry pinned, 0 of 250 go copies were slow (against 11 of 250 in *during*). 2 of 250 python copies were still slow, at 1,132 and 1,128 ms: copies 49 and 50 of series 2 (`samples.jsonl`), with no ARP discard and their entry permanent. The traced one, copy 49, carries the label *vCPU wait*: its vCPU thread was runnable but not running for 577 ms, while 48 other copies used 3,241 ms of CPU (*What had the CPUs*). The two other slow copies without an ARP discard are python too: *during* copy 49 of series 1, traced and also labelled *vCPU wait*, and one untraced *plain* copy.

## Method

**Machine.** Everything runs in the Lima VM `mf-compute-fork` (`lima.yaml`): Ubuntu 26.04 arm64, `vz` driver, 4 CPUs, 4 GiB memory, `nestedVirtualization: true`, no host directories mounted. With nested virtualisation on, `/dev/kvm` appears in the VM; `vm/versions.sh` checks that KVM runs, and `results/versions.txt` records its kernel lines and the host's model, macOS and Lima versions.

**Subject.** A small HTTP service that, at start, reads a 200 MiB data set (a fixed AES-CTR keystream, the same on every run) into memory, takes its SHA-256 and a random instance id, and only then listens on port 8080. It keeps a counter in memory. Two builds with the same API: a static Go binary (`src/svc-go`, `net/http`, one goroutine per connection) and a Python 3.12 process (`src/svc-py`, the standard library's `http.server.HTTPServer`: one thread that serves one connection at a time, with no read timeout). Both turn off keep-alive.

- `GET /state`: counter, SHA-256 taken at load, instance id.
- `POST /inc`: adds 1 to the counter.
- `GET /verify`: re-hashes the 200 MiB the process holds in memory.

**Methods.**

1. **Cold container start** (baseline): `podman run -d` of an image holding the service and the data set. Podman 5.7, crun 1.21, rootful.
2. **CRIU**: `podman container checkpoint --export --compress none` of a running container once, then `podman container restore --import` of that archive for every copy. Podman drives crun, which drives CRIU 4.2.
3. **Firecracker microVM** (v1.18.0, guest kernel 6.1 and Ubuntu 24.04 root filesystem from Firecracker's CI, 1 vCPU, 512 MiB): cold boot from the kernel, and a full snapshot (`/snapshot/create`) restored with `/snapshot/load`, the memory file mapped by Firecracker (`backend_type: File`). The guest's PID 1 (`vm/guest-init.sh`) sets the network and becomes the service. Cloud Hypervisor was not tried, because Firecracker ran.

The Python build uses the same root filesystem in every method: Firecracker's CI image is imported as the base of the Python container image and is also the microVM's disk.

**Clock.** `mftool probe` (`src/mftool`) records the time on the monotonic clock, starts the start or restore command, and from then on sends a new `GET /state` every 2 ms without waiting for earlier ones (so a request lost while the target is not up yet does not hold the clock back), until one answers 200 or 120 s have passed. The moment of the first 200 is the time to first response. It is the same code for every method. For Firecracker the command is `mftool fc-boot` or `mftool fc-restore`, which start `firecracker` in the copy's network namespace and, for a restore, make the `/snapshot/load` call. Network setup is outside the Firecracker times and inside every Podman time; `summary.md` gives the Firecracker setup time per namespace.

**State check.** Before each snapshot the source is advanced to counter 42 with 42 `POST /inc` requests. For every restore and every copy the script checks that the first response carries counter 42, the source's instance id and the data set's SHA-256, that the restore command exited 0, and then that `/verify` re-hashes the 200 MiB in memory to the same SHA-256. Cold starts are checked the same way with counter 0. Every other request the harness makes has a 10 s limit.

A copy that gives no answer is a **failed copy**, of one of two kinds: no answer to `/state` within the probe's 120 s while its restore command did not fail, or the right state and then no answer to `/verify` within 30 s (*wedged*). The 30 s limit bounds how long such a copy holds up the run. A failed copy is counted, not a failed check: it stays in every timing as *over the limit*, except in the first table of `summary.md`, whose cells give the median, minimum and maximum of the samples that answered with how many answered of how many; it is left out of the `/verify` re-hash times, which count it beside them; it is counted in the state table and in the run's totals per method and kind, and is listed in `summary.md` with its guest console's stall lines (Firecracker). Just before its series' copies are removed, it is asked once more, `/state` and then `/verify`, each with 30 s, and the answers are recorded beside it, so a copy that stopped for good can be told from a slow one. An answer there is an HTTP 200: no answer is recorded and counted, while an answer with the wrong counter, checksum or instance, or a `/verify` checksum that is wrong, is a failed check, as at the first answer. It is left out only of the independence check, which needs copies that answer.

**Probing during the restore against after it.** At the end of the run, for each build, one CRIU copy at a time is restored from the same checkpoint, checked, and removed, 20 times in each of two modes, alternating: *during* (the probe starts with `podman container restore`, as everywhere else) and *after* (the restore command runs to completion, then the probe starts). `conntrack -E` records connection-tracking events for the whole phase into `results/conntrack-events.txt`. For each trial, `vm/summarize.py` counts the entries for the copy's address that were destroyed between the restore command starting and returning, in three groups:

- attempts the copy never answered (`[UNREPLIED]`);
- answered connections that had already closed (CLOSE or TIME_WAIT);
- answered connections that were still open (any other state).

The third group would leave a client and the copy disagreeing about an open connection, which can wedge the single-threaded Python server. In *after* mode nothing connects before the restore returns, so all three groups are 0 there, and only the *during* trials can show it.

**Copies.** From one snapshot, copies are restored one after another and all stay running; each is checked and runs `/verify` (so each has read its whole data set) before the next one. After the last copy, the script advances one copy that is not a failed copy and checks that two others (the next one and the last one that are not failed copies) still return 42. The target is 50 copies; a series stops early when MemAvailable would fall below a 400 MiB reserve with one more copy, and that stop is recorded. A full run makes 5 series per build for CRIU and 5 series per build and probe mode for Firecracker.

**Firecracker copy series: four probe modes.** For each series number and build there are four Firecracker series. *During*, *pinned* and *plain* rotate which goes first from series to series, and *after* comes last.

- *During*: the probe starts with the restore command, as everywhere else.
- *Pinned*: as *during*, but with a permanent neighbour entry for the guest's address set in the copy's namespace before the restore. The namespace then never has to resolve the guest's address. This is the only difference from *during*, and it is set outside the timed interval, like the rest of the network setup. A pin that is no longer permanent at the first answer is counted in the copies and pinned tables and the run's totals, not as a failed check, and its copy is left out of every pinned-mode figure. A build whose pins held in fewer than half of its pinned copies is *not measured* in pinned mode, with the counts.
- *Plain*: as *during*, with no diagnostic on any copy.
- *After*: the probe starts once the restore command has returned.

**Per-copy diagnostics (Firecracker copies).** In the *during*, *pinned* and *after* series, the odd-numbered copies (1, 3, 5, …) are *traced*, from before the restore command until the first answer. Copies 1, 11, 21, 31 and 41 of those series, all of them traced, also have `tcpdump -i any` running in their namespace over the same span. A capture on the tap shows only frames that reached the driver's taps, not frames dropped before them. The even-numbered copies, every copy of a *plain* series, the timed restores and the write-load copies have no diagnostic of any kind. A traced copy carries:

- **Kernel tracing.** A tracefs instance with the monotonic clock records:
  - the neighbour table's events for tap0;
  - every ARP frame queued to tap0;
  - every ARP frame the kernel dropped, with where and why;
  - a kprobe on the entry of `dev_activate`, the function that makes tap0's queue accept frames. It swaps in the queueing discipline a little after its entry, so a frame queued a few microseconds after the kprobe can still be dropped.

  The events are enabled only while a traced copy runs, and `vm/neigh_trace.py` turns each trace into JSON. The events carry no network namespace, and the filters match the device name `tap0`, which every copy's namespace has: another running copy's events can appear in a copy's trace.
- **The namespace's ARP retransmission interval**, read before the restore.
- **Firecracker's network-device metrics.** They are configured with `PUT /metrics` before the load call, so this one API call falls inside the timed interval.
- **Per-thread CPU time of the Firecracker process at the first answer:** time on a CPU and time waiting for one, from schedstat.
- **The process's minor and major page faults.**
- **The VM's pressure-stall figures** (`/proc/pressure/cpu`, `io`, `memory`), read before the restore command and at the first answer.
- **What had the VM's CPUs** (`vm/cpu_use.py`), read just before the restore command and just after the first answer, both outside the timed interval:
  - the machine's CPU split from `/proc/stat`, steal included (time the hypervisor ran something else while a vCPU of this VM wanted to run; it reads 0 when the hypervisor does not report it);
  - the time on a CPU over the interval, from each thread's schedstat (a process or thread is the same one in both readings when its id and start time match, since a kernel worker's name changes with the work queue it runs for), of this copy's vCPU and VMM threads, of every other Firecracker copy (the sum, how many used 1 ms or more, and the five busiest with their copy numbers), and of every other process alive at the end, by name;
  - the busy time not found in a process alive at the end (processes that ended in between, such as the harness's short-lived commands, and the two readings' own processes; tracing has no process of its own and is charged to the task it runs in);
  - the probe's and the restore command's own CPU time, which `mftool probe` reports.

  The probe and the restore command end before the second reading, so their CPU time is counted twice: in their own columns and inside the busy time not found in a process alive at the end; the columns do not add up to the machine's busy time. That remainder is `/proc/stat` busy time, counted in units of 10 ms, less per-thread times read a moment later, so it is right to tens of milliseconds only.

A reading that is missing (an unreadable trace, lost trace events, no retransmission interval, no CPU or thread times, no fault or pressure figures, no Firecracker metrics, an empty capture, a console that was to be kept) is counted per kind in the run's totals and named in the copy's sample; the copy stays in every timing. Only the readings the slow-copy label is computed from (the trace, the retransmission interval and the vCPU thread times) take its label away; see below. A traced copy that gave no answer is read when the probe gives up instead of at the first answer. `summary.md`'s trace, CPU and diagnostics sections always print, each starting with the count of traced copies, of those that answered `/state`, and of those with a readable trace; a traced copy with no answer has its own row there, marked *no answer*. `versions.txt` and the run's config record KVM's `halt_poll_ns` as a parameter of the VM; the run does not measure halt polling.

Comparing copies with and without diagnostics shows whether the diagnostics move the times. `summary.md` sets three groups side by side: (a) the *plain* series, (b) the copies without diagnostics of the *during* series, and (c) the traced copies of the *during* series. The headline copy figures, stated under the copies table, come from the *plain* series (for CRIU, whose copies carry no diagnostic, from its copies). In the slow table the share is taken over copies without diagnostics, with the traced copies' share beside it. The 1st copy of a *during*, *pinned* or *after* series is traced and captured, and its cell in the copies table says so. The pinned table's resolution-delay cell prints *not measured* with the counts when the delay could be told for fewer than half of the traced copies. The slow table's restore row covers the timed restores only, not the warm-up restore.

A copy is *slow* when its first answer took 1,000 ms or more, or it gave no answer. The line is a convention: first answers form a continuum and the line cuts it, so a copy just under it and one just over it need not differ in kind. A slow or failed Firecracker copy keeps its Firecracker log, which holds the guest's console, and its raw capture if it was captured. Once the copy is stopped, a `console` record lists the guest kernel's stall lines from it (soft lockups, RCU stalls, hung tasks).

**Labelling the slow copies.** `vm/neigh_trace.py` (`classify`) gives each traced slow copy three measured times besides its first answer:

- *Resolution delay*: from the kernel dropping the first ARP solicitation after Firecracker's attach flushed the unresolved entry to the guest's entry becoming valid, when that came between 0.9 and 2 retransmission intervals after the drop; 0 when no solicitation after the flush was dropped. When one was dropped and the entry became valid outside that window, the delay is unknown: the copy has no reading, of its own counted kind (*resolution gap outside the window*), and the measured gap is shown in its row. The drop is the signal, not the frame's time against the `dev_activate` kprobe, for the reason given above. The interval is required because another copy's events can be in the trace: a wrong value then needs both a drop and a valid entry at the spacing the retransmission timer gives.
- *vCPU wait* and *VMM wait*: the time the copy's vCPU thread and its VMM thread (Firecracker's event loop) were runnable but not running, from the restore to the first answer.

The label says which wait, subtracted from the copy's first answer, brings it under 1,000 ms: *resolution delay* alone, *vCPU wait* alone, *either one*, *only both together*, or *neither*. *No reading* is a traced copy that answered but lacks a reading the label is computed from (its trace, its retransmission interval or its vCPU thread times) or whose resolution gap fell outside the window; the reasons are counted per kind. A missing reading the label does not use (CPU readings, fault or pressure figures, Firecracker's metrics, a capture, a console) leaves the label and is counted per kind beside it. *No answer* is a copy that gave none to `/state`. Subtracting both waits assumes they did not overlap in time; where they did, more remains. The label does not say what caused the delay: what remains after both waits is set beside the median first answer of the same build's and probe mode's copies under the line, and a remainder well above that median is time neither wait accounts for. Untraced copies have none of these times and cannot be labelled. What was seen with a slow copy is listed beside it, but no label is defined by it: when the entry became valid, the requests that timed out, Firecracker's count of missing receive buffers, tap0's dropped frames, which answer it did not give, whether it answered when asked again, and the guest's stall lines.

The report also predicts the share of slow copies: the mean window from the flush to the activation, divided by the mean interval between the probe's requests. Because the activation is timed at the function's entry, the window and so the prediction run short.

**Time to first answer against copies alive.** Copy k of a series is restored while copies 1 to k-1 still run, so the copy number is the number of copies alive. `summary.md` gives, per method, build and probe mode, for each band of ten copy numbers: the median and the longest first answer of the copies without diagnostics, and how many were slow; a last column gives the same count over the traced copies. The VM's CPU count (`vm_cpus` in the config record) is stated beside the table, since each Firecracker copy has one vCPU.

**Write load.** Groups of 1 and 8 copies (CRIU and Firecracker) are restored, then each copy writes 64 MiB of new memory (`POST /dirty`), and memory is sampled before and after the writes. This shows how much of the sharing between copies is left once they write.

**Memory.** Proportional set size (PSS, from `/proc/<pid>/smaps_rollup`) summed over the processes holding the copies: a page shared by k processes counts 1/k to each, so the sum is what the copies use together, not the sum of resident sizes. For Podman the process is the service (conmon is reported separately); for Firecracker it is the `firecracker` process, which includes the guest's memory. The drop in MemAvailable since before the first copy is recorded alongside. Three limits of these figures:

- A Firecracker copy's PSS depends on how many copies there are, because the memory file's shared page-cache pages are divided among them. Per-copy PSS of the two methods is therefore compared at an equal number of copies, and the figure that does not depend on the count is the private memory each further copy adds.
- In the copy series each copy has only read its memory (one `/state` and one `/verify`, and one copy one `/inc`) when memory is sampled. Every guest page a copy writes afterwards becomes private to it, up to the whole guest; the write-load groups and the cold-booted microVM show that side.
- MemAvailable does not fall when page-cache pages of the memory file become mapped, and PSS leaves out the kernel memory each guest holds.

**Network identity of copies.**

- *CRIU through Podman*: every `podman container restore --import … --name cpN` creates a new container with its own network namespace and a new address from Podman's bridge (10.88.0.x), and `--publish 127.0.0.1:<port>:8080` gives each copy its own host port, replacing the mapping stored in the checkpoint. This works because the service's only socket at checkpoint time is a listening socket bound to 0.0.0.0, which CRIU re-creates in the new namespace; keep-alive is off in both builds so no established connection is open at checkpoint, and the run checks this. Copies that had open connections would need CRIU's TCP repair (`--tcp-established`) and the old address.
- *Firecracker*: every copy comes back with the guest address 172.16.0.2, the same MAC, and expects a tap named `tap0`, because those are inside the snapshot. Each copy therefore runs in its own network namespace `mfN` containing a `tap0` with the gateway address 172.16.0.1 and the same tap MAC every time (otherwise the gateway entry in the guest's ARP cache, taken into the snapshot, points at a MAC that no longer exists), plus a veth pair to the VM's root namespace with an address unique to the copy, 10.210.N.2. A DNAT rule in the namespace forwards 10.210.N.2:8080 to 172.16.0.2:8080. The namespaces are created before the clock starts.
- *Both*: a copy is a clone of the process memory, so everything generated before the snapshot is identical in every copy. The instance id shows it: every copy reports the source's id. Random seeds, generated identifiers and session keys taken before the snapshot are shared the same way.

**Order and caches.** For each build the snapshot is taken first. Then one untimed warm-up cold start and one untimed warm-up restore run. After that, the timed cold starts and restores alternate: in odd-numbered runs the cold start goes first, in even-numbered runs the restore goes first. A full run makes 5 timed runs per method, build and cache state. "Caches warm" runs find the image, archive or memory file already in the VM's page cache. "Caches dropped" runs first write `3` to `/proc/sys/vm/drop_caches` in the VM. The VM's disk is a file on the Mac, so a read the VM sees as a disk read may still come from macOS's own cache.

## How to run

```sh
measurements/compute-fork/run.sh             # full run, on mains power, from a clean tree; output to results/
measurements/compute-fork/run.sh --quick     # every method once, 10 copies; output to quick-results/ (ignored by git)
measurements/compute-fork/run.sh --hunt N [MS [BUILD]]  # Firecracker series probed during the restore, every
                                             # copy traced, until N copies took MS ms or more (default 1,000, at most
                                             # 12 series), both builds or only BUILD (go or python); output to
                                             # hunt-results/ (ignored by git), with trace-report.md
```

A hunt runs no timed restores, cold starts or memory phases, so its figures are observations from a test run and not results.

The host-side tests need no VM: `cd measurements/compute-fork/vm && python3 -I -m unittest discover -p 'test_*.py'`. `test_run_sim.py` runs `run.sh` with `../lib` beside it and stand-ins for Lima, `pmset`, the guest's `systemctl`, `journalctl` and `dpkg`, and the VM scripts; the guest-quiet helper's own tests are `python3 -I measurements/lib/test-guest-quiet.py`. `test_pipe_guard.py` is one of them: it fails on any shell pipeline in this slice's `.sh` files whose last stage stops reading early (`| grep -q`, `| grep -m`, `| head`, `| sed q`, `| awk exit`, `| read`), because under `pipefail` such a pipeline fails with status 141 when the writer is still writing after a match. The safe form is `out=$(cmd) && grep -q pat <<<"$out"`; a line that is safe on purpose carries `# pipe-ok: <reason>`. It reads only `.sh` files, so shell inside other files is not covered.

`run.sh` creates the VM from `lima.yaml` if it is missing, starts it if it is stopped (and stops it again afterwards), copies the tracked files of this directory, except `results/` and this README, into it, and checks that a SHA-256 over them is the same inside the VM; the README is not run, so it is not in the hash. It then runs `vm/setup.sh` (installs packages inside the VM, downloads Firecracker and its guest images with pinned SHA-256s, builds the binaries, images and microVM disk), `vm/versions.sh`, `vm/measure.sh` and `vm/summarize.py`, and copies the results back into a temporary directory. It runs itself under `caffeinate -i` so that the Mac does not idle-sleep, because a sleeping host pauses the VM and every timing taken across the pause is wrong. `versions.txt` records the commit, the number of uncommitted changes, the source hash, the guest's package state from the measurement's start to its end, the measurement's start and end times, the power source, the host's `Sleep` entries in `pmset -g log` over the measurement, and Lima's machines at the start and the end.

A full run is only valid with the Mac to itself. While it runs, `run.sh` records the host's load averages and the state of every Lima machine named `mf-*` (and a count of the others) every 30 s into `lima-machines-during-run.txt`, and again at the end. The sampler has limits: a machine Running for less than 30 s between two samples is not seen; Lima machines not named `mf-*` are counted, not tested; and Colima profiles and Docker Desktop are not in Lima's machine list at all.

`run.sh` refuses to start, and measures nothing, when `limactl` is missing, when the files in the VM do not match the source hash, when `vm/setup.sh` fails, or when `vm/versions.sh` fails (which it does when KVM does not run in the VM). A full run is also refused when the host is not on mains power, when Lima's machine list cannot be read, when another `mf-*` machine is Running, or when this directory, `../lib/guest-quiet.sh` or `../lib/guest-quiet.py` (which run in every run) has uncommitted changes.

Before `vm/setup.sh`, `run.sh` masks the guest's automatic package jobs (`apt-daily`, `apt-daily-upgrade`, `unattended-upgrades`) and waits out one that is running, and it checks the guest's package state from just before `vm/measure.sh` to just after it ([`../lib/README.md`](../lib/README.md), "guest-quiet"). Every run, a quick run and a hunt too, is refused when the units cannot be masked or the guest is not quiet at the start. It is rejected as below when the dpkg status, the apt, dpkg or unattended-upgrades logs or the apt periodic stamps changed, an apt job ran, or any of these could not be read; `versions.txt` records the verdict.

After the measurement, `run.sh` exits 1 and leaves `results/` (or `quick-results/`, `hunt-results/`) as it was, with the output kept in the temporary directory it names, when:

- `vm/measure.sh` exits non-zero: on an error, or on a failed check, which is a wrong counter, instance id or checksum in an answer, a restore command that failed, a negative duration, copies that are not independent, a wrong answer to `/dirty`, a CRIU source holding a TCP socket other than its listener (and kernel TIME-WAIT entries) at checkpoint, a permanent neighbour entry left before a copy that is not pinned, a permanent entry that cannot be set at all, or a guest diagnostic that prints nothing. Failed copies, missing diagnostic readings and lost pins are counted, not failed checks; `run.sh` prints the counts last.
- `pmset -g log` cannot be read or shows a host sleep during the measurement;
- `vm/summarize.py` (or, for a hunt, the trace report) fails, or an output file or directory is missing in the VM;
- the output names the local user or carries the battery's id. (The output is committed, and Lima names the VM's user after the host's.) The search runs in the C locale: in a UTF-8 locale the host's grep finds no match on a line after a byte that is not valid UTF-8, and every pattern is ASCII.

A full run is also rejected in the same way, and a quick run or a hunt only prints a note, when another `mf-*` machine was Running in any sample or at the end, when a sample or the final listing could not read Lima's machine list, when the sampler died, or when the samples left a gap of more than 75 s (one late sample is tolerated; two missing in a row are not).

`results/` holds the full run:

- `samples.jsonl`: one JSON object per measurement, ending with an `end` record that holds the run's counts;
- `summary.md` and `summary.json`: computed from `samples.jsonl` and `conntrack-events.txt` by `vm/summarize.py`;
- `measure.log`;
- `versions.txt` (among its lines the commit, the uncommitted changes in this directory and the guest-quiet helper, the source hash, and the helper's two SHA-256s, which are not in the source hash);
- `conntrack-events.txt`;
- `lima-machines-during-run.txt`;
- `timesync-journal.txt`: the VM's clock services' journal (chrony, systemd-timesyncd, and the Lima guest agent's clock lines), which shows whether and when the VM's wall clock was set during the run. Durations use the monotonic clock; the wall clock places conntrack events and packet captures;
- `pcap/`: the raw captures of captured copies that were slow or failed;
- `console/`: the Firecracker logs (with the guest's console) of copies that were slow or failed.

To recompute the summaries from the samples without measuring again, run `vm/summarize.py <dir>` in the VM on a directory holding `samples.jsonl` and `conntrack-events.txt`.

## What this does not cover

- **Bare-metal KVM.** The microVM runs under nested virtualisation (Firecracker inside a Lima VM on Apple silicon). Its cold boot and every touch of a restored guest's memory pay for the nesting: in `summary.md`'s *What a cold start is made of*, the SHA-256 of the data set takes 63 ms [63–71] in the Lima VM and 2,656 ms [1,429–3,013] in the microVM guest, and reading it from disk 20 ms [20–21] against 10,787 ms [8,858–16,252]. How much of a restore's time is nesting cost was not separated, so the Firecracker restore and cold-boot times cannot be set against CRIU's as they would compare on a KVM host.
- **More CRIU copies.** CRIU stopped at 13 or 14 copies in every series, at the 400 MiB MemAvailable reserve of the 4 GiB VM, because each copy holds its own 202–210 MiB. Firecracker reached the 50-copy target. Neither method was measured beyond these counts, nor in a larger VM.
- **Why some slow copies were slow.** The *plain* series, which give the Firecracker headline, carry no diagnostic, so their slow copies are not labelled. They match the traced *during* copies only by counters, which is a correlation. A tap0 drop and an ARP discard rose in 26 of the 27 slow *plain* copies and in 20 of the 21 slow *during* copies (`results/summary.md`, "Slow copies against drops"). The python copies slow without an ARP discard are labelled *vCPU wait* when traced, which says which wait brings them under the line, not what caused it. Steal read 0 in every reading, so whether the host's CPUs were shared with something else cannot be seen from inside the VM.
- **Memory once copies run.** The PSS per further copy is measured after reads only. Writes make pages private: each 64 MiB written adds 64.0–73.0 MiB of PSS per copy (medians) in both methods (`summary.md`, *Memory after writes*), so a copy that rewrites its state loses Firecracker's sharing in proportion. The kernel memory each copy adds (page tables, KVM's stage-2 tables, stacks, slab: 1.5–2.1 MiB per Firecracker copy and 0.2–0.8 MiB per CRIU copy, medians, same section) is outside PSS.
- **A truly cold disk.** "Caches dropped" empties the Lima VM's page cache only; the VM's disk is a file on macOS, whose cache can still serve the read.
- **CRIU without Podman.** Every CRIU figure includes Podman's and crun's own work (container creation, network setup, port publishing). CRIU's own restore time is listed separately but was not measured on its own with `criu restore`.
- **Lazy restore.** Neither CRIU's lazy pages nor Firecracker's userfaultfd memory backend was tried; both restore methods map or copy the whole image up front.
- **Cloud Hypervisor**, huge pages, and microVMs with more than one vCPU or other memory sizes.
- **Open connections across a snapshot.** Both builds turn off keep-alive and the snapshots are taken while no request is open. A service holding client or database connections would need CRIU's TCP repair (`--tcp-established`) or reconnection logic, and its copies would all try to use the same connections.
- **Unique identity after restore.** Copies keep the source's instance id, random state and any secrets generated before the snapshot. Nothing here re-seeds them.
- **Python servers in general.** The Python subject is one specific server (single-threaded `http.server`, no read timeout): one connection whose request never arrives blocks every later one. The Go server reads each connection in its own goroutine, so such a connection blocks only itself. Other servers behave differently.
