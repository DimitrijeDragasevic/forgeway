# restore-network

**Question.** What does a Firecracker restore cost once the copy's network is set up inside the timed window, and how much of that does a pool of ready-made network namespaces take away? What happens to a TCP connection the guest held to a database when the guest is restored next to a forked database on the same address, and do a client retry or a snapshot that takes the database too fix it? Can CRIU checkpoint a service built with Go 1.24 or later, whose listeners ask for MPTCP by default, and does `GODEBUG=multipathtcp=0` change that? (Follow-up to slice 2, compute-fork, of `docs/plans/fork-replay-measurements.md`, which set up every copy's network before its clock started.)

## Results

Full run of 2026-11-27. Timings in ms, median [minimum–maximum] (n). Every window runs from just before the restore command to the first 200 from `GET /state`. Every figure is from `results/summary.md` (the same values, unrounded, in `results/summary.json`) unless another file is named.

**Restores with their network** (`results/summary.md`, "Restores with their network"):

| part | series cold | series pool | single cold | single pool |
|---|---|---|---|---|
| restore command start to first answer | 274.31 [215.98–347.74] (50) | 253.25 [183.70–403.06] (50) | 273.36 [253.27–300.26] (5) | 224.51 [219.55–272.72] (5) |
| network: setup steps (cold) or claim (pool) | 24.79 [18.96–34.88] (50) | 0.01 [0.01–0.05] (50) | 22.31 [20.42–25.80] (5) | 0.01 [0.01–0.02] (5) |
| command start to Firecracker start | 25.71 [19.97–36.29] (50) | 0.95 [0.79–1.42] (50) | 23.15 [21.36–26.63] (5) | 0.99 [0.83–1.05] (5) |
| Firecracker start to API socket | 1.62 [0.76–3.97] (50) | 1.59 [1.34–2.09] (50) | 1.35 [0.71–1.95] (5) | 1.54 [1.52–1.58] (5) |
| snapshot load | 4.33 [2.96–9.38] (50) | 3.93 [2.77–6.69] (50) | 4.49 [2.74–7.16] (5) | 3.44 [3.10–4.52] (5) |
| snapshot loaded to first answer | 241.44 [189.44–317.42] (50) | 246.54 [178.01–395.58] (50) | 241.30 [221.54–272.89] (5) | 218.43 [213.75–265.68] (5) |
| first copy of a series | 294.00 [256.40–347.09] (5) | 264.80 [244.51–403.06] (5) | – | – |
| last (10th) copy of a series | 284.62 [253.88–322.42] (5) | 265.03 [237.55–273.31] (5) | – | – |
| failed copies | 0 | 0 | 0 | 0 |

- The cold network setup costs a median 24.79 ms in a series and 22.31 ms for a single copy, and a pool claim costs 0.01 ms. Setting up a pool entry, done before the window, takes 20.07 [15.53–28.30] (55), and a copy's teardown, outside every window, takes 13.28 [7.78–21.65] (129).
- Most of every window comes after the snapshot load. Median whole windows are 274.31 and 253.25 (series cold and pool) and 273.36 and 224.51 (single cold and pool). From the loaded snapshot to the first answer they are 241.44, 246.54, 241.30 and 218.43.
- In a series the medians differ by 21.06 ms (274.31 against 253.25), close to the setup cost.
- For single copies the medians differ by 48.85 ms (273.36 against 224.51). That is within this run's own noise at n = 5. Two restores that are treated the same up to their call, dbext stale and dbext retry (both from the pool, n = 5 each), differ by 57.90 ms in median restore total (269.08 against 211.18).
- Of the 14 cold steps (`results/summary.md`, "Cold setup steps", n = 55 each), making the namespace (2.42) and adding the veth pair (2.09) are the largest medians. Every other step's median lies between 1.08 and 1.73.
- No trend with the number of copies alive was measured; each position in a series has n = 5. The last copy's median is 284.62 cold and 265.03 pool, against 294.00 and 264.80 for the first. The first copy is itself among the slowest positions. The tenth is 12.07 ms (cold) and 15.45 ms (pool) above the median of copies 2 to 9 together (n = 40 each; per-copy totals in `results/samples.jsonl`).
- `copies_alive_at_last` in `results/summary.json` is 10 for both modes. It is the highest copy number that answered, one value per mode (`vm/summarize.py`, lines 74–78), not a count of how many of copies 1 to 9 were still alive.

**Held database connection** (`results/summary.md`, "Held database connection"; 5 calls each):

