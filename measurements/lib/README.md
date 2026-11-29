# Shared helpers of the measurement slices

## vm-census.sh: the Virtualization.framework machines on the Mac

`limactl list` sees only the Lima machines of the default `LIMA_HOME`. Colima's machines (under `~/.colima/_lima`), Docker Desktop's machine and any other user of Apple's Virtualization.framework are invisible to it. `vm-census.sh` sees every machine that runs on Virtualization.framework: each runs as its own process of `com.apple.Virtualization.VirtualMachine`, whatever started it. Machines on another hypervisor are not covered (see the end of this section).

```sh
measurements/lib/vm-census.sh limit             # the other-VM CPU limit, in cores
measurements/lib/vm-census.sh sample VM         # one sample; exit 1 when it failed
measurements/lib/vm-census.sh report VM FILE    # the anonymous report of FILE's samples; exit 0 pass, 1 reject
measurements/lib/vm-census.sh reasons VM FILE   # the reject reasons, space-separated; an empty line is a pass
bash measurements/lib/test-vm-census.sh         # offline tests, with stand-ins for ps, lsof, limactl and the clock
```

`VM` is the slice's own Lima machine and must be named `mf-*`. A slice that runs more than one machine of its own (a measured machine and load machines beside it, say) gives them all as one comma-separated list, `mf-a,mf-b,mf-c`. Each name must be `mf-*` and appear once, compared without case (the host's volume ignores case, so `mf-x` and `mf-X` are one machine directory), and the list must have no empty entry. Anything else exits 2. `FILE` holds the output of successive `sample` calls with the same `VM`; the first is taken at the start of the run, before the slice starts any of its machines. The census only reads (`ps`, `lsof`, `limactl list`): it installs nothing and never signals or changes a process. Each slice that uses it runs `test-vm-census.sh` with its own offline tests.

**A sample** lists every `com.apple.Virtualization.VirtualMachine` process with its start time, cumulative CPU time (user and system) and resident memory, all from one `ps -A` call, so no machine can end between being listed and being read. A machine is told apart by its process id together with its start time, so a reused process id is another machine. A sample holds process ids, so `FILE` stays out of `results/`.

**The slice's own machine** is the listed machine process that holds the machine's disk open, as `lsof -t "${LIMA_HOME:-$HOME/.lima}/VM/disk"` reports it. With a list, all the listed disks are read with one `lsof -F pn` call, which prints each holder's process id and the path of each listed disk it holds. `lsof` prints a path with its symlinks resolved but otherwise as given, so it is given each disk's path resolved and prints it back unchanged, however `LIMA_HOME` is spelled (with `./`, a trailing `/` or relative) (each `lsof` call costs about 0.2 s of system CPU, so one call per disk would cost about 0.9 s for four machines every sample), and every sample line of an own machine ends `own NAME`, naming the listed machine whose disk it holds; with one name the line ends `own`, as it always has. Only machine processes count, so another process holding the disk (a backup tool, say) is not taken for it. The parent process is no help: the hostagent does not start these processes, and their parent is `launchd`. Seen once as the own machine, a process stays the own machine for the whole run, which covers the moments while it starts and stops and has its disk closed. `lsof` exits 1 when no process holds the disk, and that is an answer, not a failure. The machine's state is read from `limactl list` after `lsof`, so a machine that ends between the listing and the `lsof` read is not `Running` there.

A machine that starts during a sample can be `Running` in `limactl list` while its process was not yet listed by `ps`, or did not yet hold its disk. A sample that finds any listed machine `Running` and held by no machine process is therefore taken again whole (`ps`, `lsof`, `limactl list`), up to three reads in all, 1 s apart, and fails only if the third read finds the same. A sample also fails when `ps` or `limactl list` fails, when `limactl list` puts a listed machine in another directory than `LIMA_HOME/VM` (both compared with their symlinks resolved, so a `LIMA_HOME` or home reached through a symlink still matches), when two machine processes hold one listed machine's disk, or when one machine process holds the disks of two listed machines (which of them it is cannot be told).

**The report** names each own machine by its `mf-*` name and every other one as "other VM 1..n", numbered by start time, with its start time, its CPU in cores and its resident memory. It names no process, path, other machine or user. Another machine that ended between two samples is reported as "other VM n ended between T1 and T2; its load in that interval was not recorded": its CPU time from the last sample to its end is unknown, so that interval leaves it out. This does not reject the run. The report ends with `census verdict: pass` or `census verdict: reject (REASONS)`. A slice appends it to the file where it records the run's host conditions.

