# restore-load

**Question.** How long does a Firecracker restore take to give its first answer when the host is busy, and how does that time grow with a load of known size? How often does a copy's vCPU wait for a CPU, and how often is a copy slow (1,000 ms or more, or no answer at all), as the load grows? (Follow-up "Restore beside a stated load" of `docs/plans/fork-replay-measurements.md`. Slice 2, compute-fork, made its final run with the machine to itself. Its series made beside other measurement machines showed copies whose vCPU waited for a CPU, and one copy that took 115 s to answer, which a run alone cannot show.)

## Results

Not yet run. The results table is written from `results/summary.md` after the final full run.

## Method

**Machines.** Everything runs in Lima `vz` VMs (Ubuntu 26.04 arm64, no host directory mounted):

- `mf-restore-load` (`lima.yaml`): the restore VM, with 4 CPUs, 4 GiB of memory and nested virtualisation, so that `/dev/kvm` appears in it. `vm/versions.sh` refuses the run when KVM does not run in it, or when its Go is older than 1.24.
- `mf-restore-load-1` to `-3` (`lima-load.yaml`): the load VMs, each with 4 CPUs, 1 GiB of memory and a 10 GiB disk. They run nothing but `vm/load.py`, with the image's own `python3`.

`run.sh` checks that each load VM has 4 CPUs. Nothing of the measurement runs on macOS itself, apart from `run.sh`.

**The restores.** These follow compute-fork's series, with restore-network's pool. One source microVM is booted and its counter advanced, then a full snapshot is taken. The source has 1 vCPU and 256 MiB, and runs Firecracker v1.18 with the guest kernel and root filesystem from Firecracker's CI. A series restores 10 copies one after the other, each kept alive while the next one is restored.

Each copy's network namespace is made before its window and claimed inside it, with the guest's neighbour entry pinned. The network setup is therefore not in the time, and neither are the roughly 1 s neighbour-resolution waits that compute-fork found. A fixed 2 s wait comes before every window.

`mftool probe` times each restore. Its clock starts just before the restore command and stops at the first `200` to `GET /state`. A copy that does not answer is asked once more at the end of its series. That second ask tells a hung copy from a slow one.

Right after a copy's first answer, `measure.sh` reads the schedstat of its Firecracker threads. The `fc_vcpu 0` thread's run-queue wait is the time the copy's vCPU was ready to run but waited for one of the restore VM's CPUs. One warm-up restore comes first and is left out of every table.

