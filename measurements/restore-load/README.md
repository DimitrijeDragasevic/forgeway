# restore-load

**Question.** How long does a Firecracker restore take to give its first answer when the host is busy, and how does that time grow with a load of known size? How often does a copy's vCPU wait for a CPU, and how often is a copy slow (1,000 ms or more, or no answer at all), as the load grows? (Slice 9 of `docs/plans/fork-replay-measurements.md`. Slice 2, compute-fork, made its final run with the machine to itself. Its series made beside other measurement machines showed copies whose vCPU waited for a CPU, and one copy that took 115 s to answer, which a run alone cannot show.)

## Results

The results are in `results/summary.md`, with `results/summary.json` and the raw `results/samples.jsonl` and `results/load.jsonl` they are computed from. They come from one full run of `run.sh` on 2026-11-27, measuring from 08:51:13 to 09:37:42 host local time. `results/versions.txt` records:

- the commit, d29bd69 (`d29bd69b4afee66a56a688955e530930a88474a8`), with no uncommitted changes under this directory or in the census helper;
- the source hash, `213d35f9f7520fc9fb52ac8d4882972ebc2286207f914de949e0d6030fdedb5f` (line 10);
- the census helper's SHA-256, `4a788abcda9b7e7e01e39d9231a3bd152a5685ac29f0540beb2b4c77064a8bdb` (line 11);
- the host: an Apple M4 Max with 36 GiB and 14 cores (10 performance, 4 efficiency), on mains power at start and end, with no sleep during the measurement;
- the software versions.

The run used the harness and the census helper `../lib/vm-census.sh` as they are at d29bd69, which are the versions those two hashes record.

The results come from the harness at the final's commit `d29bd69`, whose sources hash `results/versions.txt` records as `213d35f9…db5f`. Later commits changed the harness, so the results are of the run at `d29bd69` and not of today's tree. `0b83539` makes `run.sh` mask the guests' automatic package jobs and reject a run whose guest packages changed, and `a6de61d` counts and records the guest-quiet helper in the clean-tree check. `7804c60` and `e58351d` changed the census helper to report each VM's physical footprint instead of `ps` RSS. `ff68310` changed how `run.sh` starts the machine sampler and the step's `top` watcher (through `perl`, so that a TERM ignored when `run.sh` started does not stop them from being ended), and, in `vm/test_run_sim.py`, added the test of that and its `term_ignored` parameter and fixed the spacing in `rc = int(`. `454f8cf` changed the locale the privacy scan's greps run in (`LC_ALL=C`, so the scan finds the user name or the battery's id after a byte that is not UTF-8), and added its test and a `lang` parameter and `errors="replace"` to `vm/test_run_sim.py`'s `run_sh`. `778b962` widened that scan to the host name, home paths, the host's time zone and its city, and `282ee62` to every part of the zone after its region; these change only which output is rejected. `e9c95be`, `d3bf7b6` and `b92e60b` are a test, the executable bit of `run.sh` and a comment. Others edited only `results/` and this README. `git log d29bd69..HEAD -- measurements/restore-load` lists every commit since the final. The current sources hash therefore differs from the recorded one.

The final ran before Ubuntu's automatic package jobs were masked in the VMs. An audit of the restore VM's and the three load VMs' apt and unattended-upgrades logs and journals found no package job and no package change in its measuring window, so the results stand as clean.

The run ended with 0 failed checks, 0 failed copies, 0 slow copies, 0 off-target load readings, 0 missing readings and 0 lost pins (`summary.md`, *Checks*). It made 600 copies: 50 per step, in 5 series of 10.

Every duration is a difference of the guest's `CLOCK_MONOTONIC` readings (`src/mftool/mono_linux.go:12`, `vm/checks.py:336`). The wall-clock step of −102.4 ms that `samples.jsonl` records for in-VM `cpu-4`, repeat 1, copy 6 (`clock_offset_change_ms`) therefore does not affect the figures. That step came near chrony's change of source at 08:56:39 in `timesync-journal.txt`.

**What ran beside it.**

- **Lima machines.** `results/lima-machines-during-run.txt` shows no Lima machine running other than this run's own: `mf-restore-load` and the load VMs `mf-restore-load-1` to `-3`.
- **Other VMs.** The census in `versions.txt` counted three other Virtualization.framework VMs, all started days before the run. Together they used at most 0.122 core, and 0.107 core on average over 2,798 s, against the limit of 0.25. No VM appeared during the run, and the verdict was *pass*.
- **Other work on the host.** The host was not idle, and the census covers only other virtual machines.
  - **The remainder.** Per series, the host's busy cores (`top`) less the busy vCPUs the guests counted (the restore VM's and, in the beside arm, the load VMs') left 2.13 to 3.01 cores in every series but those of the beside arm's `cpu-12`, where the host was saturated and it fell to 1.68–1.76. The median per step was 2.19 to 2.51, except at `cpu-12` (1.72). This is computed from the per-series records behind `summary.md`'s *host cores busy* and *busy vCPUs* rows (`load.jsonl`, `samples.jsonl`). Less the census's 0.107 core for the other VMs, it is still about 2 cores.
  - **What the remainder is.** It holds both this run's own host-side cost (the VMs' hypervisor threads, Lima, the samplers and `top`) and work unrelated to the run, and the results cannot split the two.
  - **The busy share.** `lima-machines-during-run.txt` never shows the host under 14.7% busy.