**Reject reasons**, in this order:

- `new-vm`: a machine other than the own ones, absent from the first sample, was seen by any later sample, even if it was gone again by the end. A machine that appeared and ended between two samples is seen by none and is not reported. An own machine that a slice starts and stops during its run is not new, provided some sample sees it holding its disk: a slice samples right after such a start returns.
- `other-vm-cpu`: the machines other than the own ones together used more than the limit, averaged over each sample interval of at least 10 s; shorter ones are joined to the next (the last, which has no next, to the one before), because a CPU-time difference over a few seconds is mostly noise.
- `census-failed`: a sample failed, or fewer than two samples succeeded.

**The limit**, `VM_CENSUS_CPU_LIMIT` in `vm-census.sh`, is 0.25 core: the other machines together may use a quarter of one core, about 1.8% of a 14-core host, averaged over each sample interval. Exactly 0.25 passes; 0.251 is rejected. It is defined there only; slices and tests read it with `vm-census.sh limit`, and the tests set their loads as shares of it, so a change of the value needs no other edit. It was set against idle machines, which are not free. On 2026-11-26, over 20 intervals of 31 s, Docker Desktop's idle machine used 0.076 to 0.089 core, the two idle Colima machines 0.006 to 0.012 core each, and all three together 0.090 to 0.105 core (mean 0.096). The limit leaves room for that idle load and rejects a machine doing real work beside a run.

**What it does not cover:**

- Machines on another hypervisor than Virtualization.framework: QEMU-based Lima or Colima instances (`vmType: qemu`), UTM's QEMU machines, Parallels and VMware. They run as processes of their own executables, which the census does not list.
- The own machines' CPU: it is reported but never judged.
- An own machine that no sample sees holding its disk. A sample that lists it while it starts (its process listed, its disk not yet held, the machine not yet `Running`) takes it for another machine, and if it is gone before any later sample sees it hold its disk, it stays one: it is reported as new (`new-vm`), and its CPU counts toward the limit. This can only reject a run that was clean, never pass one that was not.
- Machines whose files `lsof` cannot see. The machine process runs as the user, so no root is needed for the own machine.
- Another Lima layout than the disk at `LIMA_HOME/VM/disk` (Lima 2.x).
- The CPU an ended machine used between the last sample that listed it and its end.

## guest-quiet: no automatic package job under a measurement

Ubuntu's automatic package jobs (`apt-daily`, `apt-daily-upgrade`, `unattended-upgrades`) change a guest while it is measured. An audit of the accepted finals on 2026-11-29 found one, browser-determinism's repeat, during which an automatic upgrade changed 21 packages. Every slice that boots an Ubuntu guest therefore masks the three units before it measures and refuses a run whose guest package state changed between the measurement's start and its end. `guest-quiet.py` does both inside the guest. A slice's `run.sh` sources `guest-quiet.sh` and calls it:

```sh
. "$HERE/../lib/guest-quiet.sh"
gq_run quiet -- vm sudo            # before anything is measured
gq_run start "$RUN_ID" -- vm sudo  # at the measurement's start
gq_run end "$RUN_ID" -- vm sudo    # at its end; prints the reasons, returns 1 when there is one
gq_record "$REASONS"               # the line for the run's record: unchanged, or the reasons
gq_hashes                          # "SHA-256 A, SHA-256 B" of guest-quiet.sh and guest-quiet.py, for the same record
python3 -I measurements/lib/test-guest-quiet.py        # offline tests of the helper
python3 -I measurements/lib/test-guest-quiet-guard.py  # the class guard over every slice
```

The command after `--` runs its arguments as root in the guest with standard input passed through: `limactl shell VM sudo`, or a function of the slice's that does that. `gq_run` pipes `guest-quiet.py` in on standard input (`python3 -I -B - STEP`), so no slice copies it. The guest needs only `python3`, which every Ubuntu cloud image has.

Both files take part in every run of a slice that uses the helper, as `vm-census.sh` does in the runs of the slices that use it. So such a slice's full run counts uncommitted changes in `../lib/guest-quiet.sh` and `../lib/guest-quiet.py` in its clean-tree check (the `git status --porcelain` it counts names them) and refuses to start on any, and its record of the run holds `gq_hashes`, which is not in the slice's own source hash.