| case | outcome | restore total | call |
|---|---|---|---|
| database outside, no retry (*stale*) | reset x5 | 269.08 [203.76–336.37] | 6.43 [5.31–9.70] |
| database outside, client retry | remedy_ok x5 | 211.18 [193.33–271.36] | 35.28 [31.33–56.37] |
| database inside the snapshot (*cosnap*) | ok x5 | 207.49 [207.35–293.01] | 39.17 [24.87–77.33] |

- A restored guest's connection to a forked database on the same address is reset on its first use, in every one of the 5 calls. In all 5 stale records the forked database's value after the call is still 3, with 0 connections accepted, so the call was not applied (`results/samples.jsonl`, `fork_after`).
- One retry that redials fixes it: the answer is the snapshot's value plus 1, and nothing was applied twice.
- A database inside the microVM comes back with its connection and answers correctly.
- Two dbin copies alive at once each counted from the snapshot, so each has its own database ("Two dbin copies alive at once: each copy counted from the snapshot.").

**MPTCP under CRIU** (`results/summary.md`, "MPTCP under CRIU"; 5 checkpoints each):

| variant | listener protocol | outcome | dump |
|---|---|---|---|
| default (Go 1.26.8, `go 1.24` module) | 262 (MPTCP) x5 | dump_failed x5 | 7.96 [7.38–21.12] |
| `GODEBUG=multipathtcp=0` | 6 (TCP) x5 | works x5 | 10.96 [10.09–12.62] |

- CRIU 4.2 cannot checkpoint a Go service whose listener is MPTCP. The dump fails with `Error (criu/sk-inet.c:137): inet: Unsupported proto 262` (`results/criu-logs/dump-default-1.log`, line 812), and CRIU itself suggests `GODEBUG=multipathtcp=0` on the next line.
- With that setting the listener is TCP, and every checkpoint and restore worked, with the counter brought back.

**Checks** (`results/summary.md`, "Checks"; `run.sh` also prints the counts last on its console, which is not kept in `results/`): 0 failed checks, 0 missing readings, 0 failed copies, 0 lost pins.

**Limits as the results show them.**
- The "dump error" lines that `results/summary.md` lists under MPTCP are mostly CRIU's mount-listing lines, which contain the mount option `errors=remount-ro`, not errors. In each dump log the failure is the `Error (...)` lines. The committed `results/` hold that mount line in the successful dumps' `dump_errors`. The harness after the commit "restore-network: error match skips the errors= mount option" (`criu_errors` in `vm/lib.sh`) no longer reports it, so a re-run's lists would be empty for successful dumps. Outcomes and failed-check verdicts are the same under both patterns, since `vm/checks.py` reads a dump's errors only when its exit code is not 0.
- The summary gives the outcome of the `multipathtcp=0` restores (*works*) but no restore time for them.
- The single-restore rows have n = 5, so their medians move with one slow copy.

