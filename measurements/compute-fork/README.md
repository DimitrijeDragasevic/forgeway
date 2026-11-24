# compute-fork

**Question.** How long from "restore" until a running service answers its first request, compared with starting it cold, and does the restored copy keep what it had in memory? How much memory do many copies of one snapshot share? (Slice 2 of `docs/plans/fork-replay-measurements.md`.)

## Results

These results are provisional. They come from one full run of `run.sh`, from 05:33 to 06:14 host time on 2026-11-24, and every number below is in `results/summary.md`. The run made 5 timed runs per cell and 5 series of copies. Other measurement slices were running in their own VMs on the same Mac at the time, and the microVM ran under nested virtualisation (see "What this does not cover"). Each cell shows the median and, in brackets, the min and max of 5 runs, with caches warm. The caches-dropped figures are in `results/summary.md`.

| Method | Build | Cold start to first 200 | Restore to first 200 | Restore command returned | 1st / 10th / 50th copy | Copies reached | Memory with the most copies | Snapshot | State kept |
|---|---|---|---|---|---|---|---|---|---|
| Podman + CRIU | Go | 224 ms [171–325] | 203 ms [191–391] | 267 ms [219–415] | 209 / 243 ms / not reached | 12 | 12 copies: 2432 MiB PSS, 202.7 MiB per copy, of which 202.4 MiB private | 202.1 MiB | 71 of 71 |
| Podman + CRIU | Python | 202 ms [185–208] | 218 ms [208–264] | 237 ms [226–347] | 208 / 241 ms / not reached | 12 | 12 copies: 2521 MiB PSS, 210.1 MiB per copy, of which 209.6 MiB private | 209.0 MiB | 71 of 71 |
| Firecracker | Go | 16630 ms [14577–19561] | 256 ms [198–284] | 8 ms [7–12] | 246 / 260 / 310 ms | 50 | 50 copies: 410 MiB PSS, 8.2 MiB per copy, of which 3.4 MiB private; 238 MiB of shared file pages | 512.0 MiB | 261 of 261 |
| Firecracker | Python | 22007 ms [20618–22761] | 230 ms [213–252] | 9 ms [9–20] | 220 / 236 / 239 ms | 50 | 50 copies: 411 MiB PSS, 8.2 MiB per copy, of which 3.4 MiB private; 242 MiB of shared file pages | 512.0 MiB | 261 of 261 |

The headline time is "Restore to first 200". It runs from the moment the restore command starts to the first HTTP 200. "Restore command returned" is the same restore, timed to when its command exited. "State kept" counts every restore and every copy, the untimed warm-up included.

**What the results show.**

- **CRIU restore against cold start (Podman).** For this subject, restoring with CRIU is not faster than a cold start. The medians are 203 ms against 224 ms for Go and 218 ms against 202 ms for Python, and the ranges overlap.
  - A restore skips the service's own start-up work, which takes 107 ms for Go and 103 ms for Python.
  - It adds Podman's restore instead, 246 ms and 214 ms by Podman's own figure. Of that, crun takes 92 ms and 113 ms, and CRIU itself 63 ms and 79 ms.
  - The copy answers before `podman container restore` returns, by a median of 25 ms for Go and 24 ms for Python.
  - With caches dropped, restores take 241 ms and 327 ms, and cold starts 208 ms and 264 ms. One Go cold start with caches dropped took 5,211 ms.
- **Firecracker restore against cold boot.** A Firecracker restore reaches its first 200 in 256 ms for Go and 230 ms for Python. A cold boot takes 16.6 s and 22.0 s.
  - The cold boot is slow because the guest is nested. Reading the 200 MiB data set takes 15,806 ms in the microVM guest and 18 ms in the Lima VM. SHA-256 of it takes 3,214 ms and 72 ms. The diagnostics table in `results/summary.md` has each step.
  - The restore command returns after 8–9 ms. The first 200 comes a median of 216–249 ms after that, with caches warm. What the copy does in that time was not measured.
- **State.** Every restore and copy kept its state:
  - counter 42, the source's instance id, and the data set's SHA-256;
  - a `/verify` re-hash of the 200 MiB in memory that matched.

  Copies were independent in all 5 series for every method and build. Every cold start passed its checks with counter 0.