- **quiet** masks `apt-daily.timer`, `apt-daily-upgrade.timer` and `unattended-upgrades.service` and stops the two timers. It waits, killing nothing, up to 30 minutes for a running upgrade to end and for both timers to be inactive, stopping the timers again on each poll, because an upgrade stopped in the middle leaves packages half-configured. It then finishes a package change that was cut off (`dpkg --configure -a`, with every service start denied). It refuses unless each unit's unit file state is `masked` (read one unit at a time), both timers' ActiveState is `inactive`, no upgrade runs and `dpkg --audit` is empty. The exit codes of `systemctl mask` and `systemctl stop` are reported, and their error output and `dpkg`'s are passed on, never dropped; the states read afterwards decide.
- **start ID** first waits, the same way but up to 5 minutes and without stopping anything, for a running upgrade to end and for both timers to be inactive. It then keeps a snapshot in the guest (`/var/lib/mf-guest-quiet/ID.start.json`). It holds the boot id, the sha256 of `/var/lib/dpkg/status`, and the size and modification time of apt's `history.log` and `term.log`, of `dpkg.log`, of both unattended-upgrades logs and of each stamp under `/var/lib/apt/periodic`. It also holds the state and invocation id of `apt-daily.service` and `apt-daily-upgrade.service`, the unit file states of the three units, the ActiveState of the two timers and the number of upgrades running. It refuses when a unit is not masked, a timer is not inactive, an upgrade is running or a value could not be read.
- **end ID** takes the same snapshot and compares it with the start. Any of these refuses the run: a changed dpkg status hash, log or stamp; a new invocation id of either apt service in the same boot; a journal line either service wrote since the start; anything the start refuses; and any value that could not be read, because a check that cannot see is no pass. A log rotated away or emptied and not written since is no change.

Each reason is a fixed identifier with at most a unit name, a path under `/var` or a count: `not_masked UNIT`, `timer_active TIMER`, `apt_busy`, `dpkg_unfinished`, `apt_running`, `packages_changed`, `apt_log_changed PATH`, `apt_job_ran UNIT`, `apt_journal N`, `unreadable FIELD`, `no_start_snapshot`, and `guest_quiet_failed STEP exit N` when the helper could not run. An upgrade is a process whose program or first argument is `apt`, `apt-get`, `dpkg`, `unattended-upgrade` or `apt.systemd.daily` (not the `unattended-upgrade-shutdown` helper), or either apt service not inactive.

**Offline tests.** `guest-quiet-standins/` holds stand-ins for the guest's `systemctl`, `journalctl` and `dpkg`. With them first on `PATH` and `MF_GUEST_QUIET_ROOT` naming a scratch folder that stands for the guest's `/`, the helper runs on the host (`MF_GUEST_QUIET_WAIT_S` shortens both waits). The `journalctl` stand-in answers only the helper's own call and hands any other, such as a slice's read of its clock services, to the next `journalctl` on `PATH`, so a slice's own stand-in still answers it. `standin.py make-guest` makes that folder, and `standin.py change KIND` changes its package state mid-run, as an upgrade would (see `standin.py`). Each slice's simulation of its `run.sh` uses them to prove three things: a run on a guest that changed is refused, a run on an unchanged guest passes, and the mask comes before the measurement.

**The class guard** (`test-guest-quiet-guard.py`) fails when a `measurements/<slice>/` whose code creates or starts a Lima VM does not source `guest-quiet.sh` and call `gq_run quiet`, `gq_run start` and `gq_run end`, and when such a slice counts no `../lib/guest-quiet.sh ../lib/guest-quiet.py` in a `git status --porcelain` or records no `gq_hashes`. A call counts only where it runs: comments are left out, a wrapper function counts at the places it is called and not at its definition, and a function nothing calls does not count. A slice that measures in more than one VM is named in the guard's `VMS` with each VM's variable, and must reach each step once for each (restore-load: its restore VM and its load VMs); a slice whose step takes its VM as an argument fails until it is named there. database-fork (`guest/sysguard.py`), replay-concurrency's mask (`vm/provision.sh`) and real-app's mask (`guest/aptquiet.py quiet`) predate the helper and are held to their own calls, which the guard names; database-fork, which does not use the helper's check, is not held to its files.

**What it does not cover:**

- Snap refreshes; database-fork holds them itself.
- A package change the slice's own harness makes between the start and the end. It is refused like any other.
- What happens before `quiet`, such as an upgrade that ran at boot. It changed the guest before the start snapshot, so it is not refused; each slice's versions record shows the state the run measured.
