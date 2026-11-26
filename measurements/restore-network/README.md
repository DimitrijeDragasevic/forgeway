# restore-network

**Question.** What does a Firecracker restore cost once the copy's network is set up inside the timed window, and how much of that does a pool of ready-made network namespaces take away? What happens to a TCP connection the guest held to a database when the guest is restored next to a forked database on the same address, and do a client retry or a snapshot that takes the database too fix it? Can CRIU checkpoint a service built with Go 1.24 or later, whose listeners ask for MPTCP by default, and does `GODEBUG=multipathtcp=0` change that? (Follow-up to slice 2, compute-fork, of `docs/plans/fork-replay-measurements.md`, which set up every copy's network before its clock started.)

## Results

Not yet run. The results table is written from `results/summary.md` after the final full run.

## Method

**Machine.** Everything runs in the Lima VM `mf-restore-network` (`lima.yaml`): Ubuntu 26.04 arm64, `vz` driver, 4 CPUs, 4 GiB memory, nested virtualisation on so that `/dev/kvm` appears in the VM. `vm/versions.sh` refuses the run when KVM does not run in the VM or when the VM's Go is older than 1.24.

**Subjects** (`src/`, built in the VM by `vm/setup.sh` with the distribution's Go, `GOTOOLCHAIN=local`):

- `svc`: a small HTTP service, `go 1.24` in its `go.mod`, so Go's default for its listener is MPTCP. `GET /state` returns its counter, a random instance id taken at start, its listener's protocol (`SO_PROTOCOL`: 6 for TCP, 262 for MPTCP), its `GODEBUG` and, when started with `-db`, the state of the one connection it holds to the database. `POST /inc` adds 1 to the counter. `POST /db?retry=0|1` sends `INC` to the database over the held connection and reports the connection before and after, each attempt with its error kind (reset, broken pipe, refused, EOF, timeout and others), the number of reconnects and the answer. Without retry it makes one attempt and never redials; with retry it redials after a failure, up to 3 attempts. The connection has TCP keep-alive off, so nothing on it moves between the snapshot and the call, and HTTP keep-alive is off.
- `mfdb`: a stand-in database. It counts: `HELLO` names the instance and the connection, `INC` adds 1 and answers with the instance, the connection and the new value. It starts from a given value and writes its instance, value, connections accepted and pid to a stats file after every change, so the harness reads its side without connecting to it.
- `mftool`: the clock and the restore. `probe` takes the monotonic time, starts a command and sends `GET /state` every 2 ms until one answers 200; the window runs from just before the command starts to that first answer. `restore` runs the copy's network setup (cold) or claims a ready namespace (pool), starts Firecracker in the namespace, waits for its API socket and loads the snapshot, writing a monotonic reading at each of those points. `netup` runs the same setup steps outside any window, for the pool.

**Network of a copy.** As in compute-fork, every copy comes back with the guest address 172.16.0.2 and a tap named `tap0`, so each copy runs in its own namespace `mfK`. Its setup is 14 steps, each one command, in this order: make the namespace; bring up its loopback; add `tap0`, give it the fixed MAC the guest's ARP cache holds, the gateway address 172.16.0.1 and bring it up; pin a permanent neighbour entry for the guest; add a veth pair to the VM's root namespace with the copy's own addresses 10.210.K.1 and 10.210.K.2 and bring both ends up; turn on forwarding; add the DNAT rule from 10.210.K.2:8080 to the guest. The pinned entry is compute-fork's *pinned* mode, which removed the copies that waited about 1 s for the guest's address to be resolved; without it that wait would hide the setup cost this slice measures.

**Part 1: restores with their network.** One source microVM (1 vCPU, 256 MiB, Firecracker v1.18.0 with the guest kernel and root filesystem of Firecracker's CI) is booted, its counter advanced to 3 and a full snapshot taken. Every restore is timed by `mftool probe` around `mftool restore`, in one of two modes:

- *cold*: the 14 setup steps run inside the window, before Firecracker starts;
- *pool*: the namespace was set up by `mftool netup` before the window opened; inside the window `mftool restore` only claims it (one rename of a marker file).

The window is split into: network (first step's start to last step's end, or the claim), command start to Firecracker start, Firecracker start to its API socket, the snapshot load, and the load to the first answer. Each cold step is timed on its own. Single restores (one copy alive) and series of copies (each copy restored while the earlier ones still run) are made in both modes; the mode that goes first alternates from run to run. Teardown of a copy's network is timed outside every window. One untimed warm-up restore per mode comes first.

**Part 2: a held database connection.**

- *dbext* (database outside the microVM). A database `src` runs in the source's namespace on the tap's address. The source guest connects to it, makes 3 calls, and is snapshotted holding that connection. The source database is then stopped. For each restored copy a forked database (a new `mfdb` starting at the snapshot's value, named for the run) is started in the copy's namespace on the same address and port, the copy is restored from the pool, and it makes one call: *stale* (no retry) or *retry*. The forked database's stats are read before and after the call. The two variants alternate which goes first.
- *dbin* (database inside the microVM). The source guest runs its own `mfdb` on 127.0.0.1 and connects to it; the snapshot then holds both ends of the connection and the database's value (*cosnap*). Each restored copy makes one call without retry. Two copies are then restored side by side and each makes one call, to show that each copy has its own database.

The forked database's own starting is not timed: it starts before the copy's window opens.

**Part 3: MPTCP under CRIU.** `svc` runs natively in the VM, in its own session, in two variants: *default* (no `GODEBUG`) and *off* (`GODEBUG=multipathtcp=0`). Its counter is advanced to 3, its listener's protocol is read from the service and, separately, from `ss -Ml`, and `net.mptcp.enabled` is recorded. It is checkpointed with `criu dump` (timed, with its error lines and its log kept in `criu-logs/`). When the dump works, `criu restore -d` runs under `mftool probe` and the restored service must answer with counter 3. The two variants alternate which goes first.

**Checks** (`vm/checks.py`, run by `vm/summarize.py`; each has an offline test that shows it catching its bad case). A *failed check* makes a reading untrustworthy and rejects the run:

- a cold window without all 14 setup steps, in order and succeeded, or a cold restore that claimed a pool entry;
- a pool window that ran setup steps or has no claim, a pool entry not fully set up, or one still being set up when the window opened;
- a missing clock reading, or readings out of order (setup or claim, then Firecracker start, API socket, snapshot loaded, first answer), which would be a negative duration;
- a copy that answers with another counter or instance than the snapshot's;
- for the held connection: a call made with the wrong retry setting; a copy that did not hold the snapshot's connection when the call began; a call without retry that reconnected; a reconnect that still holds the old connection; an answer with no reconnect over another connection; a report whose ok and answer disagree; a forked database not at the snapshot's value or already connected to before the call; an answer from the source's database; an answer that the forked database's own count does not back (the stale case wrongly reported as answered); a source database not at the snapshot's value; a cosnap answer other than the snapshot's value plus 1 or from another database; two side-by-side copies that share a database;
- for MPTCP: the *off* variant without exactly `GODEBUG=multipathtcp=0`, the *default* variant with a `multipathtcp` setting, an MPTCP listener under `multipathtcp=0`, `ss` and the socket's protocol disagreeing, a restored service with the wrong counter;
- a record missing from a complete run (every mode, series, variant and repeat is counted), or no end record.

A restore that gives no answer is a *failed copy*, and a reading that is not there (no answer to the database call, an unread protocol, a CRIU failure without an error line) is a *missing reading*: both are counted and listed, and do not reject the run. What the measurement finds is an *outcome*, never a failed check: how a stale call failed (its error kind, or *applied_unseen* when the database applied it but the guest saw an error), whether retry worked (*remedy_ok*, *double_applied*, *answered_without_retry*, or the failure kind), whether cosnap worked, and whether CRIU could checkpoint and restore each MPTCP variant (*works*, *dump_failed*, *restore_failed*). A *default* listener that turns out to be plain TCP is noted as MPTCP not in effect, with `net.mptcp.enabled`.

**Repeats.** A full run: 5 single restores per mode, 5 series of 10 copies per mode, 5 calls per database variant, 5 checkpoints per MPTCP variant. A quick run: 1, 1 series of 3 copies, 1 and 1. Timings are given as median [minimum–maximum] (n).

## How to run

```sh
measurements/restore-network/run.sh           # full run, on mains power, from a clean tree; output to results/
measurements/restore-network/run.sh --quick   # every part once; output to quick-results/ (ignored by git)
bash measurements/restore-network/test.sh     # offline tests on the host, with stand-ins only
```

`run.sh` follows compute-fork's: it creates the VM from `lima.yaml` when it is missing, starts it when it is stopped (and stops it again afterwards), copies the tracked files of this directory except `results/` and this README into it, checks a SHA-256 over them inside the VM, runs `vm/setup.sh`, `vm/versions.sh`, `vm/measure.sh` and `vm/summarize.py`, and holds the Mac awake with `caffeinate -i`. A full run is refused when the host is not on mains power, when Lima's machine list cannot be read, when another `mf-*` machine is Running, when this directory has uncommitted changes, or when `versions.sh` fails. A run is rejected, and the output directory left as it was, when `measure.sh` exits non-zero, when `summarize.py` exits non-zero (a failed check), when `pmset -g log` shows a host sleep or cannot be read, when an output is missing, or when the output names the local user or the battery; a full run is also rejected, and a quick run only notes it, when another `mf-*` machine was Running in a 30 s sample or at the end, when a sample could not read the machine list, when the sampler died, or when the samples left a gap of more than 75 s. The counts of failed checks, failed copies and missing readings are printed last.

`results/` holds `samples.jsonl` (one record per measurement), `summary.md` and `summary.json` (from `vm/summarize.py`), `criu-logs/`, `measure.log`, `versions.txt` (commit, source hash, start and end times, power, host sleeps, Lima machines, tool versions), `lima-machines-during-run.txt` and `timesync-journal.txt`. To recompute the summary without measuring again, run `python3 vm/summarize.py <dir>` on a directory holding `samples.jsonl`.

`test.sh` runs the Python tests (every check against its bad case, the summary's exit code, `lib.sh` against what the checks require, and `run.sh` under stand-ins for Lima, `pmset`, `caffeinate` and the VM scripts) and, when Go is installed, `gofmt`, `go vet` and `go test` of the three Go modules. It starts no VM, Firecracker or CRIU.

## What this does not cover

- The database is a stand-in that counts, not PostgreSQL: it shows what happens to the connection, not what a real database's protocol, authentication or transactions do after a reset.
- Forking the database is not timed; slice 1 (database-fork) measures that. Here a fork is a new process started at the snapshot's value before the copy's window opens.
- CRIU runs on its own, not through Podman, and only on the natively run service; the Firecracker copies are not checkpointed with CRIU.
- MPTCP is measured on a listener only, with Go's default; a Go client that dials MPTCP is not.
- The page cache is warm for every restore; compute-fork measures restores with caches dropped.
- Slow copies are not diagnosed; compute-fork's per-copy diagnostics do that. Every copy here has the guest's neighbour entry pinned.
- For single pool restores the pool entry is made just before its restore, not taken from a pool kept for long; a pool's own upkeep (refilling, stale entries) is not measured.