- **Memory.** With the most copies, a CRIU copy uses about 25 times the PSS of a Firecracker copy.
  - **CRIU copies share almost nothing.** Each copy is 202.7 MiB of PSS for Go and 210.1 MiB for Python, almost all of it private anonymous memory. For 12 copies, MemAvailable dropped by 2,405 MiB and 2,473 MiB.
  - **CRIU copies are limited by memory.** Every series stopped at 12 copies, because one more would have left less than 400 MiB available in the 4 GiB VM.
  - **Firecracker copies share their memory file through the page cache.** Fifty copies used 410 MiB and 411 MiB of PSS together, or 8.2 MiB each. Of that, 3.4 MiB per copy is private, and MemAvailable dropped by 255 MiB and 264 MiB.
  - **A cold-booted microVM is far larger.** It held 453 MiB (Go) and 468 MiB (Python) of PSS, almost all of it anonymous.
- **Snapshots.**
  - **CRIU:** the checkpoint archive is about the size of the process's memory, 202.1 MiB and 209.0 MiB. It took 721 ms and 828 ms to create.
  - **Firecracker:** the snapshot holds the whole 512 MiB of guest memory, however much of it the service uses. It took 606 ms and 475 ms to create.
- **Many copies.** Later copies take slightly longer than the first one:
  - **CRIU:** the 10th copy took 243 ms and 241 ms, against 209 ms and 208 ms for the 1st.
  - **Firecracker:** the 50th copy took 310 ms and 239 ms, against 246 ms and 220 ms for the 1st.
  - **Unexplained slow copies:** in some Firecracker series, the 10th or 50th copy took up to 1.2–1.3 s. The cause was not investigated.
- **Network identities.** Every CRIU copy got a new Podman bridge address and its own published port when it was restored. Every Firecracker copy came back with the same guest address and MAC, so each one ran in its own network namespace with a unique outside address and DNAT. Details are under "Network identity of copies" below.

**Wedged copy: observed once, in an earlier run, not reproduced.**

- **The observation.** In a full run started at 04:41, one Python CRIU copy answered its first request, 307 ms after `podman container restore` started, with the snapshot's state. Then it stopped answering:
  - its restore command returned only at 1,984 ms;
  - its `/verify` got no answer in 120 s;
  - the copy held two accepted connections on which no request had arrived, plus the queued `/verify`;
  - its only thread was blocked in a socket read.

  That run is not the accepted one. The evidence it collected is in `results/earlier-run-wedge-observation.txt`.
- **Why only the Python build can wedge this way.** The Python server reads one connection at a time with no read timeout, so one connection whose request never arrives blocks every later one. The Go server reads each connection in its own goroutine, so a connection like that blocks only itself. A server with one thread per connection would instead leak one stuck thread per such connection.
- **In the accepted run, it did not recur.** There were 0 wedged copies in every table. For the Python build under CRIU that covers 71 restores and copies, plus 40 trials of the comparison below (20 in each mode).
- **What the comparison found.** In *during* mode, the restore removed connection-tracking entries for 313 (Go) and 336 (Python) connection attempts the copy never answered. These are probes sent before the copy was listening.
  - In one Go trial, 27 entries of connections that had already closed (CLOSE or TIME_WAIT) were removed, 0.2 ms before the restore command returned.
  - No entry of a connection that was still open was removed in any trial of either build.
- **The cause stays a hypothesis.** The hypothesis is that the wedge came from the removal of entries for open connections while the restore was still setting up the network. No copy wedged and no such entry was removed, so the comparison neither proved nor disproved it.
- **What differed in the 04:41 run:**
  - another slice's measurement started in the same second;
  - four measurement VMs were reported busy on the host;
  - timed cold starts and restores ran in blocks instead of alternating;
  - its restore command took 1,984 ms, against 193–243 ms in the 80 comparison trials here.

  Host load was not recorded in either run.

## Method

**Machine.** Mac16,5 (Apple M4 Max, 14 CPUs, 36 GiB), macOS 26.6.2, Lima 2.3.0. Everything runs in the Lima VM `mf-compute-fork` (`lima.yaml`): Ubuntu 26.04 arm64, `vz` driver, 4 CPUs, 4 GiB memory, `nestedVirtualization: true`, no host directories mounted. With nested virtualisation on, `/dev/kvm` appears in the VM (guest kernel 7.0: "CPU: All CPU(s) started at EL2", KVM initialises with a GICv3); `results/versions.txt` records the lines.