**Host load average** (`results/lima-machines-during-run.txt`: `sysctl vm.loadavg` every 30 s, 88 samples, on 14 CPUs):

| Load average | Min | Median | Max |
|---|---|---|---|
| 1-minute | 3.46 | 5.25 | 15.30 |
| 5-minute | 4.31 | 4.89 | 9.25 |

These averages include the run's own load: the VMs' vCPU threads, among them up to 12 busy load workers in the beside arm. Per series, `summary.md` gives the 1-minute load average after each series, in the *host 1-minute load average after series* rows of both arms' tables: 3.28 to 6.73 in the restore VM's arm, and 4.32 to 18.88 beside it, the highest after a `cpu-12` series. A host-load sampler the coordinator ran outside `results/` agrees with these medians.

Every figure below is copied from `summary.md`. Times are median [minimum–maximum] (n).

**Load in the restore VM** (`summary.md`, *Load in the restore VM*). The vCPU wait is the guest's run-queue wait up to the first answer.

| Step | Achieved load | First answer, ms | vCPU wait, ms | Copies with a vCPU wait over 10 ms | over 100 ms |
|---|---|---|---|---|---|
| `none` | 0.01 [0.00–0.01] (5) vCPUs | 203.59 [141.88–321.97] (50) | 0.16 [0.01–0.74] (50) | 0 (0%) | 0 (0%) |
| `cpu-1` | 1.00 [1.00–1.00] (5) vCPUs | 194.73 [128.80–297.63] (50) | 0.42 [0.03–2.30] (50) | 0 (0%) | 0 (0%) |
| `cpu-2` | 2.00 [2.00–2.00] (5) vCPUs | 208.39 [148.26–278.79] (50) | 2.03 [0.36–16.68] (50) | 1 (2%) | 0 (0%) |
| `cpu-3` | 2.97 [2.97–2.98] (5) vCPUs | 244.52 [165.35–326.55] (50) | 15.68 [6.62–35.84] (50) | 44 (88%) | 0 (0%) |
| `cpu-4` | 3.72 [3.72–3.73] (5) vCPUs | 452.74 [269.32–546.21] (50) | 211.28 [72.14–268.12] (50) | 50 (100%) | 47 (94%) |
| `mem-40` | 47.79 [47.51–48.04] (5) % | 201.66 [176.41–306.28] (50) | 0.12 [0.00–1.10] (50) | 0 (0%) | 0 (0%) |
| `mem-60` | 65.49 [64.91–65.54] (5) % | 208.19 [154.12–260.52] (50) | 0.11 [0.00–0.92] (50) | 0 (0%) | 0 (0%) |
| `mem-80` | 82.28 [81.48–82.52] (5) % | 201.31 [135.45–386.79] (50) | 0.10 [0.00–0.55] (50) | 0 (0%) | 0 (0%) |

**Load in VMs beside the restore VM** (`summary.md`, *Load in VMs beside the restore VM*). The achieved demand is the load VMs' busy vCPUs. The *host cores the load's work came to* is the work rate against each load VM's calibration. The *host cores busy* figure comes from `top`.