**Run conditions** (`results/versions.txt` unless another file is named):
- Host: Mac16,5, Apple M4 Max, 14 CPUs, 36 GiB, macOS 26.6.2 (25G83), Lima 2.3.0.
- VM: Ubuntu 26.04.1 LTS, kernel 7.0.0-38-generic, 4 CPUs, Go 1.26.8, Firecracker v1.18.0, CRIU 4.2, iptables 1.8.11 (nf_tables), `net.mptcp.enabled` 1.
- Measurement ran 2026-11-27 01:36:09 to 01:41:23, host local time (UTC+1; the VM's `date` reads 00:36:10Z at the start).
- Source commit `b1ed27d68e72d107cc4b2e64d78dd0233c5d0f48`, with 0 uncommitted changes, and source hash `13b5cd9c43bd101c1d5f9965cd6c1badf5a23ba327c3be1ff19e107bf3fb057a`. The census helper's hash is `389e3222da4c5444027526b700436f2aa0fc48f3b1e152bfaffef98abe03cfdd`. The run recorded harness commit b1ed27d; the branch was later rebuilt only to reword a merge message, and commit `9f0f751a79a057a96a25f863be3c69e64c31f23a` has the identical tree `0c14ed0dacdb2a877bf00308a1b5fe1b217a52d4`.
- The host was on AC power at the start and at the end. The battery state (100%, charged) is recorded only at the end. `pmset -g log` shows no host sleep during the measurement.
- The host was not idle. The census covers only other virtual machines, and other offline work was running on the host. The 1-minute load average was 4.81 to 7.64 on 14 CPUs: 5.29 at the start, and at least 7.27 from 01:39:43. The 15-minute load average was 9.96 at the start (`results/lima-machines-during-run.txt`).
- The run booted the VM itself, so the ten single restores ran 15.8 to 36.7 s after the VM's boot (monotonic readings `t0_mono_ns` in `results/samples.jsonl`). chrony started at 01:36:06 (`results/timesync-journal.txt`). The census put the VM's own CPU at 0.590 core in 01:36:40..01:37:10, at 0.335 to 0.460 core from then until 01:40:44, and at 0.770 core in the last interval (`results/versions.txt`).
- The VM's clock was stepped twice by Lima's time sync, at 01:36:12 (drift 356 ms) and 01:36:22 (drift −240 ms) (`results/timesync-journal.txt`). No timed window contains either step. The windows ran from 01:36:14.32 to 01:41:17.95, the second step falls between the windows ending 01:36:21.46 and starting 01:36:23.76, and no window's clock offset changed by more than 0.036 ms (`results/samples.jsonl`, `clock_offset_change_ms`). Windows are timed on the monotonic clock.
- Lima machines: no other `mf-*` machine was Running at the start, at the end, or in any of the 11 samples taken every 30 s from 01:36:09 to 01:41:14 or the end sample at 01:41:23 (`results/lima-machines-during-run.txt`). There were two Lima machines not named `mf-*`, neither Running.
- Census of the host's virtual machines: 13 samples, 0 failed, 01:36:01 to 01:41:23. Three other VMs were running from before the start and none started during the run. Together they used at most 0.104 core and a mean of 0.097 core over 323 s, against a limit of 0.25 core. Verdict: pass.
- The run's driver noted, outside `results/` and not committed, swap used of 20560.19 MiB of 21504 MiB at the start and 20528.19 MiB at the end (`final-20261127-010359-notes.txt`), and 22 power samples taken every 15 s, all on AC (`final-20261127-010359-power.txt`, counted in the notes file). Both files are in the run's scratch directory.

## Method

**Machine.** Everything runs in the Lima VM `mf-restore-network` (`lima.yaml`): Ubuntu 26.04 arm64, `vz` driver, 4 CPUs, 4 GiB memory, nested virtualisation on so that `/dev/kvm` appears in the VM. `vm/versions.sh` refuses the run when KVM does not run in the VM or when the VM's Go is older than 1.24.

**Subjects** (`src/`, built in the VM by `vm/setup.sh` with the distribution's Go, `GOTOOLCHAIN=local`):

- `svc`: a small HTTP service, `go 1.24` in its `go.mod`, so Go's default for its listener is MPTCP. `GET /state` returns its counter, a random instance id taken at start, its listener's protocol (`SO_PROTOCOL`: 6 for TCP, 262 for MPTCP), its `GODEBUG` and, when started with `-db`, the state of the one connection it holds to the database. `POST /inc` adds 1 to the counter. `POST /db?retry=0|1` sends `INC` to the database over the held connection and reports the connection before and after, each attempt with its error kind (reset, broken pipe, refused, EOF, timeout and others), the number of reconnects and the answer. Without retry it makes one attempt and never redials; with retry it redials after a failure, up to 3 attempts. The connection has TCP keep-alive off, so nothing on it moves between the snapshot and the call, and HTTP keep-alive is off.
- `mfdb`: a stand-in database. It counts: `HELLO` names the instance and the connection, `INC` adds 1 and answers with the instance, the connection and the new value. It starts from a given value and writes its instance, value, connections accepted and pid to a stats file after every change, so the harness reads its side without connecting to it.
- `mftool`: the clock and the restore. `probe` takes the monotonic time, starts a command and sends `GET /state` every 2 ms until one answers 200; the window runs from just before the command starts to that first answer. `restore` runs the copy's network setup (cold) or claims a ready namespace (pool), creates a ready file, starts Firecracker in the namespace, waits for its API socket and loads the snapshot, writing a monotonic reading at each of those points. The probe sends its first request only once the ready file exists, in both modes, and records when: a request sent to a copy whose veth is not up yet starts the host's address resolution for it, the request is dropped, and the next try comes about 1 s later (the neighbour retransmission timer), which only cold restores would pay. `netup` runs the same setup steps outside any window, for the pool.

**Network of a copy.** As in compute-fork, every copy comes back with the guest address 172.16.0.2 and a tap named `tap0`, so each copy runs in its own namespace `mfK`. Its setup is 14 steps, each one command, in this order: make the namespace; bring up its loopback; add `tap0`, give it the fixed MAC the guest's ARP cache holds, the gateway address 172.16.0.1 and bring it up; pin a permanent neighbour entry for the guest; add a veth pair to the VM's root namespace with the copy's own addresses 10.210.K.1 and 10.210.K.2 and bring both ends up; turn on forwarding; add the DNAT rule from 10.210.K.2:8080 to the guest. The pinned entry is compute-fork's *pinned* mode, which removed the copies that waited about 1 s for the guest's address to be resolved; without it that wait would hide the setup cost this slice measures.

**Part 1: restores with their network.** One source microVM (1 vCPU, 256 MiB, Firecracker v1.18.0 with the guest kernel and root filesystem of Firecracker's CI) is booted, its counter advanced to 3 and a full snapshot taken. Every restore is timed by `mftool probe` around `mftool restore`, in one of two modes:

- *cold*: the 14 setup steps run inside the window, before Firecracker starts;
- *pool*: the namespace was set up by `mftool netup` before the window opened; inside the window `mftool restore` only claims it (one rename of a marker file).

The window is split into: network (first step's start to last step's end, or the claim), command start to Firecracker start, Firecracker start to its API socket, the snapshot load, and the load to the first answer. Each cold step is timed on its own. Single restores (one copy alive) and series of copies (each copy restored while the earlier ones still run) are made in both modes; the mode that goes first alternates from run to run. Right after each copy's first answer, its namespace's neighbour entry for the guest is read, to count copies whose pin was gone. A copy that does not answer is asked once more (`GET /state`, 10 s limit) before its series, or the single copy, is removed, which tells a copy that hung from a slow one. Teardown of a copy's network is timed outside every window. Teardown is partly asynchronous: `ip netns del` returns before the kernel has destroyed the namespace, so the teardown time leaves that destruction out. Since the destruction takes the same kernel lock as a copy's setup, every timed restore is preceded by a fixed 2 s wait (`SETTLE_S`), in both modes, after its pool entry was made and just before its window; the wait's start and end are recorded and checked. A series therefore waits 2 s before each of its copies. One untimed warm-up restore per mode comes first.

**Part 2: a held database connection.**

- *dbext* (database outside the microVM). A database `src` runs in the source's namespace on the tap's address. The source guest connects to it, makes 3 calls, and is snapshotted holding that connection. The source database is then stopped. For each restored copy a forked database (a new `mfdb` starting at the snapshot's value, named for the run) is started in the copy's namespace on the same address and port, the copy is restored from the pool, and it makes one call: *stale* (no retry) or *retry*. The forked database's stats are read before and after the call. The two variants alternate which goes first.
- *dbin* (database inside the microVM). The source guest runs its own `mfdb` on 127.0.0.1 and connects to it; the snapshot then holds both ends of the connection and the database's value (*cosnap*). Each restored copy makes one call without retry. Two copies are then restored side by side and each makes one call, to show that each copy has its own database.

The forked database's own starting is not timed: it starts before the copy's window opens.

**Part 3: MPTCP under CRIU.** `svc` runs natively in the VM, in its own session, in two variants: *default* (no `GODEBUG`) and *off* (`GODEBUG=multipathtcp=0`). Its counter is advanced to 3, its listener's protocol is read from the service and, separately, from `ss -Ml`, and `net.mptcp.enabled` is recorded. It is checkpointed with `criu dump` (timed, with its error lines and its log kept in `criu-logs/`). When the dump works, `criu restore -d` runs under `mftool probe`, the restored service must answer with counter 3, and `ss -Ml` is read again: the service reports the protocol it read at its start, which the restore brings back from memory unchanged, so only the kernel's listing shows whether the restored listener is still MPTCP. The two variants alternate which goes first.

**Checks** (`vm/checks.py`, run by `vm/summarize.py`; each has an offline test that shows it catching its bad case). A *failed check* makes a reading untrustworthy and rejects the run:

- a cold window without all 14 setup steps, in order and succeeded, or a cold restore that claimed a pool entry;
- a pool window that ran setup steps or has no claim, a pool entry not fully set up, or one still being set up when the 2 s wait before the window began;
- a missing clock reading, or readings out of order (the 2 s wait, the window's start, setup or claim, then Firecracker start, API socket, snapshot loaded, first answer), which would be a negative duration;
- a probe that sent its first request before the copy's network was set up or claimed;
- per group (single, series), medians of "snapshot loaded to first answer" that differ between cold and pool by 500 ms or more (half the 1 s neighbour retransmission timer): that part comes after the network in both modes, so such a gap means something other than setup cost entered one mode's windows. It is judged only when each mode has at least 3 answered copies in the group; with fewer (a quick run's single restores) one slow copy is the median, and the gap is listed as a *note* instead, which does not reject the run;
- a copy that answers with another counter or instance than the snapshot's, at once or when asked again;
- a copy that did not answer and was not asked again;
- for the held connection: a call made with the wrong retry setting; a copy that did not hold the snapshot's connection when the call began; a call without retry that reconnected; a reconnect that still holds the old connection; an answer with no reconnect over another connection; a report whose ok and answer disagree; a forked database not at the snapshot's value or already connected to before the call; an answer from the source's database; an answer that the forked database's own count does not back (the stale case wrongly reported as answered); a retried answer other than the snapshot's value plus 1; a source that held no connection at the snapshot, or a source database not at the snapshot's value; a cosnap answer other than the snapshot's value plus 1 or from another database; two side-by-side copies that share a database;
- for MPTCP: the *off* variant without exactly `GODEBUG=multipathtcp=0`, the *default* variant with a `multipathtcp` setting, an MPTCP listener under `multipathtcp=0`, `ss` and the socket's protocol disagreeing, a restored service with the wrong counter;
- a record missing from a complete run (every mode, series, variant and repeat, the snapshots, the database sources and the side-by-side copies are counted), an unknown network mode, a side-by-side record without exactly two copies, or no config or end record.

A restore that gives no answer is a *failed copy*: it is listed with what it did when asked again (answered, so slow, or no answer, so hung), and each timing table's row gives its mode's failed copies and how many of them answered when asked again, so a mode does not look faster for having lost its slow copies. A copy whose pinned neighbour entry was gone at its first answer is a *lost pin*. A reading that is not there (no answer to the database call, an unread database value or count, an unread protocol or pin, a CRIU failure without an error line) is a *missing reading*. All three are counted and listed, and do not reject the run. What the measurement finds is an *outcome*, never a failed check: how a stale call failed (its error kind, or *applied_unseen* when the database applied it but the guest saw an error), whether retry worked (*remedy_ok*, *double_applied*, or the failure kind), whether cosnap worked (*ok* or the failure kind); a database outcome whose readings are missing (the database's value at the snapshot, or the forked database's count before or after the call) is *not judged*, since a call applied unseen or twice could not be ruled out, and two side-by-side copies are not judged without the snapshot's value either; and whether CRIU could checkpoint and restore each MPTCP variant (*works*, *dump_failed*, *restore_failed*, *restored_as_tcp* or *restored_as_mptcp* when the kernel lists the restored listener with the other protocol, *restored_protocol_unread* when `ss` could not list it or nothing read before the dump shows what it was). The listing after the restore is compared with the service's protocol reading before the dump or, when that is missing, with `ss` before the dump. A *default* listener that turns out to be plain TCP is noted as MPTCP not in effect, with `net.mptcp.enabled`.

**Repeats.** A full run: 5 single restores per mode, 5 series of 10 copies per mode, 5 calls per database variant, 5 checkpoints per MPTCP variant. A quick run: 1, 1 series of 3 copies, 1 and 1. Timings are given as median [minimum–maximum] (n).

## How to run

```sh
measurements/restore-network/run.sh           # full run, on mains power, from a clean tree; output to results/
measurements/restore-network/run.sh --quick   # every part once; output to quick-results/ (ignored by git)
bash measurements/restore-network/test.sh     # offline tests on the host, with stand-ins only
```

`run.sh` follows compute-fork's: it creates the VM from `lima.yaml` when it is missing, starts it when it is stopped (and stops it again afterwards), copies the tracked files of this directory except `results/` and this README into it, checks a SHA-256 over them inside the VM, runs `vm/setup.sh`, `vm/versions.sh`, `vm/measure.sh` and `vm/summarize.py`, and holds the Mac awake with `caffeinate -i`. A full run is refused when the host is not on mains power, when Lima's machine list cannot be read, when another `mf-*` machine is Running, when the first census of the host's virtual machines fails, when this directory or `../lib/vm-census.sh` has uncommitted changes, or when `versions.sh` fails. A run is rejected, and the output directory left as it was, when `measure.sh` exits non-zero, when `summarize.py` exits non-zero (a failed check), when `pmset -g log` shows a host sleep or cannot be read, when an output is missing, or when the output names the local user, the host (its LocalHostName, which must be readable), the host's time zone (from `/etc/localtime`: the whole name, or its city part alone as a whole word, so `Tokyo` is a leak but `Tokyoites` is not; the output gives a zone only as a UTC offset) or the battery, or holds a path under `/Users/` or `/home/` (only the names of the files that match are printed); a full run is also rejected, and a quick run only notes it, when another `mf-*` machine was Running in a 30 s sample or at the end, when a sample could not read the machine list, when the sampler died, when the samples left a gap of more than 75 s, or when the census ([`../lib/README.md`](../lib/README.md)) of the Virtualization.framework virtual machines on the host, Colima's and Docker Desktop's included, found one that was not running at the start, found the others together over its CPU limit in a sample interval, or could not take a sample. The census takes a sample before the VM starts, one with each 30 s machine sample and one at the end. However `run.sh` ends, at its end or by a signal, it ends the sampler together with the sample it has in progress, and every other process it started, and waits for them (up to 10 s, then kills them), so that nothing of the run goes on or writes to its files after it. The counts of failed checks, failed copies, missing readings and lost pins are printed last.

`results/` holds `samples.jsonl` (one record per measurement), `summary.md` and `summary.json` (from `vm/summarize.py`), `criu-logs/`, `measure.log`, `versions.txt` (commit, source hash, the census helper's hash, start and end times, power, host sleeps, Lima machines, the census report with the other virtual machines unnamed, tool versions), `lima-machines-during-run.txt` and `timesync-journal.txt`. To recompute the summary without measuring again, run `python3 vm/summarize.py <dir>` on a directory holding `samples.jsonl`.

`test.sh` runs the Python tests (every check against its bad case, the summary's exit code, `lib.sh` against what the checks require, and `run.sh` under stand-ins for Lima, `pmset`, `caffeinate`, the `ps` and `lsof` the census reads, and the VM scripts), a static guard that fails on any tracked shell script of this directory (at least 9 of them) that pipes a command into a reader that stops early: `grep -q`, `-m`, `-l`, `-L`, `head`, `sed` with `q`, `awk` with `exit` or `read` (`vm/pipe-guard.sh` runs `vm/pipe_guard.py`, a copy of the guard of the other slices: under `pipefail` the writer can die of SIGPIPE after the match, so a found match reads as none; the guard first shows that it flags the bad forms and passes the safe ones, and a line that is safe on purpose carries `# pipe-ok: <reason>`), the tests of the census helper `run.sh` uses (`../lib/test-vm-census.sh`) and, when Go is installed, `gofmt`, `go vet` and `go test` of the three Go modules. It starts no VM, Firecracker or CRIU.

## What this does not cover

- The database is a stand-in that counts, not PostgreSQL: it shows what happens to the connection, not what a real database's protocol, authentication or transactions do after a reset.
- Forking the database is not timed; slice 1 (database-fork) measures that. Here a fork is a new process started at the snapshot's value before the copy's window opens.
- CRIU runs on its own, not through Podman, and only on the natively run service; the Firecracker copies are not checkpointed with CRIU.
- MPTCP is measured on a listener only, with Go's default; a Go client that dials MPTCP is not. After a CRIU restore the listener's protocol is read from the kernel's socket list only: no MPTCP client connects to the restored listener, so whether it still completes an MPTCP handshake is not tested (the probe's HTTP client uses plain TCP).
- The cold setup is 14 separate program runs (`ip`, `iptables`, and `ip netns exec` with its mount-namespace work), each started by `mftool`, not netlink calls from one process, so the cold network time is an upper bound for this way of setting up a copy; a tool that makes the same changes over netlink in one process would be faster.
- Teardown time leaves out the kernel's asynchronous destruction of the namespace, which runs after `ip netns del` returns. The fixed 2 s wait before each window keeps that destruction out of it as far as it goes; whether 2 s always suffices is not proven (the kernel gives no completion signal a script can wait for).
- The page cache is warm for every restore; compute-fork measures restores with caches dropped.
- Slow copies are not diagnosed; compute-fork's per-copy diagnostics do that. Every copy here has the guest's neighbour entry pinned, and a copy whose pin was gone at its first answer is counted as a lost pin.
- For single pool restores the pool entry is made just before its restore, not taken from a pool kept for long; a pool's own upkeep (refilling, stale entries) is not measured.
