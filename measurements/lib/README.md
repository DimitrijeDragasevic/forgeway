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

**A sample** lists every `com.apple.Virtualization.VirtualMachine` process with its start time, cumulative CPU time (user and system) and resident memory, all from one `ps -A` call, so no machine can end between being listed and being read. A machine is told apart by its process id together with its start time, so a reused process id is another machine. A sample holds process ids, so `FILE` stays out of `results/`.

**The slice's own machine** is the listed machine process that holds its disk open: `lsof -t "${LIMA_HOME:-$HOME/.lima}/VM/disk"`, the same test as real-app's stage B. Only machine processes count, so another process holding the disk (a backup tool, say) is not taken for it. The parent process is no help: the hostagent does not start these processes, and their parent is `launchd`. Seen once as the own machine, a process stays the own machine for the whole run, which covers the moments while it starts and stops and has its disk closed. `lsof` exits 1 when no process holds the disk, and that is an answer, not a failure. The machine's state is read from `limactl list` after `lsof`, so a machine that ends between the listing and the `lsof` read is not `Running` there. A sample fails when `ps` or `limactl list` fails, when `limactl list` puts `VM` in another directory than `LIMA_HOME/VM`, when two machine processes hold the disk, or when `limactl list` says `VM` is `Running` and none holds it. Limits: it depends on `lsof` seeing the files of the machine process, which runs as the user (no root needed); it depends on Lima's layout, the disk at `LIMA_HOME/VM/disk` (Lima 2.x); and the own machine's CPU is reported but never judged.

**The report** names the own machine by its `mf-*` name and every other one as "other VM 1..n", numbered by start time, with its start time, its CPU in cores and its resident memory. It names no process, path, other machine or user. It ends with `census verdict: pass` or `census verdict: reject (REASONS)`. A slice appends it to the file where it records the run's host conditions.

**Reject reasons**, in this order:

- `new-vm`: a machine other than the own one appeared after the first sample, even if it was gone again by the end.
- `other-vm-cpu`: the machines other than the own one used more than the limit together, averaged over an interval between two samples. An interval shorter than 10 s is joined to its neighbour (the next one, or for the last interval the one before), so a sample taken just after another does not judge a second of CPU time on its own.
- `census-failed`: a sample failed, or fewer than two samples succeeded.

**The limit**, `VM_CENSUS_CPU_LIMIT` in `vm-census.sh`, is 0.25 core: the other machines together may use a quarter of one core, about 1.8% of a 14-core host, averaged over each interval. Exactly 0.25 passes; 0.251 is rejected. It is defined there only; slices and tests read it with `vm-census.sh limit`, and the tests set their loads as shares of it, so a change of the value needs no other edit. It was set against idle machines, which are not free. Real-app's stage B census measured two idle Colima machines and Docker Desktop's idle machine together at 0.086 to 0.098 core over five minutes. On 2026-11-26, over 20 intervals of 31 s, Docker Desktop's idle machine used 0.076 to 0.089 core, the two idle Colima machines 0.006 to 0.012 core each, and all three together 0.090 to 0.105 core (mean 0.096). The limit leaves room for that idle load and rejects a machine doing real work beside a run.