| Step | Achieved demand, vCPUs | Host cores the load's work came to | Host cores busy | First answer, ms | vCPU wait, ms | Copies with a vCPU wait over 1 ms |
|---|---|---|---|---|---|---|
| `none` | 0.01 [0.01–0.05] (5) | 0.00 [0.00–0.00] (5) | 2.66 [2.56–3.03] (5) | 210.63 [143.42–267.39] (50) | 0.07 [0.00–0.54] (50) | 0 (0%) |
| `cpu-4` | 4.00 [4.00–4.00] (5) | 3.54 [3.48–3.57] (5) | 6.47 [6.42–6.75] (5) | 198.34 [157.35–267.57] (50) | 0.09 [0.00–1.05] (50) | 1 (2%) |
| `cpu-8` | 8.00 [8.00–8.01] (5) | 6.38 [6.33–6.43] (5) | 10.52 [10.50–10.75] (5) | 265.29 [152.46–332.96] (50) | 0.23 [0.02–2.91] (50) | 1 (2%) |
| `cpu-12` | 11.79 [11.76–11.82] (5) | 7.47 [7.21–7.58] (5) | 13.85 [13.84–13.88] (5) | 337.58 [193.74–539.20] (50) | 0.84 [0.06–8.68] (50) | 23 (46%) |

No copy in the beside arm had a vCPU wait over 10 ms.

From `summary.md`'s *Load VM calibration* and *Notes*:

- **Calibration.** The load VMs' calibrations drifted 0.6% to 1.0% between the start and the end of the beside arm.
- **Demand against the host's cores.** The beside arm's largest measured demand was 12.17 busy vCPUs, at `cpu-12` repeat 2: the load VMs' 11.82 plus the restore VM's 0.35. Over that series `top` showed the host's CPUs 99% busy, about 13.8 of its 14 cores.
  - **Against the 14 cores.** The note compares only those busy vCPUs with the 14 cores and adds that this "alone does not show that no vCPU waited for a core, since macOS places the threads and other host work shares the cores". Add the roughly 2 cores of other host work above, and the demand at `cpu-12` exceeds the 14 cores. Over the five `cpu-12` series, the host's CPUs were 98.92% [98.85–99.13] busy on average, and 100% at the busiest sample (*host CPUs busy* rows).
  - **Against the performance cores.** The demand also exceeds the 10 performance cores, so on average some busy vCPUs ran on efficiency cores or shared a core.
- **`mem-80` and the page cache.** In each of the 5 `mem-80` series, a snapshot file was under 99% in the page cache before the series, between 0.0% and 29.4%. As the method states for a memory step, this is noted, not failed.

## Method

**Machines.** Everything runs in Lima `vz` VMs (Ubuntu 26.04 arm64, no host directory mounted):

- `mf-restore-load` (`lima.yaml`): the restore VM, with 4 CPUs, 4 GiB of memory, a 30 GiB disk and nested virtualisation, so that `/dev/kvm` appears in it. `vm/versions.sh` refuses the run when KVM does not run in it, or when its Go is older than 1.24.
- `mf-restore-load-1` to `-3` (`lima-load.yaml`): the load VMs, each with 4 CPUs, 1 GiB of memory and a 10 GiB disk. They run nothing but `vm/load.py`, with the image's own `python3`.

Before anything starts, `run.sh` compares each of these VMs that exists with its yaml file: CPUs, memory and disk, as `limactl list` gives them. On a mismatch it refuses, and prints the command that lets the next run make the VM again (`limactl delete NAME`); it never edits or deletes a VM itself. Once the load VMs run, it also checks that each sees 4 CPUs. Nothing of the measurement runs on macOS itself, apart from `run.sh`.

**The restores.** These follow compute-fork's series, with restore-network's pool. One source microVM is booted and its counter advanced, then a full snapshot is taken. The source has 1 vCPU and 256 MiB, and runs Firecracker v1.18 with the guest kernel and root filesystem from Firecracker's CI. A series restores 10 copies one after the other, each kept alive while the next one is restored.

Each copy's network namespace is made before its window and claimed inside it, with the guest's neighbour entry pinned. The network setup is therefore not in the time, and neither are the roughly 1 s neighbour-resolution waits that compute-fork found. A fixed 2 s wait comes before every window.

Before each series, `measure.sh` reads the snapshot's state and memory files and the root filesystem through once, then measures the share of each file's pages in the page cache (`load.py resident`, `mincore(2)`). A share under 99% fails the run, except in a memory step, where it is noted: the memory load is what evicts it. Before the first series, after the snapshot, `measure.sh prepare` checks that this share can be read at all (`load.py residency-check`), in two parts. Linux's `mincore` shows a file's true residency only to root, the file's owner, or a caller that may open it for writing (anyone else sees every page resident), so the caller must be one of these for each of the three files. And it writes a 256-page file of its own beside the snapshot, reads it back, and drops its pages (`posix_fadvise(DONTNEED)`): every page must read as resident after the read, and at most 10% after the drop. If either part fails, the run stops as "residency unreadable". The offline tests cover only these decisions; the check itself runs only in the VM.

