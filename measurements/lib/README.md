# Shared helpers of the measurement slices

## vm-census.sh: every virtual machine on the Mac

`limactl list` sees only the Lima machines of the default `LIMA_HOME`. Colima's machines (under `~/.colima/_lima`), Docker Desktop's machine and any other user of Apple's Virtualization.framework are invisible to it. `vm-census.sh` sees all of them: each Virtualization.framework machine runs as its own process of `com.apple.Virtualization.VirtualMachine`, whatever started it.

```sh
measurements/lib/vm-census.sh limit             # the other-VM CPU limit, in cores
measurements/lib/vm-census.sh sample VM         # one sample; exit 1 when it failed
measurements/lib/vm-census.sh report VM FILE    # the anonymous report of FILE's samples; exit 0 pass, 1 reject
measurements/lib/vm-census.sh reasons VM FILE   # the reject reasons, space-separated; an empty line is a pass
bash measurements/lib/test-vm-census.sh         # offline tests, with stand-ins for ps, lsof, limactl and the clock
```

`VM` is the slice's own Lima machine and must be named `mf-*`. `FILE` holds the output of successive `sample` calls; the first is taken at the start of the run, before the slice starts its machine. The census only reads (`ps`, `lsof`, `limactl list`): it installs nothing and never signals or changes a process.

**A sample** lists every `com.apple.Virtualization.VirtualMachine` process with its start time, cumulative CPU time (user and system) and resident memory, all from one `ps` call. A machine is told apart by its process id together with its start time, so a reused process id is another machine. A sample holds process ids, so `FILE` stays out of `results/`.

**The slice's own machine** is the process that holds open a file in the instance directory that `limactl list` gives for `VM` (its disk and its serial log). The parent process is no help: the hostagent does not start these processes, and their parent is `launchd`. Seen once as the own machine, a process stays the own machine for the whole run, which covers the moments while it starts and stops and has its disk closed. A sample fails when `ps` or `limactl list` fails, when two machine processes hold the directory, or when `limactl list` says `VM` is `Running` and none holds it. Limits: it depends on `lsof` seeing the files of the machine process, which runs as the user (no root needed); it identifies only Lima machines of the default `LIMA_HOME`, the one `limactl` uses in the slice; and the own machine's CPU is reported but never judged.

**The report** names the own machine by its `mf-*` name and every other one as "other VM 1..n", numbered by start time, with its start time, its CPU in cores and its resident memory. It names no process, path, other machine or user. It ends with `census verdict: pass` or `census verdict: reject (REASONS)`. A slice appends it to the file where it records the run's host conditions.

**Reject reasons**, in this order:

- `new-vm`: a machine other than the own one appeared after the first sample, even if it was gone again by the end.
- `other-vm-cpu`: the machines other than the own one used more than the limit together, averaged over an interval between two samples. An interval shorter than 10 s is joined to its neighbour (the next one, or for the last interval the one before), so a sample taken just after another does not judge a second of CPU time on its own.
- `census-failed`: a sample failed, or fewer than two samples succeeded.

**The limit**, `VM_CENSUS_CPU_LIMIT` in `vm-census.sh`, is 0.05 core: the other machines together may use a twentieth of one core, averaged over each interval. It is defined there only; slices and tests read it with `vm-census.sh limit`, and the tests set their loads as shares of it, so a change of the value needs no other edit. Idle machines are not free: on 2026-11-26, over 20 intervals of 31 s, Docker Desktop's idle machine used 0.076 to 0.089 core and two idle Colima machines 0.006 to 0.012 core each, 0.090 to 0.105 core together. With them running, every full run is rejected at 0.05.