**The load** (`vm/load.py`, Python's standard library only) is made of two kinds of process:

- *CPU workers.* Each spins at 100% of one CPU at normal priority, and counts the chunks of work it has done.
- *Memory hog.* It allocates P% of the `MemAvailable` measured just before it starts, and writes to every page of it every second. Its `oom_score_adj` is 1000, so if memory runs out, the hog is the process killed.

There are two arms. The order of the steps changes from one repeat to the next.

| Arm | Where the load runs | Steps |
|---|---|---|
| in-VM | in the restore VM itself; the load VMs are stopped | `none`, `cpu-1` to `cpu-4` (busy workers), `mem-40`, `mem-60`, `mem-80` |
| beside | in the load VMs, 4 workers in each VM the step needs | `none`, `cpu-4` (VM 1), `cpu-8` (VMs 1 and 2), `cpu-12` (all three) |

The in-VM arm shows contention inside the restore VM's own 4 vCPUs. The beside arm shows contention for the Mac's cores between VMs, which is what slice 2's slow copies met.

**A step.** These follow in order:

1. Lima's machine list is recorded, and the load is started.
2. The load is read at three moments: *start*; *settled*, after it has run alone for 10 s; and *end*, after the series. In between the settled and end readings, one series of 10 copies is made.
3. The machine list is recorded again.
4. The load is stopped.

Each reading holds the VM's monotonic clock, `/proc/stat`, `/proc/meminfo`, the pressure files (PSI), and the CPU time, work count and resident memory of each load process.

**Achieved load** is computed by `vm/checks.py` from two readings. It is the figure the plot uses, never the requested step:

- In-VM CPU: the workers' own CPU time, in vCPUs. The copies' share of the VM is what is measured, so it is left out.
- In-VM memory: memory in use, as a % of the VM's (`MemTotal - MemAvailable`).
- Beside CPU: the busy vCPUs in all the load VMs together, from their `/proc/stat` (user, nice, system, irq, softirq).

Under `vz`, steal reads 0, so a guest cannot see the share of the host it was denied. For that reason the beside arm also gives the *host cores the load got*: the workers' work rate over one worker's rate measured alone in a load VM (`load.py calibrate`, 5 s).

For the restore VM, each series gives its busy and stolen vCPUs and its CPU, memory and I/O pressure.

**Targets and tolerance.**

- A CPU step of N vCPUs is on target within 10% of N. That allows for the VM's own background work, while a worker at half speed or a missing worker still misses.
- A memory step is on target when the hog's resident memory is within 5% of its target.
- In the beside arm, a load VM with no load in the step must stay idle: at most 0.25 busy vCPUs.

A step that misses its target **while the load runs alone** (start to settled) is a *failed check*, and the run is rejected: such a step did not apply the load it states, so its copies say nothing about that load. A figure that misses **during the series** (settled to end) is counted as *off target* and reported, not failed: a load that loses ground to the copies beside it is the contention being measured, and the plot places those copies at the achieved figure either way.

**Host cores.** At the start of each run, `run.sh` reads the host's core counts with `sysctl hw.ncpu`, `hw.perflevel0.logicalcpu` (performance cores) and `hw.perflevel1.logicalcpu` (efficiency cores), and records them in the plan. On the Mac this slice was written on, they read 14 cores: an M4 Max's 10 performance and 4 efficiency cores.

The top beside step asks for 12 load vCPUs plus the restore VM's 4, 16 in all, which oversubscribes those 14 cores by 2. The summary states this as a note, worked out from the cores read at run time. A host on which the top step fits gets the note "cannot oversubscribe" instead, so that case is never a silent pass.

`run.sh` cannot pin a vCPU to either kind of core, because macOS places the VMs' threads. From the 12-vCPU step on, the demand exceeds the 10 performance cores, so some load may have run on efficiency cores, and the summary notes that too.

**Checks** (`vm/checks.py`, run by `vm/summarize.py`; each has an offline test that catches its bad case). A *failed check* rejects the run. These are:

- a load off target alone;
- a load process dead at the settled or end reading;
- a load that outlived `load.py stop`;
- a VM holding a load the step does not start, or the wrong load;
- an idle load VM that was busy;
- a step's load VM not running;
- a load VM running during the in-VM arm;
- another Lima machine running in a step's list;
- a timed window without its pool claim, setup steps inside it, or readings out of order;
- a copy that answers with the wrong state, or did not answer and was not asked again;
- a missing record, reading or calibration;
- a step the plan cannot make.

Some findings are counted and listed but do not reject the run:

- *failed copies*: no answer;
- *slow copies*: 1,000 ms or more, or no answer;
- *off target*: load readings during series;
- *lost pins*: the neighbour entry was gone at the first answer;
- *missing readings*: a copy's threads or a pressure figure not read.

**Repeats.**

- A full run makes 5 repeats of each step, with 10 copies per series and 3 load VMs.
- A quick run makes 1 repeat with 3 copies and 1 load VM. It checks the plumbing of both arms. Its beside arm tops out at 4 + 4 vCPUs, so **a quick run cannot oversubscribe the host**, and its figures say nothing about the top steps.

Timings are given as median [minimum–maximum] (n).

## How to run

```sh
measurements/restore-load/run.sh           # full run, on mains power, from a clean tree, the Mac to itself; output to results/
measurements/restore-load/run.sh --quick   # each arm and step once, 1 load VM; output to quick-results/ (ignored by git)
bash measurements/restore-load/test.sh     # offline tests on the host, with stand-ins only (about 4 minutes)
```

`run.sh` follows restore-network's:

- It creates any missing VMs, from `lima.yaml` and `lima-load.yaml`, and starts the ones that are stopped.
- It copies the tracked files of this directory, except `results/` and this README, into each VM, and checks a SHA-256 over them inside it.
- It runs `vm/setup.sh`, `vm/versions.sh`, `vm/measure.sh`, `vm/load.py` and `vm/summarize.py`, and holds the Mac awake with `caffeinate -i`.

**Which machines it stops.** An `EXIT` trap stops every load that is still running, then every VM this run started, and only those. It does this on success, on a failed step, and on an interrupt (`INT`, `TERM`, `HUP`). A VM that was already running when the run began is never stopped. The load VMs are left in place, stopped, and are not deleted.

To delete them and their disks, the owner runs:

```sh
limactl delete --force mf-restore-load-1 mf-restore-load-2 mf-restore-load-3
limactl delete --force mf-restore-load   # the restore VM, when it is no longer needed
```

**When a full run is refused.** A full run is refused before it starts when:

- the host is not on mains power;
- Lima's machine list cannot be read;
- any Lima machine other than `mf-restore-load` is Running, whether another measurement's, the owner's, or one of this slice's own load VMs;
- this directory has uncommitted changes;
- `versions.sh` fails.

**When a run is rejected.** A rejected run leaves the output directory as it was and prints where its output stays. A run is rejected when:

- a step fails;
- `measure.sh` or `summarize.py` exits non-zero (a failed check);
- `pmset -g log` shows a host sleep, or cannot be read;
- an output is missing;
- the output names the local user or the battery.

A full run is also rejected when any of the following happens; a quick run only notes it:

- another machine was Running in a 30 s sample, in a step's list, or at the end;
- a sample could not read the machine list;
- the sampler died;
- the samples left a gap of more than 75 s.

The counts are printed last.

**Machine lists.** The machine lists in the output give `mf-*` machines by name and status. Other machines appear only as a count, and as how many of them were Running, so the owner's machine names never reach the results.

**Outputs.** `results/` holds:

- `samples.jsonl`, the restore VM's records;
- `load.jsonl`: the plan with the host's cores, the load readings, starts and stops, the machine lists of each step, the load VMs and the calibration;
- `summary.md` and `summary.json`, per arm and step: the achieved load, the host cores the load got, the time to first answer, the vCPU run-queue wait, snapshot loaded to first answer, the restore VM's busy and stolen vCPUs and pressure, and the failed, slow and off-target counts;
- `first-answer-vs-load.svg`. Each copy is a dot, and each step's median a diamond. The y axis is logarithmic, with the 1,000 ms line. A copy with no answer is a cross above the plot, and every mark has a tooltip.
- `measure.log`;
- `versions.txt`: the commit, source hash, times, power, host cores, sleeps, Lima machines and tool versions;
- `lima-machines-during-run.txt`;
- `timesync-journal.txt`.

To recompute the summary and the plot without measuring again, run `python3 vm/summarize.py <dir>` on a directory that holds `samples.jsonl` and `load.jsonl`.

**Offline tests.** `test.sh` runs the Python tests:

- every check against its bad case;
- the summary and the plot;
- `load.py` on a made-up `/proc`;
- `lib.sh`;
- `run.sh` under stand-ins for Lima, `pmset`, `caffeinate`, `sleep`, `date`, `sysctl` and the VM scripts: the refusals, the rejections, and which machines and loads are stopped.

When Go is installed, it also runs `gofmt`, `go vet` and `go test` of the two Go modules. It starts no VM, Firecracker or load.

## What this does not cover

- **The host's own load.** The load is made only in Lima VMs, never as processes on macOS, so contention from host processes (a browser, a build) is not measured. The host's load averages are sampled every 30 s, but not controlled.
- **Where vCPUs run.** They cannot be pinned to performance or efficiency cores. The beside arm's figures above 10 vCPUs therefore mix both kinds in proportions macOS chose, and those proportions are not recorded.
- **Memory pressure beside the restore VM.** It is not measured. The load VMs run only CPU load, in 1 GiB each, so memory steps are made only inside the restore VM. Pressure on the Mac's own memory is not stepped.
- **Disk and network load.** These are not stepped. The page cache is warm for every restore. compute-fork measures restores with the caches dropped.
- **Steal.** It reads 0 under `vz`. The host share a load got is inferred from its work rate against a calibration in one load VM; it is not read from the hypervisor.
- **One restore setup.** Only a 1-vCPU, 256 MiB microVM with a small Go service is restored, in series of 10. Larger guests, or many copies restored at once, are not measured.
- **Slow copies are counted, not diagnosed.** Each comes with its vCPU wait and its restore VM's pressure, but compute-fork's per-copy diagnostics are not repeated here.
- **The load's own shape.** The load is steady. Bursty load, or load that starts during a restore, is not measured.