`mftool probe` times each restore. Its clock starts just before the restore command and stops at the first `200` to `GET /state`. A copy that does not answer is asked once more at the end of its series. That second ask tells a hung copy from a slow one. One warm-up restore comes first and is left out of every table.

**The vCPU wait.** When a copy's first answer arrives, the probe reads the schedstat of the copy's Firecracker threads (`-pidfile`). A reading cannot come before the answer it waits for, so it is taken right after it, and its lag (reading start minus first answer) is recorded per copy. `checks.py` uses the `fc_vcpu 0` thread's run-queue wait: the time the copy's vCPU was ready to run but waited for one of the restore VM's CPUs.

- A reading that does not lie between the first answer and the probe's end fails the run.
- A reading taken more than 2 ms after the first answer, a failed reading, and one without the vCPU thread are each a missing reading.
- A step whose vCPU wait is missing for more than 10% of its answered copies fails the run.

This wait is the guest's own count. It cannot show the host holding a vCPU off a core: a vCPU thread that macOS has descheduled is, for the guest, still running. The host's figures below are the beside arm's measure of contention.

**The load** (`vm/load.py`, Python's standard library only) is made of two kinds of process:

- *CPU workers.* Each spins at 100% of one CPU at normal priority, and counts the chunks of work it has done.
- *Memory hog.* It allocates P% of the `MemAvailable` measured just before it starts, and writes to every page of it every second. Its `oom_score_adj` is 1000, so if memory runs out, the hog is the process killed.

From 10 s after it starts, each load process checks about once a second that `load.json` lists it, and exits when it does not, so a load whose start failed or that was stopped cannot outlive it.

There are two arms, run in this order.

| Arm | Where the load runs | Steps |
|---|---|---|
| in-VM | in the restore VM itself; the load VMs are stopped | `none`, `cpu-1` to `cpu-4` (busy workers), `mem-40`, `mem-60`, `mem-80` |
| beside | in the load VMs, 4 workers in each VM the step needs | `none`, `cpu-4` (VM 1), `cpu-8` (VMs 1 and 2), `cpu-12` (all three) |

The in-VM arm shows contention inside the restore VM's own 4 vCPUs. The beside arm shows contention for the Mac's cores between VMs, which is what slice 2's slow copies met.

**Order and rests.**

- Each repeat runs its arm's steps in a shuffled order. The seed is `ORDER_SEED` (the start time unless set) plus the repeat, and 1,000 more in the beside arm; each order and its seed are recorded. The shuffle seeds `awk` with a SHA-256 hash of the seed, because `awk`'s first draws for consecutive seeds are correlated and would make consecutive repeats' orders alike.
- After each CPU step, the run rests 15 s.
- After the restore VM boots, and again after the load VMs boot, the run waits 20 s before it measures.

The rests do not reset the host. Heat and clock speed carry from one step to the next, and from the in-VM arm into the beside arm, so a step's figures depend in part on the steps before it. The shuffle spreads that over the steps; it does not remove it.

**A step.** These follow in order:

1. The machine list is recorded, and the load is started.
2. Every VM of the arm is read at three moments: *start*; *settled*, after the load has run alone for 10 s; and *end*, after the series. In between the settled and end readings, one series of 10 copies is made. While the series runs, `run.sh` reads the host's CPU busy share once a second from one `top -l 0 -s 1 -n 0` started for the series, and its load average before and after (`sysctl vm.loadavg`). That `top` costs the host about 0.05 of a core, plus about 0.3 s of CPU as it starts, and its own share is in the busy share it reports. Its first sample covers the time since boot and is left out, and the next comes a second later, so after a series shorter than that `run.sh` waits (up to 5 s) for one counted sample before it stops `top`; the step's load still runs then, so that sample still measures the step. A series with no counted sample (`top` failed) records an empty busy share, which counts as a missing reading.
3. The machine list is recorded again.
4. The load is stopped.

A reading holds the VM's monotonic clock, `/proc/stat`, `/proc/meminfo`, the pressure files (PSI), and the CPU time, work count and resident memory of each load process. Each step also records the host's core counts.

**Achieved load** is computed by `vm/checks.py` from the readings. It is the figure the plots use, never the requested step:

- In-VM CPU: the workers' CPU time over the series, in vCPUs, plus the restore VM's other work while the load ran alone. In the `none` step it is that other work alone, as measured. The copies' share of the VM is what is measured, so it is left out.
- In-VM memory: memory in use, as a % of the VM's (`MemTotal - MemAvailable`), the mean of the settled and end readings. The hog's resident memory is given the same way.
- Beside CPU, the load's *achieved demand*: the busy vCPUs of the load VMs together over the series, from their `/proc/stat` (user, nice, system, irq, softirq). The restore VM is not in it.

**Work rate, a measured outcome.** Under `vz`, steal reads 0, so a guest cannot see the share of the host it was denied. The beside arm therefore also gives the *host cores the load's work came to*: each load VM's work count over the series, divided by one worker's work rate measured alone in that VM (`load.py calibrate`, 5 s). Each load VM calibrates 3 times at the start of the beside arm and 3 times at its end, and each end's rate is the median of its 3, so one disturbed sample moves neither. A median that moved more than 10% between the two ends fails the run, as does a missing sample; both medians and the drift are reported. The work rate is an outcome, not a share of the host: it falls when macOS holds a vCPU off a core, and also when the cores clock lower with more of them busy, or when a worker runs on an efficiency core. The figures do not tell these apart.

**The host's figures.** Per step, the summary gives the host's CPU busy share over the series (mean and busiest sample, from `top`), the cores that share comes to, and the 1-minute load average after the series. These see what the guests cannot: work of the host and of every VM on it.

For the restore VM, each series gives its busy and stolen vCPUs and its CPU, memory and I/O pressure.

**Targets and tolerance.**

- A CPU step of N vCPUs is on target within 10% of N. That allows for the VM's own background work, while a worker at half speed or a missing worker still misses.
- A memory step is on target when the hog's resident memory is within 5% of its target.
- Besides its load, a VM may keep at most 0.25 vCPUs busy while the load runs alone: the restore VM in every step (its busy vCPUs less its workers' and hog's CPU time), and a load VM the step does not load.

A step that misses its target **while the load runs alone** (start to settled) is a *failed check*, and the run is rejected: such a step did not apply the load it states, so its copies say nothing about that load. A figure that misses **during the series** (settled to end) is counted as *off target* and reported, not failed: a load that loses ground to the copies beside it is the contention being measured, and the plots place those copies at the achieved figure either way.

**Host cores and demand.** At the start of the run, and again at every step, `run.sh` reads the host's core counts with `sysctl hw.ncpu`, `hw.perflevel0.logicalcpu` (performance cores) and `hw.perflevel1.logicalcpu` (efficiency cores). A step whose counts differ from the start's fails the run. On the Mac this slice was written on, they read 14 cores: an M4 Max's 10 performance and 4 efficiency cores.

The summary notes the beside arm's largest measured demand: the load VMs' busy vCPUs plus the restore VM's over the same series, with the host's busy share over that series beside it.

- When the demand exceeds the host's cores, the guests counted more busy vCPUs than there were cores, so some vCPUs were held off a core part of the time they counted as busy, and the note says so.
- When it does not, the note says so too, and that this alone does not show that no vCPU waited: macOS places the threads, and other host work shares the cores.
- When the demand exceeds the performance cores, the note adds that some busy vCPUs ran on efficiency cores or shared a core on average. `run.sh` cannot pin a vCPU to either kind of core, and the run cannot tell which happened.

**Checks** (`vm/checks.py`, run by `vm/summarize.py`; each has an offline test that catches its bad case). A *failed check* rejects the run. These are:

- a load off target alone;
- a load process dead at the settled or end reading;
- a load that outlived `load.py stop`;
- a VM holding a load the step does not start, or the wrong load;
- a VM busier than 0.25 vCPUs besides its load while the load ran alone;
- a step's load VM not running;
- a load VM running during the in-VM arm;
- another Lima machine running in a step's list;
- a snapshot file under 99% in the page cache before a series (a CPU or `none` step);
- a load VM's calibration that drifted more than 10% (median against median);
- host core counts that changed during the run;
- a step order that is not the plan's steps once each;
- a vCPU reading taken outside the first answer and the probe's end;
- a step whose vCPU wait is missing for more than 10% of its answered copies;
- a timed window without its pool claim, setup steps inside it, or readings out of order;
- a copy that answers with the wrong state, or did not answer and was not asked again;
- a missing record (the plan, a step's machine lists, load, cache or host record, a load reading, a calibration, a series);
- a step the plan cannot make.

Some findings are counted and listed but do not reject the run:

- *failed copies*: no answer;
- *slow copies*: 1,000 ms or more, or no answer;
- *off target*: load readings during series;
- *lost pins*: the neighbour entry was gone at the first answer;
- *missing readings*: a figure that could not be read. These are a copy's vCPU wait (as above), a pressure figure, a load process's CPU time, a load VM's work count, the page-cache share, the host's busy share or load average, and the host's core counts. Each is counted only, and the figure it feeds is left blank, except the vCPU wait, whose share per step is bounded as above.

**Repeats.**

- A full run makes 5 repeats of each step, with 10 copies per series and 3 load VMs.
- A quick run makes 1 repeat with 3 copies and 1 load VM. It checks the plumbing of both arms. Its beside arm tops out at 4 + 4 vCPUs, so **a quick run cannot oversubscribe a 14-core host**, and its figures say nothing about the top steps.

Timings are given as median [minimum–maximum] (n). Per step, the summary also gives the number and share of copies whose vCPU wait was over 1, 10 and 100 ms, out of the copies whose wait was read.

## How to run

```sh
measurements/restore-load/run.sh           # full run, on mains power, from a clean tree, the Mac to itself; output to results/
measurements/restore-load/run.sh --quick   # each arm and step once, 1 load VM; output to quick-results/ (ignored by git)
bash measurements/restore-load/test.sh     # offline tests on the host, with stand-ins only (about 10 minutes)
```

A full run takes about 12 to 13.5 minutes longer than the steps alone, for the rests (15 s after each of 35 CPU steps), the two boot settles and the calibrations (18, of 5 s each plus the call into the VM).

`run.sh` follows restore-network's:

- It creates any missing VMs, from `lima.yaml` and `lima-load.yaml`, and starts the ones that are stopped.
- It copies the tracked files of this directory, except `results/` and this README, into each VM, and checks a SHA-256 over them inside it.
- It runs `vm/setup.sh`, `vm/versions.sh`, `vm/measure.sh`, `vm/load.py` and `vm/summarize.py`, and holds the Mac awake with `caffeinate -i`.

**Which machines it stops.** An `EXIT` trap stops every load that is still running, then every VM this run started, and only those. It does this on success, on a failed step, and on an interrupt (`INT`, `TERM`, `HUP`). Once the cleanup has begun it ignores those signals, so a second interrupt cannot cut it short. A signal that was already ignored when `run.sh` started cannot be trapped, so it does not end the run: `INT` for a run started with `&` from a script, `HUP` for one started under `nohup`. Send such a run `TERM`. The machine sampler and the step's `top` watcher are started with `TERM` at its default even then, so that ending them works however `run.sh` was started. A VM that was already running when the run began is never stopped. The load VMs are left in place, stopped, and are not deleted.

To delete them and their disks, the owner runs:

```sh
limactl delete --force mf-restore-load-1 mf-restore-load-2 mf-restore-load-3
limactl delete --force mf-restore-load   # the restore VM, when it is no longer needed
```

**Machine lists.** A machine list holds:

- Lima's `mf-*` machines, by name and status;
- a count of Lima's other machines, and how many of them are Running.

Other machines appear only as counts, so the owner's machine names never reach the results.

**The census of the host's virtual machines.** `limactl list` sees only the Lima machines of the default Lima home. The census ([`../lib/vm-census.sh`](../lib/README.md)) sees every Virtualization.framework VM on the host, Docker Desktop's and Colima's included. The restore VM and every load VM are given to it as this run's own machines (`mf-restore-load,mf-restore-load-1,…`); their CPU is never judged. Its rules, its CPU limit and its report are described in [`../lib/README.md`](../lib/README.md).

It takes a sample:

- before the restore VM or any load VM starts;
- just before and just after each start or stop of one of this run's machines, so the first sample that sees a machine finds it holding its disk, and the machine is this run's own however soon it stops;
- with each 30 s machine sample;
- once at the end.

`run.sh` holds a lock from the sample before a start or stop to the sample after it, and the 30 s sampler skips its census sample while the lock is held. No sample is read while one of this run's machines is half up or half down. The census interval that spans a start or stop is therefore averaged over that start or stop, and no longer. Every other interval from the sampler's first sample to the end must be at most 45 s: the 30 s period and 15 s for a slow sample. A longer one would average another VM's burst over more time, so that 0.5 core for 30 s (over the limit across 30 or 45 s) could pass. The intervals before the measurement, while the restore VM is set up, are not bounded: nothing is timed then. When `run.sh` is to start or stop a machine and the lock has been held for more than 20 s (a whole sample, its memory read included, took 0.2 to 0.8 s on the host, so under 5 s with the census's two retries 1 s apart), the run stops there as a failed step. The samples hold process ids, so they stay in a file outside the output, deleted at exit; `versions.txt` gets their anonymous report.

**Ubuntu's automatic package jobs.** An `apt-daily`, `apt-daily-upgrade` or `unattended-upgrades` job inside a VM would compete with the measurement and could change its packages under it. `run.sh` masks the three units, with their timers, in the restore VM before `setup.sh` and in each load VM as it starts, before it is used (`../lib/guest-quiet.sh`, described in `../lib/README.md`). It takes each VM's package state just before its part of the measurement, the restore VM's before `measure.sh prepare` and a load VM's before its first `load.py` call, and compares it at the end: the load VMs' before they stop, the restore VM's after `measure.sh finish`. In any run, a quick one too, a VM whose units cannot be masked or that is not quiet then stops the run as a failed step before that VM is used. A VM whose dpkg status, apt, dpkg or unattended-upgrades logs, apt periodic stamps or apt journal changed, or could not be read, rejects the run, with the reasons printed after the VM's name. `versions.txt` records the verdict.

**When a full run is refused.** A full run is refused before it starts when:

- the restore VM or a load VM exists with other CPUs, memory or disk than its yaml file (a quick run is refused too);
- the host is not on mains power;
- the machine list cannot be read;
- any Lima machine other than `mf-restore-load` is Running: another measurement's, the owner's, or one of this slice's own load VMs;
- the census's first sample fails (the message gives the sample's reason, then any other line the census helper printed, such as a usage error);
- this directory, `../lib/vm-census.sh`, `../lib/guest-quiet.sh` or `../lib/guest-quiet.py` has uncommitted changes;
- `versions.sh` fails.