**Subject.** A small HTTP service that, at start, reads a 200 MiB data set (a fixed AES-CTR keystream, the same on every run) into memory, takes its SHA-256 and a random instance id, and only then listens on port 8080. It keeps a counter in memory. Two builds with the same API: a static Go binary (`src/svc-go`, `net/http`, one goroutine per connection) and a Python 3.12 process (`src/svc-py`, the standard library's `http.server.HTTPServer`: one thread that serves one connection at a time, with no read timeout). Both turn off keep-alive.

- `GET /state`: counter, SHA-256 taken at load, instance id.
- `POST /inc`: adds 1 to the counter.
- `GET /verify`: re-hashes the 200 MiB the process holds in memory.

**Methods.**

1. **Cold container start** (baseline): `podman run -d` of an image holding the service and the data set. Podman 5.7, crun 1.21, rootful.
2. **CRIU**: `podman container checkpoint --export --compress none` of a running container once, then `podman container restore --import` of that archive for every copy. Podman drives crun, which drives CRIU 4.2.
3. **Firecracker microVM** (v1.18.0, guest kernel 6.1 and Ubuntu 24.04 root filesystem from Firecracker's CI, 1 vCPU, 512 MiB): cold boot from the kernel, and a full snapshot (`/snapshot/create`) restored with `/snapshot/load`, the memory file mapped by Firecracker (`backend_type: File`). The guest's PID 1 (`vm/guest-init.sh`) sets the network and becomes the service. Cloud Hypervisor was not tried, because Firecracker ran.

The Python build uses the same root filesystem in every method: Firecracker's CI image is imported as the base of the Python container image and is also the microVM's disk.

**Clock.** `mftool probe` (`src/mftool`) records the time, starts the start or restore command, and from then on sends a new `GET /state` every 2 ms without waiting for earlier ones (so a request lost while the target is not up yet does not hold the clock back), until one answers 200. That moment is the time to first response. It is the same code for every method. For Firecracker the command is `mftool fc-boot` or `mftool fc-restore`, which start `firecracker` in the copy's network namespace and, for a restore, make the `/snapshot/load` call.

**State check.** Before each snapshot the source is advanced to counter 42 with 42 `POST /inc` requests. For every restore and every copy the script checks that the first response carries counter 42, the source's instance id and the data set's SHA-256, that the restore command exited 0, and then that `/verify` re-hashes the 200 MiB in memory to the same SHA-256. Cold starts are checked the same way with counter 0. A copy that passes the first-response checks but does not answer `/verify` within 30 s is counted and listed as **wedged**, not as failed: it held its state, and it then stopped answering. The 30 s limit only bounds how long a wedge costs the run, because a wedged copy never recovers. In the accepted run, the slowest `/verify` that did answer took 11.1 s, in a microVM (`verify_ms` in `results/samples.jsonl`). Under CRIU the slowest took 93 ms. Every other request the harness makes has a 10 s limit. Each of these makes `run.sh` exit non-zero: a wrong counter, instance id or checksum, a failed command, a failed independence check, a CRIU source that holds any TCP socket other than its listener (and kernel-owned TIME-WAIT entries) at checkpoint, a guest diagnostic that prints nothing, and a console that was to be kept but is missing. A wedge does not stop or fail a full run. The wedged copy stays in every timing, is counted in the state table and the end record, and is listed with its guest console's stall lines. It is left out only of the independence check, which needs copies that answer.

**Probing during the restore against after it.** At the end of the run, for each build, one CRIU copy at a time is restored from the same checkpoint, checked, and removed, 20 times in each of two modes, alternating: *during* (the probe starts with `podman container restore`, as everywhere else) and *after* (the restore command runs to completion, then the probe starts). `conntrack -E` records connection-tracking events for the whole phase into `results/conntrack-events.txt`. For each trial, `vm/summarize.py` counts the entries for the copy's address that were destroyed between the restore command starting and returning, in three groups:

- attempts the copy never answered (`[UNREPLIED]`);
- answered connections that had already closed (CLOSE or TIME_WAIT);
- answered connections that were still open (any other state).

The third group is the one the wedge hypothesis needs: it would leave a client and the copy disagreeing about an open connection. In *after* mode nothing connects before the restore returns, so all three groups are 0 there. The comparison between the two modes is the wedge count.

**Copies.** From one snapshot, copies are restored one after another and all stay running; each is checked and runs `/verify` (so each has read its whole data set) before the next one. After the last copy, the script advances copy 1 and checks that copies 2 and N still return 42. The target is 50 copies; a series stops early when MemAvailable would fall below a 400 MiB reserve with one more copy, and that stop is recorded.

**Firecracker copy series: three probe modes.** For each series number and build there are three Firecracker series. *During* and *pinned* alternate which goes first, and *after* follows them.

- *During*: the probe starts with the restore command, as everywhere else.
- *Pinned*: as *during*, but with a permanent neighbour entry for the guest's address set in the copy's namespace before the restore. The namespace then never has to resolve the guest's address. This is the only difference from *during*, and it is set outside the timed interval, like the rest of the network setup.
- *After*: the probe starts once the restore command has returned.

**Per-copy diagnostics (Firecracker copies).** Every 5th copy of a series (1, 6, 11, …) has `tcpdump -i any` running in its namespace from before the restore until the first answer. A capture on the tap shows only frames that reached the driver's taps, not frames dropped before them. The odd-numbered copies (1, 3, 5, …) of every series, in all three modes, are *traced*, from before the restore command until the first answer, and carry these diagnostics:

- **Kernel tracing.** A tracefs instance with the monotonic clock records:
  - the neighbour table's events for tap0;
  - every ARP frame queued to tap0;
  - every ARP frame the kernel dropped, with where and why;
  - a kprobe on the entry of `dev_activate`, the function that makes tap0's queue accept frames. It swaps in the queueing discipline a little after its entry, so a frame queued a few microseconds after the kprobe can still be dropped.

  The events are enabled only while a traced copy runs, and `vm/neigh_trace.py` turns each trace into JSON.
- **Firecracker's network-device metrics.** They are configured with `PUT /metrics` before the load call, so this one API call falls inside the timed interval.
- **Per-thread CPU time of the Firecracker process at the first answer:** time on a CPU and time waiting for one, from schedstat.
- **The process's minor and major page faults.**
- **The VM's pressure-stall figures** (`/proc/pressure/cpu`, `io`, `memory`), read before the restore command and at the first answer.
- **What had the VM's CPUs** (`vm/cpu_use.py`), read just before the restore command and just after the first answer, both outside the timed interval:
  - the machine's CPU split from `/proc/stat`, steal included (time the hypervisor ran something else while a vCPU of this VM wanted to run; it reads 0 when the hypervisor does not report it);
  - the time on a CPU over the interval, from each thread's schedstat (a process or thread is the same one in both readings when its id and start time match, since a kernel worker's name changes with the work queue it runs for), of this copy's vCPU and VMM threads, of every other Firecracker copy (the sum, how many used 1 ms or more, and the five busiest with their copy numbers), and of every other process alive at the end, by name;
  - the busy time not found in a process alive at the end (processes that ended in between, such as the harness's short-lived commands, and the two readings' own processes; tracing has no process of its own and is charged to the task it runs in);
  - the probe's and the restore command's own CPU time, which `mftool probe` reports.

`versions.txt` and the run's config record KVM's `halt_poll_ns` in the VM: how long a halted vCPU's thread keeps polling on its CPU before it sleeps, which is how an idle copy can still use CPU time.

The even-numbered copies, the timed restores and the write-load copies have none of these. Comparing them with the traced copies shows whether the diagnostics move the times. A copy whose first answer took more than 1 s keeps its raw capture (if it was captured). It also keeps its Firecracker log, which holds the guest's console, and so does a wedged copy. Once the copy is stopped, a `console` record lists the guest kernel's stall lines from it (soft lockups, RCU stalls, hung tasks).

**Classifying the slow copies.** `vm/neigh_trace.py` (`classify`) gives each traced copy of 1,000 ms or more two flags, which can both be set:

- *Address resolution* (`arp_delayed`): the first ARP solicitation after Firecracker's attach flushed the unresolved entry was dropped by the kernel, and the entry was then left to the retransmission timer. The drop is the signal, not the frame's time against the `dev_activate` kprobe, for the reason given above.
- *vCPU kept waiting* (`vcpu_wait_reference`): the copy's vCPU thread waited on the run queue longer than any traced copy under 1,000 ms did in the same run. The report states that reference value and how many copies it is taken over.

A traced copy with neither flag is *neither*. A copy without address resolution whose vCPU wait was not read is counted apart. Untraced copies cannot be flagged. For each flagged copy the report gives the first answer, the vCPU's and the VMM thread's waits, and the part of the first answer that neither wait accounts for: the first answer less the larger wait, since the two can overlap. That remainder is reported, not explained. What was seen with a slow copy is listed beside it, but no flag is defined by it: when the entry became valid, the requests that timed out, Firecracker's count of missing receive buffers, tap0's dropped frames, whether the copy wedged, and the guest's stall lines.

The report also predicts the share of slow copies: the mean window from the flush to the activation, divided by the mean interval between the probe's requests. Because the activation is timed at the function's entry, the window and so the prediction run slightly short.

**Time to first answer against copies alive.** Copy k of a series is restored while copies 1 to k-1 still run, so the copy number is the number of copies alive. `summary.md` gives, per method, build and probe mode, for each band of ten copy numbers: the median and the longest first answer of the copies without diagnostics, and how many took 1,000 ms or more. The VM's CPU count (`vm_cpus` in the config record) is stated beside the table, since each Firecracker copy has one vCPU.

**Write load.** Groups of 1 and 8 copies (CRIU and Firecracker) are restored, then each copy writes 64 MiB of new memory (`POST /dirty`), and memory is sampled before and after the writes. This shows how much of the sharing between copies is left once they write.

**Memory.** Proportional set size (PSS, from `/proc/<pid>/smaps_rollup`) summed over the processes holding the copies: a page shared by k processes counts 1/k to each, so the sum is what the copies use together, not the sum of resident sizes. For Podman the process is the service (conmon is reported separately); for Firecracker it is the `firecracker` process, which includes the guest's memory. The drop in MemAvailable since before the first copy is recorded alongside.

**Network identity of copies.**

- *CRIU through Podman*: every `podman container restore --import … --name cpN` creates a new container with its own network namespace and a new address from Podman's bridge (10.88.0.x), and `--publish 127.0.0.1:<port>:8080` gives each copy its own host port, replacing the mapping stored in the checkpoint. This works because the service's only socket at checkpoint time is a listening socket bound to 0.0.0.0, which CRIU re-creates in the new namespace; keep-alive is off in both builds so no established connection is open at checkpoint. Copies that had open connections would need CRIU's TCP repair (`--tcp-established`) and the old address.
- *Firecracker*: every copy comes back with the guest address 172.16.0.2, the same MAC, and expects a tap named `tap0`, because those are inside the snapshot. Each copy therefore runs in its own network namespace `mfN` containing a `tap0` with the gateway address 172.16.0.1 and the same tap MAC every time (otherwise the gateway entry in the guest's ARP cache, taken into the snapshot, points at a MAC that no longer exists), plus a veth pair to the VM's root namespace with an address unique to the copy, 10.210.N.2. A DNAT rule in the namespace forwards 10.210.N.2:8080 to 172.16.0.2:8080. The namespaces are created before the clock starts (time recorded in the results).
- *Both*: a copy is a clone of the process memory, so everything generated before the snapshot is identical in every copy. The instance id shows it: every copy reports the source's id. Random seeds, generated identifiers and session keys taken before the snapshot are shared the same way.

**Order and caches.** For each build the snapshot is taken first. Then one untimed warm-up cold start and one untimed warm-up restore run. After that, the timed cold starts and restores alternate: in odd-numbered runs the cold start goes first, in even-numbered runs the restore goes first. Nothing about the order favours one method. "Caches warm" runs therefore find the image, archive or memory file already in the VM's page cache. "Caches dropped" runs first write `3` to `/proc/sys/vm/drop_caches` in the VM. The VM's disk is a file on the Mac, so a read the VM sees as a disk read may still come from macOS's own cache.

## How to run

```sh
measurements/compute-fork/run.sh             # full run, on mains power, from a clean tree; output to results/
measurements/compute-fork/run.sh --quick     # every method once, 10 copies; output to quick-results/ (ignored by git)
measurements/compute-fork/run.sh --hunt N [MS [BUILD]]  # Firecracker series probed during the restore, every
                                             # copy traced, until N copies took MS ms or more (default 1,000, at most
                                             # 12 series), both builds or only BUILD (go or python); output to
                                             # hunt-results/ (ignored by git), with trace-report.md
```

A hunt runs no timed restores, cold starts or memory phases, so its figures are observations from a test run and not results. Every hunt so far ran while other Lima machines were Running on the same Mac, so its figures come from a shared host.

A full run is only valid with the Mac to itself. While it runs, `run.sh` records every Lima machine's state every 30 s into `lima-machines-during-run.txt`, and again at the end. It rejects the run if any sample shows another `mf-*` machine Running. Quick and hunt runs only print a note.

`versions.txt` records the commit, the number of uncommitted changes, and a SHA-256 over the tracked files of `vm/` and `src/`, checked again inside the VM. A full run needs 0 uncommitted changes.

`run.sh` creates the VM from `lima.yaml` if it is missing, starts it if it is stopped (and stops it again afterwards), copies `vm/` and `src/` into it, runs `vm/setup.sh` (installs packages inside the VM, downloads Firecracker and its guest images with pinned SHA-256s, builds the binaries, images and microVM disk), then `vm/measure.sh`, `vm/versions.sh` and `vm/summarize.py`. It copies the results back into a temporary directory. `run.sh` runs itself under `caffeinate -i` so that the Mac does not idle-sleep, because a sleeping host pauses the VM and every timing taken across the pause is wrong. After the measurement it looks for `Sleep` entries in `pmset -g log` between the measurement's start and end. It writes what it found, the start and end times, the power source, and the host's model, macOS and Lima versions into `versions.txt`. Only when the host did not sleep does the temporary directory replace `results/` (or `quick-results/`); otherwise the run exits non-zero and leaves the output where it was. `run.sh` also exits non-zero if any check above failed, or if the output contains the local user name. (The output is committed, and Lima names the VM's user after the host's.)

`results/` holds the full run:

- `samples.jsonl`: one JSON object per measurement;
- `summary.md` and `summary.json`: computed from `samples.jsonl` by `vm/summarize.py`;
- `measure.log`;
- `versions.txt`;
- `conntrack-events.txt`;
- `lima-machines-during-run.txt`;
- `pcap/`: the raw captures of captured copies slower than 1 s;
- `console/`: the Firecracker logs (with the guest's console) of copies slower than 1 s and of wedged copies.

It also holds `earlier-run-wedge-observation.txt`, notes kept from an earlier run that is not the accepted one. `run.sh` carries `earlier-run-*` files over when it replaces the directory. To recompute the summaries from the samples without measuring again, run `vm/summarize.py <dir>` in the VM on a directory holding `samples.jsonl` and `conntrack-events.txt`.

## What this does not cover

- **Bare-metal KVM.** The microVM runs under nested virtualisation (Firecracker inside a Lima VM on Apple silicon). Its cold boot and the first touches of a restored guest's memory are much slower here than they would be on a KVM host; the diagnostics table shows by how much for each step. Restore times, which hardly touch guest memory before the first response, are less affected, but they were not measured on bare metal either.
- **Timings with the machine to itself.** Two other slices' VMs were running on the same Mac for most of the committed run: one until 06:01 and one until 06:11, against a run that ended at 06:14. Their Lima logs show this, but what they were doing in that time is not known. Every time here is therefore provisional. The Mac was on battery, as `results/versions.txt` records.
- **A truly cold disk.** "Caches dropped" empties the Lima VM's page cache only; the VM's disk is a file on macOS, whose cache can still serve the read.
- **CRIU without Podman.** Every CRIU figure includes Podman's and crun's own work (container creation, network setup, port publishing). CRIU's own restore time is listed separately but was not measured on its own with `criu restore`.
- **Lazy restore.** Neither CRIU's lazy pages nor Firecracker's userfaultfd memory backend was tried; both restore methods map or copy the whole image up front.
- **Cloud Hypervisor**, huge pages, and microVMs with more than one vCPU or other memory sizes.
- **Open connections across a snapshot.** Both builds turn off keep-alive and the snapshots are taken while no request is open. A service holding client or database connections would need CRIU's TCP repair (`--tcp-established`) or reconnection logic, and its copies would all try to use the same connections.
- **Unique identity after restore.** Copies keep the source's instance id, random state and any secrets generated before the snapshot. Nothing here re-seeds them.
- **Python servers in general.** The Python subject is one specific server (single-threaded `http.server`, no read timeout). Other servers wedge differently or not at all; see the wedged-copy finding above.