**When a run is rejected.** A rejected run leaves the output directory as it was and prints where its output stays. A run is rejected when:

- a step fails;
- a VM's package state changed during the measurement or could not be read;
- `measure.sh` or `summarize.py` exits non-zero (a failed check);
- `pmset -g log` shows a host sleep, or cannot be read;
- an output is missing;
- the output names the host or its place: the local user, the host's `LocalHostName`, a path under `/Users/` or `/home/`, the host's time zone or any part of it after the region (the city, and a three-part zone's middle part) as a whole word (written with its underscore or a space; a zone without a place, such as UTC or one under `Etc/`, gives none), or the battery's name or id. Matches are listed by file and pattern number, never by the text found. A name that cannot be read rejects the run too. The scan runs in the C locale, so a byte that is not UTF-8 before a name does not hide it.

A full run is also rejected when any of the following happens; a quick run only notes it:

- another Lima machine was Running in a 30 s sample, in a step's list, or at the end;
- a sample could not read the machine list;
- the sampler died;
- the samples left a gap of more than 75 s;
- the census found a VM, other than this run's own, that was not running at its first sample (`new-vm`);
- the census found the other VMs together over its CPU limit in a sample interval (`other-vm-cpu`);
- a census sample failed (`census-failed`), including one whose helper exited non-zero without printing its own failed line, which run.sh records as `failed sample aborted, exit N` in the helper's format, as the other census slices do;
- the census samples left more than 45 s between two samples outside a start or stop of this run's machines.

A VM that was already running at the first sample is not rejected while it stays under the limit, so an idle Docker Desktop or Colima can stay up.

The counts are printed last.

**Outputs.** `results/` holds:

- `samples.jsonl`, the restore VM's records, including the residency check, each copy's vCPU reading and each series' page-cache shares;
- `load.jsonl`: the plan with the host's cores and the order seed, each repeat's step order, the load readings, starts and stops, the machine lists and host figures of each step, the load VMs and their calibrations;
- `summary.md` and `summary.json`, per arm and step: the achieved load (the beside arm's achieved demand), the host cores the load's work came to, the restore VM's other work, the time to first answer, the vCPU wait and its reading's lag, the copies over each wait line, snapshot loaded to first answer, the restore VM's busy and stolen vCPUs and pressure, the host's busy share and load average, the lowest page-cache share, and the failed, slow and off-target counts; then the calibrations, and every check, finding and note;
- `first-answer-vs-load.svg`: the time to first answer against the achieved load. Each copy is a dot, and each step's median a diamond. The y axis is logarithmic, with the 1,000 ms line. A copy with no answer is a cross above the plot.
- `vcpu-wait-vs-load.svg`: the vCPU wait against the achieved load, drawn the same way. A copy without a wait reading is left out, and a wait under 0.01 ms is drawn at 0.01 ms. Every mark in both plots has a tooltip.
- `measure.log`;
- `versions.txt`: the commit, source hash, the census helper's SHA-256, the guest-quiet helper's two SHA-256s, times, power, host cores, sleeps, machine lists, the census report with the other VMs unnamed, the VMs' package-state verdict, and tool versions;
- `lima-machines-during-run.txt`: every 30 s, the host's load averages, its CPU busy share and the machine list;
- `timesync-journal.txt`.

To recompute the summary and the plots without measuring again, run `python3 vm/summarize.py <dir>` on a directory that holds `samples.jsonl` and `load.jsonl`.

**Offline tests.** `test.sh` runs the Python tests:

- every check against its bad case;
- the summary and the plots;
- `load.py` on a made-up `/proc`, and the residency check's decisions on made-up page counts and file owners;
- the step-order shuffle: consecutive seeds give unrelated orders;
- `lib.sh`;
- `run.sh` under stand-ins for Lima, the `ps`, `lsof` and `footprint` the census reads and its clock (`perl`), `top`, `pmset`, `caffeinate`, `sleep`, `date`, `sysctl`, `readlink` (the host's time zone, so no test depends on this machine's), `id`, `scutil` and `grep` (the user name and host name the privacy scan reads, and its search, each failing on demand), each VM's `systemctl`, `journalctl` and `dpkg` (`../lib/guest-quiet-standins`) and the VM scripts: the guest-quiet masks and checks of each VM, the refusals, the rejections, the census's verdicts, when it samples and the gaps between its samples, and which machines and loads are stopped, including on a second interrupt during the cleanup, and that a run started with `TERM` ignored still ends its machine sampler and `top` watcher. The simulation starts `run.sh` with `INT`, `TERM` and `HUP` at their defaults, so its interrupts land however the suite itself was started; the two tests of the ignored `TERM`, one for the sampler and one for the watcher, start it with `TERM` ignored.

It also runs the census helper's tests (`../lib/test-vm-census.sh`) and the guest-quiet helper's (`../lib/test-guest-quiet.py`). When Go is installed, it also runs `gofmt`, `go vet` and `go test` of the two Go modules, including the probe's reading at the first answer. It starts no VM, Firecracker or load.

## What this does not cover

- **The host's own load.** The load is made only in Lima VMs, never as processes on macOS, so contention from host processes (a browser, a build) is not stepped. The host's busy share and load average are recorded for each series, but not controlled.
- **VMs the census cannot see.** VMs on another hypervisor than Virtualization.framework (QEMU-based Lima or Colima machines, UTM's QEMU machines, Parallels, VMware) are not counted, beyond what Lima's own list shows of its default home. A VM that starts and ends between two samples, which are 30 s apart (at most 45 s, or the length of a start or stop of this run's machines), is not seen. The limit is judged on the average over each sample interval, the one spanning a start or stop included, so a short burst that keeps the interval's average under it passes. See [`../lib/README.md`](../lib/README.md) for the rest.
- **Host contention in the vCPU wait.** The wait is read only in the guest, which cannot see a vCPU held off a core by macOS. The beside arm's contention shows only in the host's figures and the work rate, per series, not per copy.
- **Where vCPUs run, and at what clock.** They cannot be pinned to performance or efficiency cores, and the cores clock lower as more of them are busy. The beside arm's figures mix both kinds and clocks in proportions macOS chose, and those are not recorded.
- **Shared caches and memory bandwidth.** The workers spin on a few integers and the hog writes one byte per page; contention for the chip's shared caches and memory bandwidth is not stepped or measured.
- **Memory pressure beside the restore VM.** It is not measured. The load VMs run only CPU load, in 1 GiB each, so memory steps are made only inside the restore VM. Pressure on the Mac's own memory is not stepped.
- **Disk and network load, and a cold cache.** These are not stepped. The page cache is checked warm before every series; in a memory step, the hog can evict snapshot pages, which is noted, not prevented. compute-fork measures restores with the caches dropped.
- **Steal.** It reads 0 under `vz`. The load's work rate against its calibration is the only stand-in, and it mixes waiting, clock speed and core kind.
- **One restore setup.** Only a 1-vCPU, 256 MiB microVM with a small Go service is restored, in series of 10. Larger guests, or many copies restored at once, are not measured.
- **Slow copies are counted, not diagnosed.** Each comes with its vCPU wait and its restore VM's pressure, but compute-fork's per-copy diagnostics are not repeated here.
- **The load's own shape.** The load is steady. Bursty load, or load that starts during a restore, is not measured.
