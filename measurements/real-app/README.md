# Real application, stages A to D

Stages A, B, C and D of slice 5 of [the measurement plan](../../docs/plans/fork-replay-measurements.md#slice-5-real-app).
Stage A is described first; [stage B](#stage-b),
[stage C](#stage-c-record-and-replay) and
[stage D](#stage-d-the-pages-in-the-browser-modes) build on it and have sections of
their own.

## Question

What does a real web application cost to bring up from its database dump, inside a
VM with no route to the internet? The figures: how long the restore takes and how
much disk it uses; how long the server takes to answer its login page and a first
logged-in workspace page; what each step of a scripted logged-in session costs cold
and warm (time, bytes, SQL statements); what the server holds afterwards (memory,
database connections); and how much of what it serves is the same when the same
session runs twice against the same database state with no control at all.

The subject is the owner's application (Next.js on Node 22, PostgreSQL 16) with its
development database. Nothing that shows its content is in this repository. The
harness here is generic; everything specific is in a private profile. `results/`
holds only timings, counts, sizes and hashes, and names the steps by letter. A
sample application in `sample/` exercises the same harness from a clean checkout.

`results/` holds the output of full runs only: stage A's is in `results/real/full/`,
stage B's in `results/real/stage-b/full/`, stage C's in `results/real/stage-c/full/`
and stage D's in `results/real/stage-d/full/`,
each summarized under [Results](#results). A rejected stage B full run is kept in
`results/real/stage-b/rejected/` with its reason ([Stage B, real
profile](#stage-b-real-profile)). Quick runs are for checking the harness and are not
committed.

## How to run

```
./run.sh --quick                    # the sample application, two of every loop a full run repeats
./run.sh                            # the sample application, full run
./run.sh --profile DIR [--quick]    # another application, described by the profile in DIR
./run.sh --stage b [--quick] ...    # stage B (below)
./run.sh --stage c|d [--quick] [--profile DIR]  # stage C or D (stage A is --stage a, the default)
tests/faults.sh [--vm|--vm-b [CASE...]|--vm-reach]  # the fault tests (below)
tests/fullrun.sh                    # run.sh's full-run path against stand-ins (below)
tests/pipe-guard.sh                 # no pipe into a reader that stops early (Fault tests)
python3 -I tests/test_diffclass.py  # the comparison's tests
python3 -I tests/test_states.py     # the tests of the comparison between restores
python3 -I tests/test_stage.py      # the install record, the stage's end, the summary's words
python3 -I tests/test_stage_cd.py   # stages C and D: every acceptance rule, both stages against stand-ins
python3 -I tests/test_stage_b.py    # stage B's checks, cleanup and faults (below)
python3 -I tests/test_appdata.py    # the check before the route opens (below)
python3 -I tests/test_aptquiet.py   # Ubuntu's own upgrades masked, and the guest's state (below)
python3 -I tests/test_limactl_flags.py  # every flag passed to limactl exists in this host's limactl (Fault tests)
./commit-check.sh NAMES_DIR         # the gate before every commit of this slice (below)
./refresh-sample-names.sh .runs/ID  # rewrites sample/profile/leak-names.txt from a run of the sample (below)
```

The Python tests run under Python 3.9 or later, so under the system `/usr/bin/python3`
of macOS too. The tests in `test_stage_b.py` that run slice 1's code skip below
Python 3.12, which that code needs (the VM has a later one).

Requirements on the host: Lima 2.x with the vz driver, `jq`, `perl`, and mains power.
Nothing is installed on the host. The first run creates the VM `mf-real-app` from
`lima.yaml` and its 60 GiB data disk `mf-real-app-data`. Stages C and D run on a VM of
their own, `mf-real-app-cd`, made from the same `lima.yaml` with the data disk
`mf-real-app-cd-data`. The tools inside the VM are installed by `guest/setup.sh` in a
window with the route open (below), and those of stages C and D by
`guest/setup-cd.sh`.

Each run has an id and a private folder: `<notes_dir>/<run id>` for a profile that
names `notes_dir` (required for a profile outside this directory), `.runs/<run id>`
(git-ignored) for the sample. Every file the run produces stays there and is never
deleted by a later run: `out/` is the run's output, the rest is private (logs, saved
responses, the lists the leak check used, its hits). Only fixed messages and numbers
reach the terminal: lines from the VM pass through the vocabulary filter
(`vocab-check.sh filter`), which withholds any line with a word outside
`vocabulary.txt`.

`run.sh` keeps the Mac awake with `caffeinate -i` and refuses to start on battery or,
for a full run, with uncommitted changes in this directory or in the shared
guest-quiet helper `../lib/guest-quiet.sh` and `../lib/guest-quiet.py`, which every
stage runs (untracked files included; for stage B also in the census helper
`../lib/vm-census.sh`). It starts the VM if it is stopped, stops it again at the end, and samples
`limactl list` and the power source every 30 s. On an interrupt (INT or TERM) it
stops the stage's unit in the VM, then removes every copy of the subject's data from
the VM, then ends the sampler with the sample or sleep it is in (it runs in a process
group of its own, so none of its commands outlives `run.sh`), then stops the VM, and exits 130 (3 when the cleanup did not complete,
below). A second interrupt during that cleanup is ignored. Each command of the
cleanup is ended after 300 s (`MF_CLEANUP_LIMIT`), so a hung one cannot keep the
cleanup from going on to stop the VM.

A cleanup that did not complete is stated on stderr and in `cleanup.log` in the run's
private folder, and `run.sh` then exits 3, whether the run was accepted, rejected or
interrupted; the acceptance and the copy to `results/` do not change. Every step of
the cleanup that failed or was ended at the limit counts, each stated with what it
can leave behind:

- stopping the stage's unit, when the unit may still run afterwards (its state is
  neither `inactive` nor `failed`, or cannot be read): the stage and the application
  may still run in the VM. A unit that has ended is gone (it runs with `--collect`),
  so its stop exits 5; that is no failure;
- closing the route out, or the route the fault test left open: the VM may still have
  a route to the internet, and nothing may run in it until it is closed; the message
  gives the command that closes it;
- fetching the run's files (when the run stopped before it fetched them): some may be
  missing from its private folder;
- the scrub: the subject's data, or a core dump, may stay on the VM's disks, which the
  next run's first scrub removes before it copies anything in;
- removing the run's folder in the VM: the message gives the command that removes it;
- `limactl stop`: the VM may still run; the message gives the command that stops it.
  A later run finds it running, so it does not stop it at its end either.

A run is rejected, and `run.sh` exits 1, naming the reasons, when any of these holds
(`reject_reasons` in `lib.sh`):

- a check in `checks.txt` failed, or the stage did not finish;
- the leak check or the vocabulary check failed (below);
- for a run of the sample: the names lists it wrote differ from
  `sample/profile/leak-names.txt` (`sample_names_changed`; see [The sample](#the-sample));
- `pmset -g log` shows a sleep between start and end, or cannot be read;
- the host was not on mains power at the end;
- a fault was injected (`MF_FAULT`, for the fault tests);
- the guest rebooted, its packages changed, a database server it ran at the stage's
  start restarted, or its state could not be read (`guest_rebooted`,
  `packages_changed`, `postgres_restarted`, `guard_unreadable`; see [Ubuntu's own
  upgrades](#ubuntus-own-upgrades));
- a crash during the stage, or during the rest of the run outside its windows, a
  journal that cannot be read for either count, or a core dump handler not kept to the
  stage's end (`core_dump_during_stage`, `core_dump_during_run`,
  `core_journal_unreadable`, `core_handler_not_kept`; see [Core dumps](#core-dumps));
- for a full run: a `limactl list` sample failed, showed the stage's VM not Running,
  showed another machine Running, or showed battery power; or files in this
  directory changed during the run. That check covers only Lima's `mf-*` machines;
- for a full stage B run: the census of every virtual machine on the host failed, or
  found another VM that appeared or that used more CPU than allowed (see
  [the census](#the-census-of-the-hosts-virtual-machines)).

An accepted full run replaces `results/<profile name>/full/` (stage A) or
`results/<profile name>/stage-b/full/`, `.../stage-c/full/` and `.../stage-d/full/`. An accepted quick run
of the sample goes to `results/sample/quick/` (or `results/sample/stage-b/quick/`,
`.../stage-c/quick/` and `.../stage-d/quick/`), which git ignores; a quick run of
another profile stays in its private folder.

## The VM and its route out

The VM is Ubuntu 26.04 arm64 (4 CPUs, 8 GiB; stage B's has 12 GiB, see [Stage B's
sizes](#stage-bs-sizes)). The database and the application live
on a separate btrfs disk.

Lima reaches the VM's ssh over AF_VSOCK (systemd's `sshd-vsock.socket`), not over
the network. The guest firewall (nftables table `mfguard`, `guest/net.sh`) therefore
needs no ssh rule and accepts no established flow. It drops every packet that would
leave the VM except loopback and DHCP; name lookups are dropped too. Inbound, it
accepts only loopback and DHCP replies. Docker's bridges (`docker0` and `br-*`, the
internal links of a VM that runs Docker, as stage B's VM does for [Neon](#neon)) are
accepted by name both ways. Forwarding drops by default and is
accepted only between those bridges, so neither a container nor any other link (`eth0`,
`lima0`) has a route out; a VM without Docker forwards nothing. `net.sh rules` prints the rule
set, and an offline test (`GuardLinks` in `tests/test_stage_b.py`) fails a rule set
whose forward chain is missing, accepts by default, or accepts a link outside that
list. Closing the route also stops everything that
ran while it was open: the window's units and every process of the application's
user. It also flushes the connection tracking table.

The firewall is loaded at boot as well. Lima's host agent, though, switches to vsock
only after the guest's ssh has answered over Lima's user-mode network, and gives up on
the VM after ten minutes otherwise. So a boot provision in `lima.yaml` adds two rules
on every boot: port 22 accepted from that network, and the answers of those
connections. `run.sh` writes that provision into the VM's configuration before each
start, and closes the route, which reloads the firewall without the two rules, before
the dump enters the VM; `net.sh check` then requires the firewall as the close wrote
it.

The route is open only in windows that `run.sh` opens and closes itself:

- setup, once per VM;
- the setup of stages C and D (`setup-cd`), on their VM, whenever `setup-cd.sh` or
  slice 3's tools changed;
- installing the application's dependencies: in every full run, and in a quick run
  when the source, the install command or the Node version changed, the last install
  did not complete, or the install changed since its window closed;
- the build too, when the profile marks it `network: true`.

Each window records the addresses and names contacted (private) and their count
(`route-windows.txt`).

The route cannot be opened while anything of a subject application is in the VM, its
installs apart. `net.sh open` runs `guest/appdata.py` first, which prints counts only
and refuses on any entry in the databases (`/data/pg`), the profiles (`/data/profile`),
the dumps (`/data/dumps`), Neon's storage (`/data/neon`), the outputs and notes
(`/data/out`, `/data/private`), the run-time homes (`/data/run`), the runs' folders
(`/var/lib/mf/run`) or CRIU's images (`/dev/shm/mfb-criu`); outside those, on any entry
in `/tmp` or `/var/tmp` that the application's user or `postgres` owns, any entry in
`/dev/shm` that is a database's shared memory segment (`PostgreSQL.*`, left by a
database killed while it ran) or holds anything those users own, and any core dump
(`/var/crash`, `/var/lib/systemd/coredump`); on any container, running or stopped, or a
container list that cannot be read; and on any database, application, microVM or forwarder process, stage B
namespace or active stage unit. An install (`/data/app/NAME`) may stay, holding only the
install's own entries (its installed and built trees, the package manager's home and
its records), and only exactly as its window left it: once the install window has
closed, `run.sh` records the install's manifest (each entry's path, type, size, mode and
content hash) in `/var/lib/mf/install-manifests`, outside the install. An install with
an entry added, removed or changed since, or without a manifest, refuses the open, and
is not current, so the next run installs it again. In an allowed folder no symbolic
link may lead out of it and no file may have a hard link elsewhere. The install
window's own open (`net.sh open install NAME`) also allows that profile's folder
holding exactly `profile.json` and the source (`source/` or `source.tar.gz`): `run.sh`
copies only those before the window, and the rest of the profile once the route is
closed and `net.sh check` has passed. Every open names its run (`net.sh open run RUN
[install NAME]`), and only that run's own folder may be there, holding nothing but the
records of its earlier windows (`window-setup`, `window-setup-b`, `window-setup-neon`,
`window-setup-cd`, each exactly `destinations.txt` and `lookups.txt`, plain files); any other run's folder,
which a cleanup that failed can leave, refuses. Before anything else of each window,
and before every scrub, `run.sh` loads the guard: it reads `net.sh state` and closes a
route it finds open. `net.sh state` reads closed only with the guard's table loaded as
the last close left it (its hash the one in `/var/lib/mf/guard.sha256`), so a run cut
off in a window, a VM just made, which no guard has closed yet, and every VM booted
since its last close, whose guard has the boot provision's two rules, read open and
are closed. The order before a window is that load, `net.sh data`, the scrub, the load
again and `net.sh open`, so anything that fails after the first load leaves the guard
loaded.
The guard's rule set names `mfapp` and `postgres`, which `nft` refuses while either
user is missing, so `net.sh close` first makes whichever is missing: `mfapp` as
`setup.sh` does, and `postgres` as postgresql-common's postinst does (Ubuntu 26.04's
290ubuntu1: `adduser --system --quiet --home /var/lib/postgresql --no-create-home
--shell /bin/bash --group --gecos "PostgreSQL administrator" postgres`, which the
postinst skips when the user exists). A VM just made, and one whose setup stopped
between the two, is then closed like any other. The data disk Lima keeps when a VM is
deleted is used again by the next VM, which mounts it on `/data` only in its
setup, with the route open; so before every scrub, once the guard is loaded, `run.sh`
runs `net.sh data`, and `net.sh open` does the same before its checks: the disk
labelled `mfdata`, when there is one, is mounted on `/data` with the route closed, and
the scrub and `appdata.py` see what it holds. `net.sh data` itself refuses unless the
guard's table is loaded and its hash is the one `net.sh close` wrote to
`/var/lib/mf/guard.sha256` (the first close makes that folder, and a close that cannot
write the hash fails), so the disk is never mounted on an open route, whatever its
caller ran first. A close removes that hash first and writes it only once the guard is
loaded, the old connections are flushed and the nftables unit is set to start at boot,
so a close that fails at any step leaves
the state open and the next load closes again. `mf.py install` runs only inside a
window, which `net.sh window` reads open only with the guard's table removed and the
window's table loaded: a guard changed since its close, which `net.sh state` reads
open, is no window. A disk that cannot be found or mounted
stops the run before the scrub, with the guard loaded, as a state that cannot be read
or is neither closed nor open does, and as a close that fails does; that scrub
(`mf.py scrub RUN`) keeps the run's own folder and removes every other, and the
cleanup's scrub, which names no run, removes them all. The cleanup also loads the
guard and runs `net.sh data` before its scrub (a run stopped before its first scrub has
not mounted a kept disk); either failing is stated as an unfinished cleanup step
(exit 3), and the scrub runs anyway. A guard that cannot be loaded after the cleanup's
own close of the route has failed is that failure, stated once. Every scrub also removes
each install under `/data/app` that does not match its manifest, one without a manifest
included, and keeps one that matches; it touches nothing else there, and prints only
counts (`scrub installs: checked N, removed with no manifest N, removed as changed N,
kept N`). The window still refuses such an install, as a second line of defence. Every
scrub also removes what the application's user or `postgres` owns in `/tmp` and
`/var/tmp` (following no link; what other users own stays) and every `PostgreSQL.*`
segment in `/dev/shm`, and prints the counts (`scrub outside data: files removed N,
database memory segments removed N`). Every scrub also removes the stored core dumps
without opening them, and prints their count (`scrub core dumps: removed N`; see [Core
dumps](#core-dumps)); the window still refuses a core dump, as a second line of
defence. The cost is one reinstall per old install on each VM. A scrub that fails,
a refused open or a manifest that cannot be recorded stops the run with the route
closed.
`guest/setup-b.sh RUN` runs the same check before it makes the microVMs' root
filesystem.

`net.sh check` proves the route closed. It probes as root and as the application's
user: HTTPS and HTTP to public IPv4 addresses, UDP to a public resolver, IPv6, a
private address, TCP and UDP to the gateway, and a name lookup. Every probe must
fail, and the rule set must be the one the close wrote (by hash). A probe that could
not succeed even without the rule set, because the VM has no route for it (no IPv6
route, no gateway), is reported as `no route in this machine`, apart from `blocked`,
and counted apart in the check (`probes_without_route`). Where Docker runs with stage
B's compute image (`built-compute`), the check also probes from a container on the
default and on a user-defined bridge, and from a namespace set up as stage B's Neon source is: a TCP
connection out and a name lookup, each of which must fail. A container's connection is
bounded inside it (10 s), since its dropped packets get no answer; an image without
`timeout` makes that probe read as reached. Controls must answer too (`control NAME:
answered`): on each bridge, the VM reaching a container's published port; a
container reaching another; and that namespace reaching the port through its
forwarder. So a probe that fails because no container ran on its network is not taken
for blocked. Once the Neon setup is done (its marker `/var/lib/mf/setup-b-neon-KEY`
exists), these probes are required: without Docker running or without the image, the
check prints `docker probes: not run, though the Neon setup is done` and fails. Before
that setup, it prints `docker probes: none, no Neon setup`. `run.sh` runs the check
before it copies the dump in (`net-before-dump.txt`). The stage runs it again at its
start and its end (`net-start.txt`, `net-end.txt`; checks `route_closed_start` and
`route_closed_end`).

Per-user counters on the firewall count what was sent toward the outside. The stage
reads them after the start check and again before the end check's probes. It reports:
the application's packets dropped by the firewall and their number of distinct
destinations; the lookups the application made to the VM's local resolver (answered
there, or failing there, never sent on); the database's dropped packets; and the
dropped packets of everything else in the VM, the browser and the resolver included;
and the packets forwarded through the VM toward the outside and dropped (stage B's
containers send this way). Nothing is meant to be forwarded out, so that count is
expected to be 0 whatever the profile states, and any other count fails the run
(`forwarded_none`). The application's and the database's counts hold neither check's probes. The count
for everything else can hold the resolver's late retries of the start check's
lookups. A counter that cannot be read fails the run (`run_completed`), with the
outputs still written; it is never taken for zero. The counts go to `samples.jsonl`
and `summary.md`; the destinations go to the private notes. A profile may state the
counts it expects (`outbound_expected`: `packets` and `lookups`, each a count); the
sample states 0 packets and 0 lookups, which shows that none of the harness's own
traffic is in the application's two counts (`outbound_as_expected`). For a real
profile the figures are a result, and a count above zero is a finding.

## Ubuntu's own upgrades

Ubuntu's daily timers (`apt-daily.timer`, `apt-daily-upgrade.timer`) and
`unattended-upgrades.service` would download and install packages while a run measures,
and an upgrade of PostgreSQL restarts it. They are kept out in two places:

- the boot provision in `lima.yaml` masks the three units on every boot and stops the
  two timers;
- before anything else of a run happens in the VM (right after the harness is copied
  in, before any setup), `run.sh` runs `guest/aptquiet.py quiet`. It masks the three
  units and stops the timers, then waits, killing nothing, up to 30 minutes for an
  upgrade that is running to end. If a package change was cut off (`dpkg --audit` names
  a package, or dpkg's journal of updates holds a file), it finishes it with
  `dpkg --configure -a`, keeping changed configuration files, with every service start
  denied by `policy-rc.d`. It then requires the three units masked, no upgrade running
  and the audit empty. Otherwise the run stops, naming the reason: `not_masked`,
  `apt_busy` or `dpkg_unfinished`. An upgrade is a process whose program or first
  argument is `apt`, `apt-get`, `dpkg`, `unattended-upgrade` or `apt.systemd.daily`, or
  `apt-daily.service` or `apt-daily-upgrade.service` not inactive. The helper that waits
  for the shutdown (`unattended-upgrade-shutdown`) runs all the time and is not counted.

`guest/aptquiet.py guard` reads the guest's state: its boot ID, the sha256 of dpkg's
status file, the upgrades running, and each PostgreSQL postmaster (a `postgres`
process whose parent is not one) by process ID and start time. `run.sh` reads it right
before the stage unit starts and right after it ends, and keeps both outputs in the
run's private folder (`guard-start.txt`, `guard-end.txt`). An upgrade running at the
start stops the run (`apt_running_at_start`). From the two outputs `guard_reasons` in
`lib.sh` rejects the run, quick or full: `guest_rebooted` (another boot ID),
`packages_changed` (dpkg's status changed), `postgres_restarted` (a postmaster of the
start is gone at the end) and `guard_unreadable` (an output, a boot ID or a hash not
read). `host.txt` states the result in one line. No postmaster is expected at the
start: `guest/setup.sh` leaves the system's PostgreSQL service disabled with no
cluster, and each stage starts and stops its databases itself. An upgrade that
restarted one of those would change dpkg's status, which `packages_changed` catches.

Beside that guard, every stage takes the shared helper's snapshot
(`../lib/guest-quiet.sh`, described in [`../lib/README.md`](../lib/README.md)) right
after the guard's first read, and compares it right after the stage ends: dpkg's
status, apt's, dpkg's and unattended-upgrades' logs, apt's periodic stamps and the runs
of `apt-daily.service` and `apt-daily-upgrade.service`. A guest that is not quiet at the
start (a unit not masked, a package job running) runs no stage. A state that changed or
could not be read rejects the run, quick or full, as `guest_package_state_changed`.
`host.txt` says whether the guest's packages changed, in words of the vocabulary; the
helper's record line with its reasons is `guest-quiet.txt` in the run's private folder.

Stage B's microVMs need neither: their root filesystem is a copy of the VM's, but
their first process is `/sbin/mf-fc-boot`, which runs `fc-init.sh` from the
configuration drive (see [Firecracker](#firecracker)), not systemd, so no timer or
service of the copy ever starts in them.

`tests/test_aptquiet.py` runs `aptquiet.py` on a scratch folder with stand-ins for
`systemctl` and `dpkg`: the masks and the timers' stop on a quiet machine, an upgrade
waited for and never stopped, one that outlasts the wait (`apt_busy`, dpkg left
alone), a cut-off package change finished with service starts denied, a
`policy-rc.d` already there kept, a change that stays unfinished
(`dpkg_unfinished`), a mask that does not hold (`not_masked`), which processes count
as an upgrade, and the guard's facts, postmasters and unreadable facts. The fault
tests below prove `run.sh`'s side.

## Core dumps

A core dump is a copy of a crashed process's memory, so one of the application, its
database or the browser holds the subject's data. Ubuntu 26.04 has apport, which writes
reports and cores to `/var/crash`, and no systemd-coredump. The guest keeps none and
records each crash the kernel dumps, by program name only. That is not every crash: a
process that is not dumpable (a setuid program, or one that turned dumping off), a
fatal signal the process handles itself, and a crash inside one of stage B's microVMs
(its own kernel, where `fc-init.sh` allows no core) leave no line. The counts cover
every process in the VM, not only the subject's, since a program's name does not say
whose data its memory held: a system daemon's crash (a watchdog's abort, say) rejects
the run too, and any crash during the probe below fails it as `probe_not_logged_once`.

- the scrub (`remove_core_dumps` in `guest/mf.py`) removes every entry in `/var/crash`,
  `/var/lib/systemd/coredump` and `/var/lib/apport/coredump` without opening it. It
  runs under the closed route, after `net.sh data` has mounted the data disk, before
  every window and the stage and in the cleanup, as the scrub's last step. For each
  entry it prints `core dump removed: program P, modified TIME` (the program from the
  file's name: apport's `_usr_bin_sleep.0.crash` is `sleep`, systemd-coredump's
  `core.node.…` is `node`, any other name `unnamed`; TIME is its mtime in UTC), then
  `scrub core dumps: removed N`. `run.sh` keeps the per-file lines in `core-dumps.txt`
  in the run's private folder and shows only the count. An entry gone before its
  removal is skipped. An entry that cannot be removed, or a store that is not empty
  afterwards, fails the scrub once every other entry and every other step of the scrub
  has run, so that the subject's data still goes; any failed step fails the scrub with
  the first step's error, and the failure stops the run with the route closed. Stage
  B's scrub (`stage_b.py scrub`) does the same with its own steps: a copy's tree that
  cannot be removed stops neither the others nor `mf.py`'s scrub, which runs after them;
- right after `aptquiet.py quiet`, before any window, `run.sh` runs `guest/corequiet.py
  quiet`. It masks, then stops, apport's five units (`apport.service`, `apport-autoreport.path`,
  `.service` and `.timer`, `apport-forward.socket`), because apport's start and stop
  rewrite the kernel's `core_pattern`. It then sets `core_pattern` to
  `|/usr/bin/python3 -I /opt/mf/corequiet.py handle %e`, now and for later boots
  (`/etc/sysctl.d/60-mf-core.conf`). The kernel runs that handler for every crash with
  the core on its standard input; the handler reads none of it and writes one journal
  line, `core dump of program NAME`. A core size limit of 0 does not stop a pipe
  handler, so the stage's own limit (`mf.py` and `stage_b.py` set it to 0 for
  themselves and their children, `fc-init.sh` in a microVM) changes nothing here.
  `quiet` then requires the five units masked, the pattern read back, and a probe:
  `sleep 300`, started with a core size limit of 0 in a folder of its own, is sent
  SIGSEGV, and the journal must log exactly one crash, naming `sleep`, while no store
  and not that folder gains an entry. Its line of counts is `core-quiet.txt` in the
  private folder and `host.txt` states the probe's; a reason (`apport_not_masked`,
  `pattern_not_handler`, `journal_unreadable`, `probe_not_logged_once`,
  `probe_stored`) stops the run, naming it, before any window. The probe runs before
  any count below starts, so none counts it. Crashes between the boot and this point
  can still land in `/var/crash`; the scrub removes them;
- right after the probe, `run.sh` takes the run's cursor (`corequiet.py cursor`); one
  that cannot be read stops the run before any window;
- each window's open takes the journal's cursor, and its close counts the handler's
  lines since (`corequiet.py since`, `cores-window-LABEL.txt` in the private folder).
  A crash in the window stops the run, naming only the program through the vocabulary's
  filter (`a core dump during the install window: program node`; a name outside the
  vocabulary is `[line withheld]`), and so does a journal that cannot be read. The Neon
  setup's window is the exception: as stage B tolerates a failed Neon setup, a crash
  there is stated and counted and the run goes on;
- at the stage's start, right before its cursor, `corequiet.py check` reads the pattern
  back and requires systemd-coredump not installed: `setup.sh` and `setup-b.sh` install
  packages with their recommends, and an install of systemd-coredump sets the pattern
  to its own, so that a stage crash would be stored and not counted. A pattern changed
  or that package installed (`pattern_not_handler`, `coredump_installed`,
  `coredump_state_unreadable`) stops the run before the stage; its output is
  `core-check-start.txt` in the private folder;
- the stage takes the cursor right before its unit starts and counts after it ends.
  A crash rejects the run (`core_dump_during_stage`), and the terminal names the
  programs through the filter; a journal that cannot be read, or that no longer holds
  the cursor's entry, rejects it as `core_journal_unreadable`. `host.txt` states the
  count, or `unreadable`. Then `corequiet.py check` runs again (`core-check-end.txt`);
  a failure rejects the run (`core_handler_not_kept`), and `host.txt` states `kept` or
  `not kept`;
- after the stage's files are fetched, the crashes since the run's cursor, less the
  stage's and those the Neon window tolerated, are the run's crashes outside its windows
  and the stage: between two windows (a dump copied in, a scrub) or a crash whose
  handler line was logged only after its window's or the stage's count. More than 0
  rejects the run (`core_dump_during_run`), a journal that cannot be read rejects it as
  `core_journal_unreadable`, and `host.txt` states the count, or `unreadable`. The
  cleanup's scrub runs after this count, and nothing counts it.

`appdata.py`'s refusal of a window while any of the three stores holds anything stays
as the backstop.

`tests/test_corequiet.py` runs `corequiet.py` on a scratch folder with stand-ins for
`systemctl`, `journalctl` and `dpkg-query`: the order of the mask, the stop and the
pattern; the handler, which reads no byte of the core, logs with no standard output or
error open, and names the program cleaned and cut; the probe, its process run with no
core size and ended by SIGSEGV, logged once and stored nowhere, a dump left before the
run no probe failure, and each reason; a journal that cannot be read; the crashes since
a cursor, the cursor's own entry not counted, a cursor the journal no longer holds
failing, and one with a character no cursor has refused; `check` passing on the
handler's pattern with no systemd-coredump, and failing on a changed pattern, the
package installed or part installed, or its state unreadable, changing nothing. Its
static guards fail `run.sh` without `quiet`, with it only in a comment or a string,
after the first window, in a function called late, or with its failure ignored;
`corequiet.py` with the stop or the mask after the pattern, or any step of `quiet`
removed; and `mf.py`'s scrub without the removal, or with it before another step. Each
guard is proved to catch its mutant. `CoreDumpScrub` in `tests/test_stage.py` tests the
removal: every store emptied unread, each entry named by its program and time and by no
other part of its name, a link removed with its target kept, an entry gone before its
removal skipped, a stuck entry failing the scrub only after the others are removed, a
store not emptied failing it, and the window's check refusing every store the scrub
empties; `ScrubSteps` that a failed step, a core dump among them, fails the scrub with
the first error only after every later step, the subject's data included, has run. The
full runs (`tests/fullrun.sh`) prove `run.sh`'s side: the checks at the stage's start
and end, a crash in a window, in the Neon window, in the stage and between them, and a
journal unreadable at each count.

## Method

Stage A runs in the VM as a systemd unit (`mf-stage-a-<run id>`), detached from the
ssh session, so a dropped connection does not stop it. `run.sh` refuses to start one
while another runs: it lists the stage units before anything in the VM is touched and
again at the stage's start, and a list it cannot read refuses the run too. It reads
the exit status from a file that carries the run's id.
Every timed section starts after `btrfs subvolume sync` and `sync`; cold sections
also drop the page cache.

1. **Install and build.** Installing runs in a route window into a read-only
   subvolume. A full run always makes its own install and build, so its build time is
   measured in the run (`build_measured_in_run`); the install's record carries the run
   id and commit. Before its window opens, `mf.py uninstall` removes the earlier
   install: its records and window file, its trees, its home and its manifest. The
   install makes a fresh home for the application user (`/data/app/NAME/home`), which
   holds the package manager's cache, so that no install starts from what an earlier
   one fetched; the harness's own tools are under `/opt`, outside it. That home is used
   in the install window only (the install, and a network build). Every build and
   server run after it, a microVM's included, has the run-time home
   `/data/run/NAME/home`, which the stage makes and every scrub removes. Every command
   of the application, the install window's included, has the temporary folder
   `/data/run/NAME/tmp` (`TMPDIR`), which the install window and the stage make and
   every scrub removes with the homes, so that a temporary file holding the
   application's data is not left in `/tmp`. The browser of step 10 runs as root and
   has a temporary folder of its own, `/data/run/NAME/browser-tmp`, root's, made at the
   start of its step and removed by the same scrub. Each folder is mode 0700 and
   belongs to the user its processes run as. Chromium cannot make its shared memory
   in a folder of another user, and its page then crashes. Within a stage
   a build can find what an earlier build or server run of that stage left there, and
   nothing the application writes while it runs lands in the install, whose manifest
   (see [The VM and its route out](#the-vm-and-its-route-out)) would no longer match. The record
   (`install.json`) is written last, under a temporary name and then renamed, once the
   install and a network build are complete: an install that fails or is cut off
   leaves no record, and the next run installs again. A quick run reuses a current
   install, and its `summary.md` then says the build was reused and not measured.
   Whether an install is current is answered by `mf.py install-needed`, with exit 10
   (needed) or 11 (current); any other exit stops the run with that exit on the
   terminal. The build runs with the route closed, 5 times in
   a full run, each in a fresh snapshot of the installed tree with the page cache
   dropped; the last build becomes the read-only "golden" build. A profile whose
   build needs the network (`build.network: true`) builds once, in the install
   window. Its build figure is then a single sample, and `summary.md` says so. The
   real application's build is one: with the route closed it fails, because its
   framework fetches font files during the build. Its build therefore runs with the
   route open, and the install window's destination count in `route-windows.txt`
   covers the build too. A quick run that reuses an earlier run's install lists that
   window's count as `install, earlier run`.
2. **Restore**, 5 times in a full run. Each time: a new cluster in a fresh subvolume,
   the page cache dropped, then a timed `pg_restore --no-owner --no-acl --role=app`.
   Each restore must exit 0 with no line mentioning an error. The restored database
   must also hold, type by type, as many objects as the dump's table of contents
   (`pg_restore -l`) lists. Those types are tables, views, sequences, indexes,
   constraints, foreign keys, triggers and functions, counted the
   way pg_dump writes them: nothing an extension brings, and an index that backs a
   constraint belongs to the constraint. `summary.md` gives the counts by type, all
   indexes and all constraints, and the number of extensions. A hash of the
   extensions' names goes to the private notes and into the comparison between
   restores (step 3), not into the results.
3. **Schema check and prepare**, after each restore. The profile's schema check runs
   on the database as restored. Its `result key=count` lines (`files`, `recorded`,
   `matching`, `differing`, `unrecorded`, `recorded_without_file`, `out_of_order`,
   the last being the unrecorded files that sort before the last recorded name)
   must equal the counts the profile states for that point, and a key outside that
   set fails the run (`hook_keys_known`). Then the profile's prepare hook runs,
   timed. It must exit 0, or the run stops, so nothing is measured on a half-prepared
   database. Its statement figure is the number of top-level statements executed in
   the application's database while it ran (`pg_stat_statements`, `track = top`),
   its own bookkeeping included. The schema check then runs again and must equal the
   profile's counts after prepare, with nothing unrecorded, and the hook must report
   as many files applied as were unrecorded before (`prepare_applied_all`). Each
   prepared database is fingerprinted per table in two forms: row count and the sum
   of a 60-bit hash of every row over every column, and the same with the columns of
   date and time types left out (date, time and timestamp, with or without time
   zone, directly or through a domain). The prepared copies are compared with the
   first one and reported as counts of tables: identical over every column, and
   identical with those columns left out, each of the total. The check
   (`end_states_identical`) passes when the object counts by type and the extensions
   are the same in every copy, every table is identical with those columns left out,
   and the number of tables that differ over every column equals the profile's
   `prepared_tables_differing_all_columns`. A prepare hook that records the time it
   applied a file makes that number 1 (the sample's does too). The last restore
   becomes the reference state.
4. **Reference state.** The visitor account is seeded directly into the last
   prepared copy (`visitor.seed_sql`), never through the application's sign-up. The
   copy is analysed, fingerprinted and made the read-only "golden" database.
5. **Control: the database as restored.** The first restore, before prepare, is
   kept. The visitor is seeded into it, the server started on it, and the session run
   once. Every step's status and item count are recorded next to what the profile
   expects; a status of 0 means the step was not requested, because an earlier step
   did not yield the value its path needs. This shows what the application does on
   the dump as it was taken. It is recorded, not checked.
6. **Timed runs**, 5 in a full run. Each starts the server from writable snapshots of
   the golden database and build, with the page cache dropped, and runs the session
   twice: cold (the first requests the server sees) and warm. The harness does
   nothing between the steps of a timed session. Each step is one HTTP/1.1 exchange on
   a new connection, timed on a monotonic clock, with its response size and item
   count. The step must answer with its status and exactly the item count the profile
   states (`session_steps`). The figures for the start of the server:
   - *ready*: from spawning the server to the first 200 on `ready_path`, polled every
     20 ms;
   - *workspace complete*: from spawning the server to the end of the response of the
     step marked `workspace`, in the cold session. It includes the wait for ready,
     the login request and any steps before the workspace step, and the client's own
     time between those requests, which is reported on its own line;
   - *workspace warm*: the same step in the warm session.

   After the two sessions, cold then warm, the run records the summed RSS and PSS of
   the application user's processes, and the database connections the application
   holds. After 120 s idle it records the connections again.
7. **Statement counts** come from a separate, untimed run per repetition, from the
   same golden state, with the same two sessions. Between steps the harness resets
   `pg_stat_statements` and, 300 ms after each response, reads the number of
   statements the application's role executed.
8. **Sameness**, 20 pairs in a full run. Each pair is two server runs from the
   golden state with one HTTP session each and no control. Each step's two responses
   are compared by structure (`guest/diffclass.py`): status; headers by name, with a
   fixed list of headers expected to vary (`VARYING_HEADERS`); and the body bytes.
   Differences are reported as counts. A cause is named only for a listed header, by
   its name, or for a body part the profile declares as varying (`varying`: a JSON
   path or a regex). Every other differing body segment is counted as unexplained.
   Only the number of declarations per step is committed.
9. **Database state, every run.** After every run of the server (timed, counting,
   pair and browser runs), two checks apply. `pg_stat_user_tables` must show writes
   only to the tables the profile lists as written by logging in
   (`writes_login_only`). The end state must equal the reference state outside
   those tables (`state_matches_golden`). Table names are matched schema-qualified;
   an unqualified name in the profile means the `public` schema.
10. **Browser form**, 5 times in a full run. The same session runs in Playwright's
    bundled Chromium. It logs in through the form by label and button name, opens
    page steps as navigations and fetches data steps with the browser's cookies.
    Every step must answer as expected (`browser_steps`), and no step may end on
    another page than it asked for (`browser_not_redirected`). The browser runs as
    root, so the guard counts what it sends apart from the application. Its
    temporary folder is `/data/run/NAME/browser-tmp` (step 1). A session that fails
    writes one `diagnostic` line to the run's private notes. That line holds counts and
    fixed words only: where the session stopped, the login page's status, whether
    the page crashed, its page errors, console errors and failed requests, the
    browser's failures to make its shared memory, Chromium's version, the number of
    font files, the free space in `/dev/shm`, and, for a page that did not crash,
    its labels and fields as counts. It holds no page text and no browser log line.

A quick run makes two of everything a full run repeats: builds, restores, timed
runs, statement-count runs, pairs and browser runs. So no loop's second round, and
no comparison between restores, runs for the first time in a full run.

## Stages C and D: what they share

Both stages are `guest/stage_cd.py`, run as a unit `mf-stage-c-<run id>` or
`mf-stage-d-<run id>` on `mf-real-app-cd`, with `run.sh`'s path, cleanup, leak check,
vocabulary check and acceptance unchanged. Each makes the reference state as stage A
does (method, steps 1 to 4: build, restore, schema check and prepare, golden), then
runs its own phases instead of stage A's steps 5 to 10. Stage A's write check and
state check (`writes_login_only`, `state_matches_golden`) apply after each of their
server runs that has a database.

**Other slices' tools.** `run.sh` copies slice 3's sources and `vm/bench.py`
(`measurements/record-replay`) and slice 4's harness
(`measurements/browser-determinism/harness`) into `/opt/mf-cd` in the VM at every
run. The harness is read from its folder; only when the folder is missing is it read
from slice 4's commit (`SLICE4_COMMIT` in `run.sh`). Those tools count as the
slice's files for stages C and D: a full run refuses uncommitted changes to them, and
a change during the run rejects it, so a full run measures the tools of its commit
(stage A does not copy them and does not count them). `guest/setup-cd.sh`, run in
a route window, builds slice 3's boundary (Go) and its clock and random preload
library (C), and installs the Playwright version slice 4 measured with (1.65.1) and
its Chromium builds. Its marker names a hash of `setup-cd.sh` and slice 3's tools, so
a change to either runs it again. The stage checks that every tool is there
(`tools_present`). Stage C uses no browser, and the `playwright` line of its
`versions.txt` reads stage A's tools folder (`/opt/mf-tools`, 1.61.1). Only stage D
reads the folder `setup-cd.sh` fills (`PLAYWRIGHT_DIR`, `guest/stage_cd.py:890`).

**Fresh copies.** Every server run starts from a fresh copy of the reference state:
the database and the application's directory as the golden snapshots hold them
(stage A's restore path). The method is `FRESH_COPY_METHODS[FRESH_COPY]` in
`stage_cd.py`; stage B's ways of making a copy plug in there. `summary.md` gives the
copy's time.

**Private data.** Every recording, response, HAR file, screenshot and page, every
server log and the database's log (a constraint error's detail holds a row's values) go
to the run's bulk folder in the VM (`/data/private/<profile>/<run id>.bulk`). The
browser's temporary files (`TMPDIR`) go to `/data/private/.tmp`: a path with the
profile's name and the run id in it can be too long for the socket Chromium makes
there, and Chromium then aborts at launch. `run.sh` fetches neither, and the scrub
removes both with the rest of the subject's data. Stage D's config for
`stage_d.cjs` (`/var/lib/mf/secrets/stage-d.json`, which holds the login) is removed on
every exit of the stage, a TERM, INT or HUP included; the scrub removes it and the
generated credentials file too, keeping the VM's secrets. `net.sh open` refuses to
open the route while `/data/private` holds anything or either file exists, and a scrub
that fails before a setup stops the run (exit 3) with the route closed. The outputs
hold counts, sizes, times, hashes, step and page letters, and mode names. For stages
C and D a profile's `notes_dir` must be outside this repository; `run.sh` refuses it
otherwise, before it makes any folder.

## Stage C: record and replay

Recordings, 2 in a quick run and 10 in a full one. Each runs the profile's HTTP
session (the login and the steps) three times, in an order that rotates by
recording, each from a fresh copy:

- **direct**: no boundary;
- **record**: slice 3's boundary in record mode in front of the database (5433 to
  PostgreSQL) and the downstream port; the session's requests and responses are
  recorded at the session's client;
- **record with control**: the same, with slice 3's preload library recording the
  application's clock reads and random bytes.

**Departure from slice 3.** Slice 3 records the HTTP side with the boundary's inbound
proxy (8080 to the application on 8081). That proxy follows redirects and rewrites the
requests it passes on (it adds a request header of its own, and sets `Content-Type` and
`Content-Length` on responses), so the application would answer requests the session
did not send. Stage C therefore sends every request, in every arm, straight to the
application on 8081, and records them at the client. Recorded and replayed requests
are the same bytes: two runs of the session against the same address send the same
bytes (tested). The inbound proxy's own cost is slice 3's figure, not stage C's.

A recording is whole (`recording_complete`) when the boundary wrote it on its TERM,
the ready path answered 200, the session sent its requests and none went through the
inbound proxy, and the application's database traffic went through the boundary;
with the control also when the library counted clock or random reads and wrote its
log. A recording arm must also get what the direct arm of the same round got
(`recording_passed_on`): the same steps, each with the same status and the same names
of cookies set; a recording that fails it is not replayed. The control must run in
one process (`control_one_process`): each process that loads the library starts its
log again, so a second one makes the recording or the replay wrong. The stage counts
the processes that open the library (fanotify) while the server runs; the start
command must therefore `exec` the server, and a command that runs it as a child, such
as `npm start`, fails the check. **What recording costs** is each step's median
latency in the three arms, and the difference.

Each recording made with the control is then replayed in six arms, each from a fresh
start of the server:

| arm | database | clock and random |
|---|---|---|
| fresh | a fresh copy, behind the boundary's replay | real |
| fresh with control | the same | answered from the recording |
| canary clock | the same | the clock real, random from the recording |
| canary random | the same | random real, the clock from the recording |
| no database | none: `guest/pg_standin.py` answers from the recording alone | real |
| no database with control | the same | answered from the recording |

Every response is compared with the recorded one by stage A's comparison
(`guest/diffclass.py`; method, step 8), with the proxies' own headers (`Connection`,
`Content-Length` and the like) left out. A step a replay did not reach, or reached
out of place, is never counted as a difference, and two arms are compared only over
the recordings both served in full. A replay with the control must serve every step
of the session, each in its place (`replay_served`): one that does not fails. A
replay with no control (fresh, no database) that does not is a result: `summary.md`
gives, per recording, the steps each of them served ("served 3 of 5 steps"), and the
run is not failed for it; an application that will not start with no database shows
there. It also gives, per arm and per step, the responses
identical and the difference units by source (status, listed headers by name, other
headers, declared parts, unexplained body segments), and, for the arms with a
database, the database messages that differ from the recording, by count. Their
types go to the private notes. The arms with the control show how many differences
remain once the clock and random numbers are controlled.

The canaries test the control. The clock canary must differ from the recording in
more units than the same recording's replay with full control
(`clock_canary_noticed`), both replays having served every step: that shows the
comparison sees what the clock control removes. The random canary has no such check; `summary.md` states its effect on a line
of its own (with how many units differ with and without it), and states no effect as
"no visible effect". A random control with no visible effect is not shown to work: the
application may read randomness the library does not see, or its responses may not
show it.

**Clock alignment with full control.** The library (slice 3's preload) answers clock
reads in the one order the process made them when recorded, whichever thread or part
of the application reads, and it cannot tell one caller from another. Node's own HTTP
module puts a `Date` header on every response as it writes the response's head
(`node:_http_outgoing`), from a value cached in `node:internal/http` that a timer
clears once a second. That timer runs on real time, also in a
replay, so the number of times the cache is refilled during a session depends on where
the real second boundaries fall, not on the recording. A replay can therefore make one
or two clock reads more than its recording (past the end, answered with the time zero)
or fewer (recorded reads left unused). From the first read out of line on, every later
clock read gets the answer recorded for another read. With the real profile, that made
the framework (the `next` package) take another path and read the clock less often in
the later steps. Every clock read of the real profile's sessions is made on the main
thread while a step is served; none comes between steps, after the last one or at
shutdown, so the recordings are whole and recording until the application is quiet
would change nothing.
Whether a shifted answer mattered is judged by what judges every replay: the
comparison of each response with the recorded one, `replay_served`, and, with a
database, `state_matches_golden`. `summary.md` gives, per arm with full control, the
replays out of line (any read past the end or any recorded read left unused) of all
the replays, with the reads past the end and the recorded reads left unused, summed;
the share out of line is the headline. A replay with more than two clock reads past
the end fails `replay_controlled`; a random byte past the end always fails it (the
random reads did not vary). The proper fix is in the library, not in this stage: it
could hold the last recorded time past the end instead of answering the time zero,
though it would still not know which caller a read belongs to.

A canary is not a controlled replay. Leaving one source real can change the
application's path and with it how many reads of the other source it makes, so a
canary may read the source it still controls past the recording's end. The library
answers such a read as it does in every arm: the time zero for a clock read, zero
bytes for random bytes. A canary's reads past the end fail no check and pass none;
`summary.md` counts them per canary and recording. No figure from a canary arm stands
for a controlled replay.

The stand-in listens where the database's proxy would, with PostgreSQL stopped. Each
connection of the application follows one unused recorded connection, one whose first
message is the same bytes if there is one. After each message of the application the
stand-in sends the recorded answers up to the next recorded message of the
application, whatever it sent; nothing is computed. It counts the connections it
served, those left without a recorded one, and the application's messages as
recorded, differing, and past the recorded connection's end (which closes the
connection). The application's password exchange differs from the recorded one in
both arms with no database, with the control as without it: in the real profile's
final run, each connection of every such replay had one message as recorded and the
next one differing, so the recorded answer to the exchange is wrong. The replays with
no database therefore answered every step with another status than recorded; they
show the application's error path, not a working replay, and with full control they
make far fewer clock reads than their recording (the clock alignment table in
`summary.md`). It is not the controlled random source that makes the exchange
differ: with a database, as many of the application's messages differ in the replay
that leaves the random source real (`canary_random`) as in the one with full control.
Why it still differs under full control is not verified; one possibility is that the
crypto library mixes data the preload does not control, such as the process id or a
high-resolution time, into its generator. For a stand-in this means that replaying
the password exchange byte for byte does not work, even under full control: a
stand-in has to answer the authentication itself. These figures are results, not
failures.

Checks: `replay_served` (above, in every replay with the control); `control_one_process` (as above,
in every replay with the control); `replay_controlled` (the replay served every step,
and no read of a source the arm controls went to the real source, an open of the
random devices counting as a real read of the random source; in the two arms with full
control (`fresh_ctl`, `no_db_ctl`), the control also answered at least one read from
the recording, no random byte past its end and at most two clock reads past it; a canary is held only to no real read of the
source it still controls, so a clock canary that reads no random passes, and a random
canary may open the random devices); `canaries_live` (each canary's real source was
really read, in a replay that served every step); `clock_canary_noticed` (above); `replay_no_database` (the stand-in served a
connection and ended every thread, nothing listened on the database's port and no
PostgreSQL ran); `runs_complete` (every recording was replayed in every arm, so a recording that is
not whole fails it). The arms with no database start from a fresh copy of the
application's directory only.

## Stage D: the pages in the browser modes

The pages are the login page (A) and every step of the session that is not a JSON
request, named by the step's letter, with the path the live session reached it at.
One server run, from a fresh copy, serves the whole stage:

1. **Pages.** The HTTP session runs once (`session_steps` as in stage A). Each page is
   then opened live once by `guest/stage_d.cjs`, in page order: the login page as it
   is, and every other page from the login page. Only the first page with a target
   logs in: the profile's HTTP login is sent by the page's own `fetch`, and once its
   answer has been read whole (leaving earlier aborts the login request, which a
   recorded visit counts as failed) the browser navigates to the page. That login's
   cookies are kept in the bulk folder; every later visit of a page with a target, the
   rest of discovery, the visits and the runs of every mode, adds them to its own
   browser context and navigates from the login page to the page without logging in.
   An application may refuse more than a few logins of one account within a minute,
   and a stage makes far more visits than that. Each page must load with a title and
   text, its login must be answered as the profile states, and its visit must reach
   its target signed in (`pages_load_live`). Discovery also counts the password fields
   each page shows at the end of its visit.

   *Leaving the login page.* Every flow, the login and the later visits alike, in
   every command and mode, leaves the login page only once no request of its own frame
   tree has been in flight for 50 ms, polled every 10 ms in real time: leaving earlier
   aborts what the login page still loads, which a recorded visit counts as failed.
   In the modes whose page time is paused between the harness's calls (the Playwright
   clock's and virtual time's), the login page is first given 50 ms of its own time,
   as the real-time modes give it during the wait. A request still in flight after
   15 s is a time-out (exit 7, or a failed run in the runs). The limit is three times
   the ordered replay's stall window (slice 4's `ORDER_WAIT_MS`, 5 s): when the replay
   holds an answer of the login page, the replay's own stall, raised 5 s after the
   held answer is ready, comes first and is the run's cause whenever that answer is
   ready within 10 s of the wait's start. With the two at 5 s each, either could come
   first. The limit stays below slice 4's real-time bound for its own waits (20 s).

   *Reaching the target.* Each visit of a page with a target must reach it signed in,
   checked without the page's title (an application may give its login page the same
   one). Right after the navigation to the target, the page's URL path and query must
   be the target's. At the visit's end (before a run's screenshot, when a recorded
   visit's context closes, and at the end of discovery's visit) the URL must still be
   the target's, and a page whose target showed no password field at the end of
   discovery's visit must show none either (a login form at the target's own URL). The
   field count is compared only at a visit's end, the moment discovery took it, so a
   signed-in page that shows its login form for a moment while it checks its session
   passes. A page whose target showed a password field, and discovery's own visit, get
   the URL check only. `summary.md` says per page which check it got ("URL and password
   field", "URL only", or unknown when discovery did not count the fields), with the
   count discovery took. The check has a limit: a signed-out view that keeps the
   target's URL and shows no password field in the document passes it, such as a
   "please sign in" page with only a link, an error page served without a redirect, or
   a form inside a frame or a shadow root. A visit that does not reach its target, for
   example with an expired session cookie, fails as its own kind (exit 8, tryout cause
   12, `off_target` in the page samples and `failed_off_target` in the cell samples).
2. **Visits.** Each page is visited live 5 times in a quick run and 40 in a full one,
   pages interleaved, each recorded as a HAR file as slice 4's `record-har.js` does.
   Slice 4's `recordings.js` then sorts the visits by request order and chooses the
   recordings the replay modes answer from; every page needs one (`recordings_made`).
   Then each page is visited twice more the same way with the headless shell build;
   those visits are not chosen or replayed. A `recording_icons` sample per recording
   (`build` full, its number) and per shell visit (`build` shell, its number) counts
   the browser's own icon requests in it (Chromium's default `/favicon.ico` and each
   icon a recorded document declares): before the target's document
   (`before_target`: every one on a page without a target, -1 when the target's
   document is missing) and in all (`total`), and the page's own requests of another
   resource type at an icon's URL, an image of it, say (`other_type`). There is one
   sample per recording and per shell visit, all of them. A shell visit that fails
   counts -1.
   The recordings keep these requests, but the replay modes answer them apart
   (below, "The browser's own icon requests").
3. **Tryout.** Slice 4's `run.js tryout`, 2 tries per cell in a quick run and 3 in a
   full one, judged by its `cells.js`: a cell whose every try stalled in a mode with
   virtual time and the ordered replay (4v, 4, 5) is left out of the long runs; a
   cell that stalled in any other mode, mixed stalls and passes, or failed in another
   way stops the run. The tryout must end without stopping the run
   (`tryout_settled`). Whether it stops or not, a `tryout_group` sample per page and
   mode counts its cells, verdicts, stops, left-out cells and tries per kind, and a
   `tryout_failed` sample per cause of its failed tries (the first 200) counts the
   tries with it: the cause (the first line of the try's error, matched against the
   causes listed in `stage_d.cjs`; 0 for none), the Chromium error code in it, and
   for a request it names, the request's resource type and its part of the page's
   recording (0 before the target's document, 1 from it on, -1 not in the
   recording) and whether it is one of the browser's own icon requests of the
   recording (`icon`: 1 yes, 2 at an icon's URL but of another resource type, the
   page's own, 0 no, -1 no request named or no recording). For a
   request not in the recording, `match` says how it stands to the recorded requests
   with its method and path: 1 one exists and only the query differs, 2 one with the
   same URL exists (it was asked for more times than recorded; the ordered replay
   answers each recorded request once), 0 none. A body cannot make a request
   unrecorded, since the replay looks requests up by method and URL only. For a
   Playwright time-out, `wait` says which wait it was: 1 the page's first
   navigation, 2 the navigation to the target, 3 the screenshot, 4 another named
   call, 0 none named. For an error no cause names, `error` is its entry in the list
   of error kinds in `stage_d.cjs`, 0 for none. Each of the three is -1 for any
   other cause. All of these are numbers.
   A `tryout_group` sample also has the group's icon counts (below).
4. **Long runs.** Slice 4's `run.js long`, 2 runs per cell in a quick run and 100 in a
   full one, for every page, mode and recording the tryout kept. Every kept cell must
   have run, with every run (`runs_complete`). Each `cell` sample has the cell's icon
   counts (below).

**The browser's own icon requests.** The browser asks for the page's icon on its own schedule, not the page's, so its place
in a recorded order says nothing about when a replay's browser will ask for it. Left in
the order, the ordered replay holds every later answer until the icon is asked for, and
a page whose flow waits for its icon before navigating (as every flow does: it leaves
the login page only once nothing is in flight) deadlocks; a build that never asks for
the icon (the headless shell) stalls on it instead. So in every mode, build, page and
recording, `stage_d.cjs` answers each recorded icon request at once from the
recording, outside the order. An icon request is the browser's own icon fetch only:
a request at Chromium's default `/favicon.ico` or at an icon a recorded document
declares, of the resource type the icon fetch has (`other`, in the route, the request
events and the HAR alike, by a probe of the harness's builds). A page's own request at
the same URL, an `<img>` of its icon, say, is of another type and stays the page's:

- the ordered replay is given the recording without its icon entries, so the order
  holds only the page's own requests;
- on each page the harness makes, a route of `stage_d.cjs` registered after the
  harness's own (Playwright tries the last one first) answers a request with the
  method, URL and resource type of a recorded icon entry, once per entry, and passes
  every other request on to the harness's route unchanged: the ordered replay, or
  Playwright's HAR replay, which answers the page's own requests by its own rules;
- an icon answer that cannot be given fails the run as an answer of the replay does:
  with the ordered replay, as the replay's own failure (kind `fulfil`, tryout cause 3);
  with Playwright's HAR replay, as a failed request. In both the request is aborted, so
  it ends at once and does not hold the wait for quiet (below) to its limit;
- the wait for quiet before leaving the login page is unchanged, so it still waits on
  every request of the page, icons included.

A build that never asks for the icon has nothing held and nothing answered. Each run
logs how many icon requests were answered this way and how many of those answers could
not be given, and by resource type how many requests at an icon's URL it answered
(`matched`) and passed on (`passed`); a `tryout_group` sample per page and mode, and a
`cell` sample per long cell, count over its runs: `icon_runs` (runs logged),
`icon_answered` (icon requests answered), `icon_with` (runs with at least one),
`icon_max` (the most in one run) and `icon_fulfil_failed` (answers not given); -1 for a
value that is not a number. An `icon_type` sample per resource type, for each of those
groups and cells with a request at an icon's URL, holds the type's number in
`stage_d.cjs`'s list (from 1), whether it was answered (`matched` 1) or passed on (0),
and the number of requests. `summary.md` tables them under "Icon requests". Slice 4's
files are unchanged; `stage_d.cjs` wraps its `orderedReplay`, `runOne` and the pages
its modules make.

The modes are slice 4's (its README, "Modes"), with its harness unchanged; only its
pages are replaced by the session's. `summary.md` gives the pages, how each is checked for reaching its target (above), and
their visits by request-order class, the tryout's verdicts, and per page, mode and recording, for the
screenshot, the serialised page, the request order, the console and all four: the
runs identical to the first, the largest group of identical runs, and the number of
distinct outcomes. A failed run is an outcome of its own. It also counts the visits
and runs that did not reach their target, and tables the icon requests.

A command of `stage_d.cjs` that fails exits with the kind of its failure (listed at
the top of the file: a request failed during a recorded visit, a HAR entry with no
response event, an answered request missing from the HAR, the login answered with
another status, a time-out of Playwright's or of a login page that does not go quiet,
a visit that did not reach its target signed in),
and that exit code, in the check and the `node` sample,
is all the outputs say about it: its message may hold a path, so it stays in the
command's log in the bulk folder. When the recording fails, a `record_failed` sample
also names the visit it failed in: the page's letter, the visits of that page recorded
before it, the exit code and the number of the visit's failed requests. A
`record_failed_request` sample follows for each of them (the first 50): whether it went
to the application's host, its resource type and its Chromium error code as numbers
(the tables in `stage_d.cjs`; 0 for one not in them), the ms after the visit's context
was made, whether that context was already closing, and `leaving`: whether the
visit's flow had already started its own navigation from the login page to the
target. A failed request with `leaving` 0 was not cut off by our own navigation: it is
a real failure, of the application or of the run. Slice 4's `record-har.js` and
`run-one.js` make their browsers and contexts themselves and are left unchanged, so
`stage_d.cjs` watches every context through the launch function the harness's modules
share.

Every login the stage sends (its own HTTP login, and each one a page's `fetch` sends)
is logged with its time and status in the bulk folder. After each command a `login`
sample counts them so far: how many, the largest number sent within any 60 seconds,
how many were refused, and the first refusal's number, status and recorded visit. An
application may limit how often one account logs in; these counts show whether a
refusal came from such a limit.

## Deviation: the dump is older than the source

The development database records fewer of the source's migration files than the
source has. The real profile states the schema check's counts, and a full run's
`summary.md` shows them. Of the source's 93 files, the dump records 81 with the same
sha256, 1 with a different one, and not the other 11; it also records 3 names no file
in the source has. Each of the 11 sorts after every name the dump records ("out of
order 0").

On the database as restored, the application does not serve its data pages; the
control (method, step 5) records what each step answers there. The real profile's
prepare hook therefore applies the 11 unrecorded files, in file name order, each in
one transaction together with the record the application's migration runner writes.
It applies them to the copy inside the VM, and to nothing else; in particular it does
not apply the file whose sha256 differs. The resulting database is not what a fresh
database migrated from the source would be: the 11 files run on a database that also
holds the changes of the 3 recorded names no file has, and the file whose sha256
differs stays as the dump has it. Restore and prepare are
timed and reported apart, so "restore the dump" stays the plain `pg_restore` figure.

## Results

`results/<profile>/full/` (stage A), `results/<profile>/stage-b/full/`,
`results/<profile>/stage-c/full/` and `results/<profile>/stage-d/full/` each hold:

- `summary.md`, the tables;
- `samples.jsonl`, every sample;
- `checks.txt`;
- `versions.txt`, the software inside the VM and the application's framework
  version;
- `host.txt`: the host, the run's times, the commit, the uncommitted-file counts at
  start and end, a hash over this directory's tracked files except `results/` and
  this README, one over the profile's files, power at both ends, the host's 1, 5 and
  15 minute load averages at both ends (`sysctl vm.loadavg`, or `unreadable`), sleep entries, and
  the machine samples (this slice's machines by name, others as a count), whether the
  guest changed from the stage's start to its end ([Ubuntu's own
  upgrades](#ubuntus-own-upgrades)), the core dump probe's counts at the run's start,
  the core dumps the scrubs before the stage removed, the crashes during the stage and
  during the rest of the run outside its windows, and whether the core dump handler
  was kept from the stage's start to its end ([Core dumps](#core-dumps)); for stages
  C and D also the stage and hashes over slice 3's tools and slice 4's harness as
  copied into the VM; the guest-quiet helper's two SHA-256s ("shared helper for the
  guest packages", `../lib/guest-quiet.sh` and `../lib/guest-quiet.py`, counted in the
  uncommitted-file counts); for stage B also the census helper's SHA-256 and its
  report on the host's virtual machines;
- `net-*.txt` and `route-windows.txt`;
- `leak-check.txt`.

The hashes in them cover: the dump file's bytes (`samples.jsonl`), this directory's
tracked files except `results/` and this README, the profile's files, for stages
C and D the other slices' tools, the guest-quiet helper, and for stage B the census helper (`host.txt`). Nothing else is hashed into the results.

Every word in them must be in `vocabulary.txt`. `vocab-check.sh files` checks that
for every run. It reports counts only, and each offending place as file, line and
the word's length.

### Stage A, real profile

One full run, at commit a159f73, on 2026-11-30 from 13:27 to 14:09 host local time
(`results/real/full/host.txt`). The host was on mains power throughout, with no
sleep entries, and its 1, 5 and 15 minute load averages were 2.20, 2.15 and 2.18 at
the start and 2.08, 2.34 and 2.28 at the end. No other Lima machine ran during the
run (85 samples); Colima's and Docker Desktop's machines are outside that check, and
whether they ran was not recorded. The guest and its packages were unchanged from
the stage's start to its end. The core dump probe at the run's start logged 1 and
stored 0, the scrubs removed no core dump, and the journal recorded none during the
stage. All 233 checks pass. Figures are medians, with the minimum to maximum and the
number of repetitions; `results/real/full/summary.md` has every table.

| figure | value | n |
|---|---|---|
| build time (s), in the install window | 15.9 | 1 |
| `pg_restore` time (s) | 6.4 (6.2 to 6.5) | 5 |
| database size after restore (MB) | 1,202 | 5 |
| prepare time (s) | 0.2 | 5 |
| process start to first 200 on the ready path (ms) | 524 (517 to 531) | 5 |
| process start to the complete page, cold, logged in (ms) | 1,108 (1,091 to 1,153) | 5 |
| the same page again, warm (ms) | 28.4 (28.1 to 28.5) | 5 |
| resident memory after two sessions (MiB, RSS) | 254.8 (253.8 to 259.1) | 5 |
| database connections after 120 s idle | 0 | 5 |

Session steps, HTTP (n=5 each):

| step | cold ms | warm ms | items |
|---|---|---|---|
| A | 107.5 (105.7 to 109.7) | 49.9 (49.7 to 50.3) | none |
| B | 468.3 (465.6 to 519.6) | 28.4 (28.1 to 28.5) | 50 |
| C | 192.8 (191.9 to 194.3) | 10.1 (10.1 to 10.8) | 50 |
| D | 227.4 (226.5 to 231.1) | 5.5 (5.3 to 5.8) | 5 |
| E | 174.4 (173.8 to 179.2) | 6.2 (6.1 to 6.4) | 3 |
| F | 140.8 (139.2 to 143.3) | 4.1 (4.1 to 4.4) | 487 |

Across 20 pairs of HTTP sessions over the same state, steps B to F gave identical
bodies 20 of 20. Step A differs in its one declared part in every pair, with no
unexplained segments. Every run's end state matched the reference state in all 61
tables. The browser form of the session took 5 repetitions, and each one reached
every step with the expected items. On the database as restored, before prepare,
the control got the expected items only at step A.

The application and the database sent 0 packets toward the outside. Everything
else in the machine had 1041 packets dropped; the browser and the local resolver
are included in that count. The route was closed at the start and at the end. Each
time 14 probes were blocked, 2 found no route, and none got through. The install window reached 10
destinations.

### Stage C, real profile

One full run, at commit a159f73, on 2026-11-30 from 14:09 to 15:00 host local time
(`results/real/stage-c/full/host.txt`). The host was on mains power throughout, with
no sleep entries, and its 1, 5 and 15 minute load averages were 1.99, 2.32 and 2.27 at
the start and 1.99, 2.22 and 2.28 at the end. No other Lima machine ran during the
run (104 samples); Colima's and Docker Desktop's machines are outside that check, and
whether they ran was not recorded. The guest and its packages were unchanged from
the stage's start to its end. The core dump probe at the run's start logged 1 and
stored 0, the scrubs removed no core dump, and the journal recorded none during the
stage. All 445 checks pass. Figures are medians, with the minimum to maximum and the
number of samples; `results/real/stage-c/full/summary.md` has every table.

10 recordings were made, and each was replayed in all six arms (60 replays). Each run
of the server started from a fresh copy by restore: 24,324 ms (22,335 to 24,363,
n=70). A recording with the control holds 292 database messages from the application
(290 to 292) and 2,889 to it (2,886 to 2,890) over 8 connections, 180 clock reads (178
to 181) and 14 random source calls, in a control log of 5,365 bytes (5,307 to 5,384).

What recording costs, per step (n=10 each; the added time is the difference of the
medians):

| step | direct ms | added by recording ms | added by recording with control ms |
|---|---|---|---|
| A | 106.5 (105.8 to 108.8) | 5.2 | 5.4 |
| B | 460.6 (457.0 to 551.0) | 7.7 | 1.0 |
| C | 192.8 (191.5 to 210.3) | 3.3 | 4.1 |
| D | 229.5 (226.3 to 236.2) | 0.2 | -0.3 |
| E | 175.3 (173.5 to 182.8) | 2.3 | 2.2 |
| F | 141.4 (140.6 to 142.8) | 3.2 | 3.3 |

Replays, over the 10 recordings:

| arm | responses identical | difference units | database messages differing, sent / received |
|---|---|---|---|
| fresh | 0 of 60 | 80 | 536 / 644 |
| fresh with control | 50 of 60 | 20 | 460 / 620 |
| canary clock | 0 of 60 | 80 | 531 / 646 |
| canary random | 50 of 60 | 20 | 460 / 620 |
| no database | 0 of 60 | 560 (60 of them status) | no database |
| no database with control | 0 of 60 | 540 (60 of them status) | no database |

With full control and a database, steps B to F were identical in all 10 replays and
step A differed in every one; the arm's 20 difference units are 10 in listed headers
and 10 in declared parts, with no unexplained segments. Leaving the clock real adds 60
difference units (80 against 20); leaving the random source real has no visible effect
(20 units with it and without it). Of the replays with full control, none with a
database was out of line on the clock, and all 10 without one were, with 1486 recorded
clock reads left unused, summed;
see "Clock alignment with full control" under [Stage C](#stage-c-record-and-replay).
The stand-in served 60 connections in each arm with no database, with 60 of the
application's messages as recorded and 60 differing: the password exchange, so those
replays show the application's error path (the paragraph on the stand-in under
[Stage C](#stage-c-record-and-replay)). Every server run with a database ended in the
reference state in all 61 tables. The route was closed at the start and at the end:
each time 14 probes were blocked, 2 found no route, and none got through.

### Stage D, real profile

One full run, at commit a159f73, on 2026-11-30 from 15:00 to 17:20 host local time
(`results/real/stage-d/full/host.txt`). The host was on mains power throughout, with
no sleep entries, and its 1, 5 and 15 minute load averages were 1.99, 2.21 and 2.28 at
the start and 4.50, 5.13 and 5.33 at the end. No other Lima machine ran during the
run (279 samples); Colima's and Docker Desktop's machines are outside that check, and
whether they ran was not recorded. The guest and its packages were unchanged from
the stage's start to its end. The core dump probe at the run's start logged 1 and
stored 0, the scrubs removed no core dump, and the journal recorded none during the
stage. All 61 checks pass. `results/real/stage-d/full/summary.md` has every table.

The server ran from one fresh copy by restore (22,298 ms). There are two pages: A,
the login page, not logged in and with no target; and B, logged in, checked at each
visit by its URL and by having no password field (its target showed 0 when
discovered); neither was off its target live. Each page was visited 40 times, with 40
distinct request orders for each; 8 visits per page, all of class R, were chosen for
the replay modes. The tryout tried 384 cells and passed all 384 (1152 tries passed,
none stalled, none left out). The long runs ran 196 cells of 100 runs each, with no
run failed and none off its target, and no icon answer failed in any tryout group or
long cell.

Long runs, a few cells, as runs identical to the first / the largest group of
identical runs / distinct outcomes (100 runs each):

| page | mode | recording | screenshot | serialised page | request order | all four |
|---|---|---|---|---|---|---|
| A | 1 | live | 23 / 33 / 6 | 100 / 100 / 1 | 100 / 100 / 1 | 23 / 33 / 6 |
| A | 1s | live | 37 / 49 / 5 | 100 / 100 / 1 | 100 / 100 / 1 | 37 / 49 / 5 |
| B | 1 | live | 7 / 25 / 9 | 18 / 61 / 7 | 38 / 62 / 2 | 3 / 18 / 27 |
| B | 1s | live | 42 / 42 / 11 | 42 / 42 / 8 | 100 / 100 / 1 | 27 / 27 / 26 |
| A and B | 4, 5, 5h | each of 8 | 100 / 100 / 1 | 100 / 100 / 1 | 100 / 100 / 1 | 100 / 100 / 1 |

On page A the serialised page, the request order and the console were identical in
all 100 runs of every cell, live included, and the screenshot varied in every mode
but 4, 5 and 5h. On page B the console was identical in every cell. How each page is
checked for reaching its target, and that check's limit, are under
[Stage D](#stage-d-the-pages-in-the-browser-modes), "Reaching the target"; the icon
requests answered outside the recorded order are under "The browser's own icon
requests" there. The route was closed at the start and
at the end: each time 14 probes were blocked, 2 found no route, and none got through.

### Stage B, real profile

One full run, at commit b7f2964, on 2026-11-28 from 13:18 to 14:51 host local time.
The host was on mains power throughout, with no sleep entries, and no other machine
ran during the run; the census found no other VM at the start and none new during it
(187 samples, 0 failed). All 2551 checks pass. Figures are medians, with the minimum
to maximum, over 15 copies per server and method; `results/real/stage-b/full/summary.md`
has every table.

Fork command to the signed-in page from the copy's own database (ms). Every copy kept
the session from before the fork:

| database | `cold` | `criu` | `fc` |
|---|---|---|---|
| `dump` | 10,112 (9,921 to 10,468) | 9,586 (9,444 to 10,050) | 10,299 (10,074 to 10,642) |
| `snap` | 599 (582 to 708) | 214 (191 to 316) | 803 (649 to 1,106) |
| `cpreflink` | 1,182 (1,160 to 1,234) | 897 (771 to 946) | 1,407 (1,149 to 1,686) |
| `neon` | 936 (902 to 1,150) | 525 (481 to 687) | 1,093 (907 to 1,305) |

`fc_both`, with the database in the microVM: 2,085 (1,808 to 2,461).

Seven `fc` copies, 4 on `dump` and 3 on `neon`, answered once with a response that was
not the page before they served it (`not_ok_responses` 1; `copy_answered` passes).
Their time to the page includes the 58 to 130 ms between that first response and the
page. Why they did was not established.

The copies were not all made under the same conditions. `fc_both` ran in a later fork
group than the other servers, after `fc`'s source was stopped (pairs from 194 to 3,476 s
after the stage's start, then `fc_both`'s from 3,498 to 3,775 s), and the Neon pairs ran
after both groups. A comparison across them includes whatever changed between those
times.

Each further copy's memory at its signed-in page, as PSS plus hugetlb (MiB), and its
exclusive disk (MB). The PSS leaves out the copy's uffd handler, which the next table
gives:

| database | `cold` | `criu` | `fc` |
|---|---|---|---|
| `dump` | 223.5 / 1,221.9 | 201.1 / 1,221.7 | 386.6 / 2,027.2 |
| `snap` | 221.0 / 0.4 | 223.1 / 0.4 | 403.1 / 805.7 |
| `cpreflink` | 224.2 / 0.4 | 219.6 / 0.4 | 407.8 / 805.7 |
| `neon` | 261.6 / 77.9 | 246.6 / 77.7 | 400.7 / 883.1 |

`fc_both`: 516.2 / 3,261.1.

A microVM copy's memory grows after its page, as its guest touches more of its memory.
Per copy (MiB): at the page, as above and then with the handler's PSS added (medians);
the guest's hugetlb memory just before the copy was stopped (`copy_in_pool`, lowest to
highest); and the bound the pool reserves for each live copy from before the source
boots (see "The pool" under [Firecracker](#firecracker)). The at-page column is the
copies' median in `results/real/stage-b/full/summary.md`; the handler column is the median
over the copies of PSS plus hugetlb plus the handler's PSS, from `samples.jsonl` in
the same folder; the hugetlb range is the lowest to highest `copy_in_pool`
`hugetlb_kib` in its `checks.txt`:

| server | database | at the page | at the page, with the handler | hugetlb before the stop | reserved bound |
|---|---|---|---|---|---|
| `fc` | `dump` | 386.6 | 747.6 | 336 to 398 | 592 |
| `fc` | `snap` | 403.1 | 755.4 | 342 to 406 | 592 |
| `fc` | `cpreflink` | 407.8 | 765.2 | 352 to 408 | 592 |
| `fc` | `neon` | 400.7 | 724.8 | 314 to 366 | 592 |
| `fc_both` | `in_vm` | 516.2 | 1,051.1 | 1,338 to 1,414 | 1,770 |

A capacity estimate should use the reserved bound plus the copy's PSS. The pool holds
the bound for every live copy whatever the guest touches, and the at-page figure
understates what a copy reached before its stop: `fc_both`'s hugetlb memory almost
tripled. The handler's PSS is page cache, which the kernel can drop (see [What a copy
reports](#what-a-copy-reports)).

- **Writes.** Each of the 65 write tests left the source and the second copy unchanged
  and wrote in the first copy. `fc` on `snap` met a stale connection on its first
  attempt in 5 of 5 (status 500, one reset of a database connection) and wrote on the
  retry; no other server and method's write test did. This is unexplained. It
  coincides with the connections restored: all 15 `fc` copies on `snap` restored 9 of
  the source's connections, and the other 45 `fc` copies restored 1 or 2. So it may
  follow the restored connection count rather than the database method. `criu` on
  `cpreflink` also restored 9 (2 to 9) and met no stale connection.
- **Connections after a restore.** The source's connections restored into a copy were
  none of them still open once the copy answered, except in `fc_both` (2, 2 to 8),
  whose database is restored with them. Each other copy opened connections anew, a
  median of 1 (1 to 2); `fc_both` opened none. The source kept all its connections and
  backends through each capture, except `criu` and `fc` on `dump` (21 of 26 and 25 of
  30) and `fc_both` (41 of 47).
- **Templates.** `CREATE DATABASE ... TEMPLATE` failed in every try with SQLSTATE 55006
  (the source is in use), and `file_copy_method = clone` is not a setting in this
  PostgreSQL (42704).
- **Huge pages.** The pools were reserved at the first try: 1272 pages for each `fc`
  source and 4210 for `fc_both`. Every microVM copy ran in its pool within its bound,
  with no hugetlb memory left unexplained, and no database process used huge pages.
- **Network.** The route was closed at the start, before the dump was copied in, and at
  the end: each time 20 probes were blocked, 2 found no route, and none got through.
  The install window reached 11 destinations. The copies' namespaces dropped 0 packets.

`results/real/stage-b/rejected/<run>/` keeps a
rejected full run's files as it wrote them (they passed the leak and vocabulary
checks), with `REASON.txt`, written by hand, which the vocabulary check does not
cover. The first full run, at 82a4142 on 2026-11-27, failed 2 of its 2100 checks: the
fc_both source microVM did not answer its ready page within 300 s, and one fc copy on
Neon could not reach its Firecracker's API socket for the snapshot load. Three quick
runs after it also found `fc_both`'s source never ready:
- on 4 vCPUs, with `fc`'s source beside it;
- on 4 vCPUs, alone;
- on 2 vCPUs, alone, with 2 of the VM's CPUs free.

The two diagnostics below found the cause: the cost of a microVM's 4 KiB guest pages at
this stack's second level of nesting.

#### The cost of 4 KiB pages under nesting

- **The stack.** An arm64 Mac runs the stage B VM (4 CPUs, 12 GiB) on Apple's
  Virtualization.framework, and Firecracker runs its microVMs inside that VM: they are
  at the second level of nesting. `cold` and `criu` run in the VM itself, one level up,
  and do not carry this cost.
- **Where it was not measured.** Bare metal and x86 nested clouds were not measured, so
  their cost is not known: it is neither shown to be zero nor shown to be this figure.
- **The rejected run.** Its `fc` and `fc_both` figures were taken on 4 KiB pages and
  carry this cost, so figures taken another way are not comparable with them.

**The boot diagnostic** ([Stage B's boot diagnostic](#stage-bs-boot-diagnostic)): a
quick run at 2f9ea97 on 2026-11-27, 10 boots, the cap 180 s, on AC power throughout, no
sleep, 50 of 50 checks passed (quick-run output is not committed, so the table and the
notes below have no file here to check against).
Times are ms from the guest kernel's first console line,
`ready_ms` from Firecracker's start:

| server | MiB | pages | boot | `ready_ms` | `smp_ms` | `clocksource_ms` | `init_ms` | `last_mount_ms` |
|---|---|---|---|---|---|---|---|---|
| `fc_both` | 1024 | 4 KiB | 4 | 54520.0 | 130 | 648 | 1502 | 2652 |
| `fc_both` | 1024 | 4 KiB | 9 | 49729.5 | 131 | 642 | 1469 | 2472 |
| `fc_both` | 2048 | 4 KiB | 5 | 161920.8 | 317 | 3670 | 12710 | 14253 |
| `fc_both` | 2048 | 4 KiB | 6 | 144084.4 | 432 | 5881 | 21042 | 23647 |
| `fc_both` | 3108 | 4 KiB | 8 | 224002.6 | 352 | 4522 | 14821 | 16822 |
| `fc_both` | 3108 | 4 KiB | 2 | not ready | 473 | 6572 | 21710 | 29489 |
| `fc` | 3108 | 4 KiB | 3 | not ready | 449 | 6194 | 21382 | 28078 |
| `fc` | 3108 | 4 KiB | 1 | not ready | 405 | 4958 | 17495 | 24956 |
| `fc_both` | 3108 | 2 MiB | 10 | 3691.8 | 113 | 426 | 900 | 1140 |
| `fc_both` | 3108 | 2 MiB | 7 | 3858.3 | 114 | 445 | 922 | 1175 |

- Boot 8's ready time is above the cap because the run predates b43f4a7: a request
  begun before the cap could then be answered after it. Since b43f4a7 every wait ends
  by its deadline.
- Firecracker's major faults were 0 in every boot. Its ticks over a boot were 8151 to
  39082 on 4 KiB pages, and 475 and 479 on 2 MiB pages.
- The guest's steal median was 0 to 2 ticks per line on 4 KiB pages; no procstate
  line was read for the 2 MiB boots.
- The 2 MiB arm's pool: 1554 pages needed, 1554 reserved, 2048 KiB each.

**The restore diagnostic** ([Stage B's restore diagnostic](#stage-bs-restore-diagnostic)):
a quick run at 6fb1d16 on 2026-11-28, 830 s, on AC power throughout, no sleep, 92 of 92
checks passed; 18 copies, 6 per arm, each restored, answered and kept the session.
The output of this quick run is not committed, so the figures below have no file here
to check against.

| source | pages | `ready_ms` | hugetlb KiB | resident peak KiB | minor faults | major faults |
|---|---|---|---|---|---|---|
| 1 | 4 KiB | 48872.6 | 0 | 400416 | 99673 | 1 |
| 2 | 2 MiB | 3655.4 | 397312 | 2984 | 515 | 0 |

Source 2's pool: 768 pages needed, 768 reserved, 194 in use once it signed in. Per arm,
the median over its 6 copies, with the lowest and highest in brackets:

| | `a`: `File`, 4 KiB | `b`: `File`, 2 MiB source as 4 KiB | `c`: `Uffd`, 2 MiB |
|---|---|---|---|
| `restore_ms` | 9.9 [7.3, 22.3] | 7.3 [5.6, 8.4] | 10.2 [8.3, 13.1] |
| `server_ms` | 12904.6 [8395.4, 16465.6] | 15705.2 [8254.2, 23459.7] | 378.4 [327.5, 574.5] |
| `page_ms` | 13352.5 [8882.7, 16891.1] | 16139.9 [8682.1, 23934.6] | 839.4 [743.9, 1000.5] |
| `capture_ms` | 443.2 [423.4, 484.8] | 442.2 [406.4, 707.5] | 457.1 [414.2, 466.8] |
| Firecracker's minor faults | 16291.5 [11436, 22308] | 17546 [13043, 23019] | 351 [350, 352] |
| Firecracker's major faults | 0 | 0 | 2 |
| Firecracker's resident peak KiB | 194542 [184836, 215800] | 199892 [187260, 219336] | 3116 [3112, 3120] |
| Firecracker's hugetlb KiB | 0 | 0 | 344064 [335872, 348160] |
| the handler's minor faults | | | 5572 [5444, 5636] |
| the handler's major faults | | | 0 |
| the handler's resident peak KiB | | | 345828 [337640, 349916] |
| the guest's and this VM's steal medians | 0 | 0 | 0 |
| this VM's lowest available MiB | 8855.5 | 8831.5 | 8866.5 |

- The snapshot was 805317241 bytes for every copy.
- `b` restores the same 2 MiB source as `c` on 4 KiB pages and is as slow as `a`: the
  time after the restore follows the copy's own page size, not the source's.
- A `c` copy held 328 to 340 MiB of its 768 MiB in huge pages by its page (median
  336 MiB).

## The leak check

`leak-check.sh` runs after every run, before results are accepted. Its names are
the lists the VM wrote for the run, which the host checks against the VM's line
counts and hashes (`manifest.txt`) before scanning. A folder without a manifest, or
whose manifest does not name each of the four lists once, fails the check. This stops
an incomplete folder, or one put together by hand, used by accident; it does not
prove that a run wrote the folder. The lists:

- every name the restored database defines (relations, columns, constraints,
  triggers, functions, schemas and types; nothing an extension brings), and the
  names of its extensions;
- every segment of every path the profile requests;
- the profile's `private_names`: for a real profile, the application's name, its
  repository and container names, its database and role names, and the domain names
  its configuration holds, so the check also catches them in a comment or a commit
  message. The real profile's list was filtered when it was filled: names that are
  English words or the plural of one (in `/usr/share/dict/words`), names under 4
  characters, and the names of public providers and common infrastructure words were
  left out, because as tokens they would hit ordinary text. The check does not look
  for those names.

The rule compares text and names after lower-casing and removing `_` and `-`:

> A private name is always checked, and is found as a whole token. Any other name is
> checked when it has at least 4 characters, is not an ordinary word, and is not on
> the profile's `leak_allow` list. It is found anywhere, inside other letters too.
> Names, allow-list entries and text are all compared after lower-casing and removing
> "_" and "-".
>
> A name is an ordinary word when it, as written or compared, or the plural of one
> (without a trailing "s" or "es", each tried, leaving at least 3 letters), is in
> `/usr/share/dict/words` or in [`generic-words.txt`](generic-words.txt). A key named
> after a word of `generic-words.txt`, that word followed by "id" or "ids", is
> ordinary too; one named after a word only the dictionary holds is checked. No
> other inflection is taken off, and otherwise only the whole name is looked up, so
> an ordinary word joined to other letters stays checked.

`/usr/share/dict/words` on macOS is Webster's 1934 word list, which lacks computing
words, so `generic-words.txt` holds computing words any application may use (such as
`email`, `metadata` and `row_count`), never a name of one application. With these
rules an application needs no `leak_allow` entry for an ordinary word: the sample's
list is empty, and the commit check passes with the real profile's latest names and
its list emptied (the commit check's output is not committed). `leak_allow` remains for a word the rules miss. What the rules let
through is every name that is an ordinary word: a leaked name of that kind is not
found. Of the real profile's latest names they check 987 of the 1,061 catalog names
and 1 of the 11 path segments (`results/real/full/leak-check.txt`); the dictionary rule
alone checked 995 and 4 with no allow list, and 989 and 2 with the profile's (no committed
output gives these).

The rule depends on the host's `/usr/share/dict/words`: on a host with a different
word list it checks a different set of names.

The check scans every file in this directory, tracked and untracked, everything
under `results/`, and the run's output. It skips only the sample's own profile and
application, which define the names they use. A file it cannot read fails it. Each
file's path is read too, from the folder scanned down: this directory's files from
this directory, the run's output from its output folder; where those folders sit on
the machine is not read, since it is not part of what a commit or a result holds.
Every path a file is reached by is read, also when it is reached a second time; its
content is read once. A symbolic link is listed like a file: its own path and the text
of the link are read, and the content of what it leads to (a link that leads nowhere,
or to a folder, is unreadable; a path named with a trailing slash reads as without
it). Within a folder to skip nothing is read, so a file there that cannot be read
passes, and of a link outside it that leads into it only the link's path and text are
read; a folder to skip that cannot be entered stops the check (exit 2). The messages
of `find` and `git` hold paths, so in every mode they are never printed: any of them,
a warning from a command that succeeded included (such as a folder that cannot be
listed), fails the check with a fixed message. Before scanning, it
plants a checked name inside other letters, in upper case, and a private name as a
token, and must find each once, and nothing in a line of English words. It reports
counts only (`leak-check.txt`), in words of the vocabulary, since that file is part
of the run's output. A hit goes to stderr (in a run, the private folder) as its place,
its line (`path` or `link` for a hit there) and the name's position in its list,
never the name. The place is the file's path with every folder or file name that
holds a checked name replaced by that name's position, `[LIST#LINE]`, and then the
file's inode, `[inode N]`: `find FOLDER -inum N` finds the file without the name being
shown.

`leak-check.sh NAMES_DIR range BASE..TIP` scans every commit in a range the same
way: its author's and committer's names and addresses, its message, every diff read
as text, binary files included and no text conversion applied, the paths of each
diff (a rename is read as a deletion and an addition, so both paths are), and a
merge's own changes. A binary file that a merge adds or settles, which git shows
without its content, is read whole as the merge left it; one the merge deletes is
counted (`merge binary files not in the merge's tree`) with its place on stderr. The
words written around the content are not read: the commit's hash, the words of a
diff header, index and mode lines and the no-newline marker. It prints how many
commits the range holds and how many the scan met, and fails when the range holds
none or the two differ.

Not read in any mode: commit headers git does not print in this format (such as the
text of a signed tag a merge records), a message's text after a NUL byte, tag
messages (a tag is not a commit), and text in UTF-16, since names are matched as
bytes.

`commit-check.sh NAMES_DIR [BASE]` runs it over `BASE..HEAD` (`main` by default; after the merge, on `main`, name
the base) and over this directory's working tree, `results/` included, and passes
only with 0 hits in both. It is the gate before every commit of this slice, with the
names folder of the real profile's latest run (`<notes_dir>/<run id>/vm/names`);
after a real profile's run, `run.sh` prints that command as its last message. The
gate checks private names only with a names folder written after the profile's
private list was filled.

## Fault tests

`tests/faults.sh` injects one fault at a time and expects the named check to fail:

- offline:
  - a full run with uncommitted files (`slice_not_committed`), and an untracked file
    counted as uncommitted;
  - a failed machine sample (`machine_sample_failed`), the VM not Running, and
    another machine Running;
  - the guest's state from the stage's start to its end (`guard_reasons`): unchanged
    (a postmaster started meanwhile included) is no reason; another boot ID, another
    dpkg status and a start's postmaster with another start time are each their
    reason; an empty, missing or partly unread output is `guard_unreadable`; a quick
    run is judged too;
  - stage B's census: the helper's own tests (`../lib/test-vm-census.sh`, which prove
    its sampling, intervals and limit) pass; over census files in the helper's format,
    with loads set as shares of its limit, a full run takes its reasons as
    `other_vm_cpu`, `new_vm` and `census_failed`, a quiet host is accepted, a census
    file the helper cannot judge (missing, or with no sample) is `census_failed`, a
    quick run and a run with no census are not judged; a change to the helper counts
    for stage B's clean-tree check, not as a slice file; and under `set -e`, with a
    stand-in for the helper, a sample is appended whole, a helper killed before or
    while printing leaves a failed line and the run goes on, such a sample between
    two good ones rejects a full run (`census_failed`), no sample is taken without a
    census file, and a census file that cannot be written does not stop the run;
  - the data disk: `run.sh` reads `limactl disk list --json` (one JSON object per disk)
    whole and takes each disk's name with `/usr/bin/jq`. With a stand-in `limactl` that,
    as Lima 2.3, takes no flag but `--json` and writes on after listing the disk (so a
    reader that stopped at it would kill the listing with SIGPIPE), the disk reads as
    listed, a missing disk and an empty listing as missing, and a failed listing and one
    that is not JSON apart from both, for `run.sh` to refuse;
    `tests/test_limactl_flags.py` reads every `limactl` call in the slice's scripts and
    requires each long flag it passes in the help of this host's `limactl` for that
    command (it proves it reports `disk list --format`, and skips, saying why, when
    `limactl` is absent), so a stand-in cannot answer a flag the real tool lacks; and
    `tests/pipe-guard.sh` passes: no shell, Python or
    JavaScript file of the slice pipes into a reader that stops early (`grep -q`,
    `--quiet`, `--silent`, `-m`, `-l`, `-L`, or `head`), which under `pipefail` can fail
    a pipeline that found its answer. The guard first proves it flags the bad forms,
    on one line and across continued lines, and passes the safe ones;
  - a name planted in results, inside other letters, and a private name on the allow
    list (the leak check fails);
  - with an empty allow list: generic computing words in other spellings and as
    plurals, an English plural in "es" and a key named after a generic word (not
    checked, no hit); a distinctive name, a generic word joined to distinctive
    letters, an English word inflected other than as a plural, and a key named after
    a word only the dictionary holds, planted (the leak check fails);
  - a name only in a file's name and only in a folder of its path (fails), the same
    folder excluded (no hit), and a name above the folder scanned (not read, no hit);
    a file reached a second time by a path that holds a name; a link whose own name
    holds one, a link whose text holds one, a link that leads nowhere, and a link to
    a folder named with a trailing slash or none (each fails); an unreadable file in
    a folder excluded and a link into it (passes); a folder to exclude that cannot be
    entered (exit 2);
  - names in places: a private name, a catalog name and a path segment as folder and
    file names, a hit in the content of a file whose path holds a name, and an
    unreadable file whose path holds one, scanned in files mode, as a tree (tracked,
    untracked under `results/`, and a run's output folder) and by the commit check;
    a masked place that still holds a checked name (printed as fixed words); a
    folder that cannot be listed, an untracked folder git warns about in a tree
    scan, and a git that warns or fails at each command of a range or tree scan (each
    fails with the fixed message); nothing either check prints, stdout and stderr
    together, holds a checked name once normalised, and the inode printed finds the
    file;
  - an unreadable file, names lists that differ from the VM's manifest, a names
    folder without a manifest, and a manifest that leaves a list out; each line the
    leak check prints in these cases, and when it passes, is in the vocabulary;
  - this directory scanned as `run.sh` scans it after a sample run, with the sample's
    names (`sample/profile/leak-names.txt`, inside the folder the scan skips): no
    hit; the same scan with one of those names planted in a file it reads fails;
  - the commit check, in a scratch repository: a private name in a commit message, as
    a commit's author and in its committer's address; a name in a diff and in a
    binary file, each taken out by a later commit; a name in an uncommitted results
    file; a base that does not exist; and a range with no commit (each fails it); and
    a clean branch (passes, with 1 commit read);
  - the tree scan alone: a name only in the path of a tracked file and of an
    untracked results file, a link that sorts before its target, a link whose name
    holds a name, and a link under `results/` (each fails);
  - the range scan alone: a name that only a merge's own change adds, in a text
    file, in a binary file the merge adds and in a binary file it settles between two
    changes; a name only in the path of an added file, of an empty file, of a file a
    merge adds, and in the old path of a renamed file; a name in a file
    whose text conversion is configured; and fewer commits scanned than the range
    holds (each fails); made-up checked names only inside the words around a clean
    commit (no hit); and a merge that deletes a binary file (counted);
  - the base of the slice's own commits (`lib.sh` `slice_base`), in a scratch
    repository: on the slice's branch, where the branch left main (the range holds the
    branch's commits); on main after the merge, the parent of the slice's first commit
    (the range holds the slice's history, not nothing);
  - with `MF_REAL_NAMES` naming the names folder of a real profile's newest run, the
    commit check of this slice itself from `MF_REAL_BASE`, by default the slice's base,
    which prints its counts and writes its hits to the file `MF_REAL_HITS` names;
    without it, a `NOT RUN` line;
  - the slice hash: a change to this README or to `results/` leaves it, a change to
    `run.sh` moves it;
  - the host's load averages for `host.txt`: the three of `sysctl vm.loadavg`, and
    `unreadable` for any other text;
  - a word outside the vocabulary in results (the vocabulary check fails), and on
    the terminal (the line is withheld);
- with `--vm`, quick runs of the sample, each with one fault:
  - one more item expected (`session_steps`);
  - a prepare hook that exits 3 (`prepare_exit`);
  - no tables listed as written by logging in (`writes_login_only`);
  - 0 stated as the number of tables that differ over every column, and a prepare
    hook that also writes a random value outside the clock column
    (`end_states_identical`, each);
  - the route left open (`route_closed_start`; `MF_FAULT=route_open`, which also
    removes the default routes so nothing leaves);
- with `--vm-b`, quick runs of stage B in `mf-real-app-b`, each with one fault, all
  four or only the cases named (`copy-left`, `copy-route-open`, `microvm-left`,
  `copy-db-stopped`; any
  other name is refused before a test runs). Every case runs `fc` or `fc_both`, so it
  needs `MF_UFFD_HANDLER` as `run.sh` does. A case takes 5 to 10 minutes, depending
  on what else the host runs, so a step with a time limit runs one case:
  - `copy-left`: a copy left running (`copies_cleaned`; `MF_FAULT=copy_left`), and the scrub at
    the run's end removes it (the run exits 1, not 3);
  - `copy-route-open`: a copy's route left open (`copy_route_closed`; `MF_FAULT=copy_route_open`, which
    removes the copy's rule set and adds a route over loopback only);
  - `microvm-left`: a copy's microVM left running (`copies_cleaned` counts it; `MF_FAULT=microvm_left`,
    run with `--servers fc_both`), and the scrub removes it (the run exits 1, not 3);
    skipped, with the reason, when the VM has no `/dev/kvm`;
  - `copy-db-stopped`: the first copy's own database server (`snap` or `cpreflink`)
    stopped before its write (`write_isolated`; `MF_FAULT=copy_db_stopped`): its
    database cannot be read after the sign-in, so that first attempt is recorded
    failed, its database not answering, and is not retried, and the write fails as
    not read;
- with `--vm-reach`, and with `--vm-b` naming no case after its runs, the route probes given a way
  out (`guest/fault-reach.sh`, in `mf-real-app-b`). The way out leads to a stand-in for
  the outside, a namespace inside the VM that holds 1.1.1.1 and answers on port 443, so
  nothing leaves the VM:
  - Docker's bridges forwarded to it: `net.sh check` fails, and its TCP probe from a
    container on each bridge reads as reached; skipped, with the reason, when Docker
    is not running or there is no compute image;
  - a copy's namespace, as `netns-b.sh create` makes it, given a route to it and its
    rule set removed: `netns-b.sh check` fails, and its TCP probe as root and as the
    application's user reads as reached;
  - the stand-in removed and `net.sh close` run: `net.sh check` passes.
  The namespace that `net.sh check` sets up as a Neon source's gets no way out here:
  it is made inside the check, so its probes are proved blocked, not proved to read a
  way out.

`tests/test_states.py` tests the comparison between restores without a VM: a
difference in clock columns only, as stated, passes; a difference elsewhere, more or
fewer differing tables than stated, a later restore that differs, a missing table and
different object counts each fail; and a quick run makes at least two of every loop
a full run repeats.

`tests/test_stage.py` tests `guest/mf.py` without a VM, with the machine's commands
replaced: `mf.py install-needed` returns 10 and 11 from `main`, which is the process's
exit; an install or a network build that fails after a good install, and an install
cut off while writing its record, each leave the install needed; an install refused
outside a window (`net.sh window` closed) keeps the earlier one current; the source, the node version
and the install command each make a kept install stale; a new install removes the
earlier window file and empties the home; only the install window uses the install's
home, and every build and server run the run-time home, which the stage makes for the
application's user; every command of the application gets the run's temporary
folder, which the install window and the stage make; the browser gets a temporary
folder of root's, the user it runs as, which its step makes, not the application's;
every process the guest code gives a `TMPDIR` is listed with the user it runs as and
a test that the folder is that user's, and a new one fails until it is; the
browser's diagnostic of a failed session holds counts and fixed words only, with no
page text and no browser log line; `mf.py` and
`stage_b.py` turn cores off for themselves and their children; an install changed since its window is needed again; `mf.py
uninstall` leaves nothing of the install nor its manifest; the scrub removes every
run's folder but the one it is given (all of them when it is given none), follows no
link, fails when one is still there, and refuses a run name of another form; the
scrub removes an install with no manifest and a changed one (with its manifest and
what was added), keeps a matching one, compares it only after the run's own trees are
gone, fails when an install cannot be emptied, and leaves nothing the window's check
refuses; the scrub removes the application users' temporary files, follows no link
and keeps other users' files, and removes a killed database's shared memory segments,
after which the window opens;
`outbound_expected` must hold two counts; a failed first or second reading of the
counters, a counter without a number, a missing counter and an end check that cannot
run each end the stage with failed checks and its outputs written, in the vocabulary;
a forwarded packet dropped fails `forwarded_none`, with its count in the sample and the
summary, while the application's counts still pass; `net.sh counters`, with `nft`
replaced, gives the stage every counter it reads;
and `build_measured_in_run` fails a full run on another run's install, passes on its
own (also for a build without network, on the record the install wrote), and is not
checked in a quick run. It also puts the summary through the vocabulary check: five
sets of samples and checks (every kind of sample; a build that needs the route out; a
reused build; identical prepared copies, a control not seeded and not ready, no
listed header differing; nothing at all) make `summary_md` write every sentence it
can, and together run each of its lines, so a sentence on a new line fails until a
set writes it; and every fixed string `mf.py` writes into the output or onto the
terminal (the strings of `summary_md`, both arms of a choice, the text of `say()`,
the ids, kinds, keys and text values of checks and samples) is in the vocabulary,
which is shown to find a word planted in each of those places.

`tests/test_stage_cd.py` tests `guest/stage_cd.py` and `guest/pg_standin.py` without a
VM. Every acceptance rule of stages C and D has a passing case and one failing case
per condition. The stand-in is run over real sockets: the recorded answers and a
message past the recording's end, the SSL request, a connection following the
recorded one with the same first message, a connection with none left, and a
connection still open at its stop. With `node` on the path, `stage_d.cjs` itself is
loaded against a stand-in harness: the login it accepts (an opaque redirect only when
the profile states a redirect), that the login flow leaves the login page only after
the login's answer has been read, that every login it sends is logged with its status,
that it logs in once whatever the number of pages, visits and runs (every later visit
adds the kept cookies and opens its page), the visit a failed recording names and its
failed requests as numbers (whether each was at the app's host, at close and after
leaving), that a flow leaves the login page only once its own requests have been done
for a spell and times out (exit 7) on one that never ends, that under the Playwright
clock and virtual time it first gives the login page 50 ms of its own time, that a login answer slice
4's ordered replay holds fails the run as the replay's stall wherever in the quiet
wait's margin it becomes ready (on one stepped clock that both poll, the same outcome
every time, and the quiet wait's time-out instead with the two limits equal), that a
visit landing on the login page fails as its own kind, at the navigation to its target
(an expired session cookie, a target discovery could not reach) or at the visit's end
(a login form at the target, a session that ends during a run, a recorded visit or
discovery's settle), that a target that shows a password field signed in passes, and
one that shows a login form only right after the navigation passes too, that the
summary's pages table says how each page is checked and shows a count discovery did
not take as unknown, the tryout's
counts per page and mode under slice 4's own `cells.js` with each failed try's cause,
error code, request type and part of the recording and whether it is an icon request,
each long cell's runs off their target and its icon requests per resource type added up
over its runs, and the exit code of each kind of failure. The icon tests run slice 4's own ordered
replay behind stage D's routes on a stand-in page: the full build's icon answered
apart in either order and with Playwright's HAR replay, no deadlock and no stall for
the headless shell, a page that declares `/logo.png` as its icon and shows it as an
image (in both builds the image is passed on to the replay and answered by its rules),
and an icon answer that fails, which fails the run and is aborted, so the run ends
without waiting for the quiet wait's limit. Each run's icon counts, by
resource type, are logged for that run alone while runs overlap and when one fails,
and each recording's and shell visit's icon requests are counted on the recorded
order, a page's image at its icon's URL apart. The tryout's counts reach the samples even when
the tryout stops, and only for known pages and modes. Both stages then run their
phases against stand-ins for the boundary, the server, the clock and random library's
counts and `stage_d.cjs`, which proves that their checks pass on a good run, that
their summaries read what their phases write, that every line of both summaries is
run, and that every word of their outputs, and every fixed string of `stage_cd.py`
(its summary writers read with every function and constant they use, found by
following their calls), is in the vocabulary. A recording is named in the outputs by number only. Each helper
a stage starts (the boundary, the stand-in, the server, the database, `stage_d.cjs`'s
process group and its config file) is shown ended when a phase fails, and the bulk
folder is shown to sit beside the private notes, not in them, with the server's log
and the browser's `TMPDIR` in it. A TERM, INT or HUP ends a stage through its cleanup
(exit 128 plus the signal) with the config file removed, and the scrub removes a run's
files beside the secrets, a dangling link included, and keeps the secrets. Each check
of stage C is shown to fail on its own fault: a request through the inbound proxy, a
recording arm that got another status or other cookies than the direct arm, the
control in two processes (recording and replay), a read in an arm with full control
answered by the real source, a random byte or a third clock read past the recording, a canary's real read of the source
it still controls, a random device opened, a clock canary that changes nothing or is
missing, or an application that dies on its first request, which fails its replay,
the control's checks and the clock canary and is compared with nothing. A canary that
reads only past its recording, a clock canary that reads no random and a random canary
that opens the random devices are shown to pass, as are replays with full control that
read up to two clock reads past their recording or leave recorded clock reads unused,
whose share out of line the summary is shown to give. The database's log of both stages is
shown to be written in the bulk folder, made for postgres before the database starts.
The browsers' temporary folder is shown to leave room for Chromium's socket path
whatever the profile's name and the run id.
`net.sh open` is run on a copy whose paths are moved into a scratch folder, with the
machine's commands stubbed: it opens with nothing of a run left, and refuses with a
run's private notes, its bulk folder or an empty run folder, either file beside the
secrets, a database or application process, a running stage, or a dump; it mounts a
kept data disk that is not mounted before its checks, and refuses when that disk holds
a dump or a run's private file, or cannot be found or mounted (`net.sh data` alone
mounts it or fails). `net.sh state` reads open with no guard table, with a table but no
hash, and with a table whose hash is not the one close wrote, and closed after a close
reloads it; a close whose flush of the old connections fails leaves it open, both
after a window and over the guard as an earlier close left it. `net.sh window` reads
open only with the window's table loaded and no guard table, and closed with neither,
with a changed guard, and with both. `net.sh close` on a guest without the users makes both, with the arguments of
`setup.sh`'s `useradd` and the postinst's `adduser`, makes only `mfapp` where
`postgres` exists, makes none where both do, and fails with no guard loaded when one
cannot be made. `net.sh data` refuses to mount with no guard table, with a table but no
hash, and with a table whose hash is not the one close wrote, and mounts after a
close; a close on a guest with no `/var/lib/mf` makes it and writes the hash, and a
close that cannot write the hash fails. The watch is shown to count the processes in the
events it reads, to fail on an overflow and on a watch that could not start, and to
close each events file. A small server shows that two runs of the session against the
same address send the same bytes, cookies passed on included.

`tests/fullrun.sh` runs `run.sh` without `--quick`, under `/bin/bash` (bash 3.2 on a
Mac), so that no line of a full run executes for the first time in a full run. It
copies the slice into a scratch git repository and puts stand-ins for `limactl`,
`pmset`, `caffeinate`, `sleep`, `vm_stat`, `ps`, `lsof`, `footprint` and `perl` first on
`PATH` (`tests/fake-host.sh`, a fake VM in a folder, no network). It needs a git checkout of the slice and stops with that reason
outside one. Its scenarios:

- accepted: a VM that does not exist yet, created, set up and installed fresh with
  the run's commit; a second full run on the running VM, which installs again in its
  own window; a quick run that reuses the install; a profile outside the slice, with
  a dump and a source archive, whose last message names the commit check; a quick
  run whose install is not current, which installs; the first one's `host.txt`
  records the host's three load averages at the start and the end;
- the data disk: a disk Lima does not list is created; one it lists is used, not
  created again, though the listing writes on after it (a reader that stopped at the
  disk would have killed the listing); a failed listing is refused before the disk or
  the VM is created;
- stages C and D: a quick run of stage C on its own VM, created with its own data
  disk, with slice 3's tools and slice 4's harness copied in, the setup of stages C
  and D run once in its own counted window and its marker named by its key, the
  results in `results/sample/stage-c/quick/` and the stage named in `host.txt`, and
  the recording and the server's log the stage left in the bulk folder in the VM not
  fetched (no HAR file, page list, or server, browser command or database log
  reaches the host in any scenario, a check shown to find each of them); a quick run
  of stage D on that VM, which does not run the setup again; a change to slice 3's
  sources, which changes the key and runs the setup again; and a profile whose
  `notes_dir` is inside the repository, refused with no folder made in it;
- the route's windows, for stage A and stage B: each setup window opens with the plain
  check and the install window with the install's own, each naming the run (`net.sh
  open run RUN [install NAME]`); every scrub before the stage keeps the run's folder and
  only the cleanup's names no run; each window's record is fetched after the later
  windows' scrubs, and the cleanup removes the folder; an earlier run's folder left by
  its failed cleanup is removed by the scrub before the first window, which then opens;
  the scrub before each window, the install's included, shows its install counts;
  the earlier install is removed before the install window opens and its manifest is
  recorded after the window's record is kept; only `profile.json` and the source are
  in the VM during the install window; a route found open is closed before the next
  open; every scrub, the cleanup's included, comes right after `net.sh data`, which
  comes right after the guard is read loaded or loaded (the fake's guest fails
  `net.sh data` while the route is open); a VM just made is closed before its first
  mount, scrub and window and the run is accepted, a close there that cannot make the
  users stops the run before the open and the setup, its first scrub failing stops
  the run with the guard loaded, and its refused open stops the run before setup;
  over a kept data disk (the fake's guest fails a scrub before a window while that
  disk is unmounted), the disk is mounted after the close and before the first scrub,
  and one holding a dump refuses the open with the route closed and no setup, one
  holding nothing opens and the run is accepted, and one that cannot be mounted stops
  the run with the guard loaded, before any scrub or open; a run stopped before its
  first scrub has the cleanup load the guard and mount the kept disk before its scrub,
  and a disk the cleanup cannot mount, or a guard only the cleanup cannot load (with
  the close's command, no mount, and the scrub still run), is an unfinished cleanup
  (exit 3); on an existing VM (the fake's `net.sh state` and `net.sh data` are the
  slice's own, run on the fake VM's guard table and hash, and its `net.sh open` mounts
  the kept disk only through that `net.sh data`, so that, as a test requires, it
  refuses with no guard loaded and mounts after a close; each `limactl start` inserts
  the rules `lima.yaml`'s boot provision inserts, and a test requires it to insert
  one; a stopped VM whose setup has run mounts its kept disk at boot, as `setup.sh`'s
  fstab line does), each run is made with the guard as the last close left it and with
  those rules inserted: a full stage A run on a stopped VM and quick runs of stages A,
  B, C and D on running ones are accepted, and the cleanup of a run stopped before its
  first scrub mounts the kept disk and scrubs, each with the guard reloaded by a close
  before the disk's first mount where the rules were inserted; a disk mounted at boot
  is not mounted again, and the guard is reloaded before the run's first `net.sh data`;
  where a test says the guard stays loaded, the fake VM's guard table is there at the
  end with the hash its close wrote; a
  route state that fails or is unknown stops the run before any window; a scrub failing before the setup, stage B setup or Neon setup window stops the
  run before the route opens and before that setup runs; and a refused open and a
  manifest that cannot be recorded each stop the run;
- interrupted: a TERM while `run.sh` waits for the stage stops the stage's unit,
  scrubs the VM and stops it, in that order, exits 130 and writes nothing to
  `results/`; a second TERM during the cleanup's scrub is ignored and the VM is still
  stopped; a TERM during a stage B census sample, or during the sampler's sleep between
  two samples, ends that sample or sleep instead of waiting for it, and no process of
  the sampler is left once `run.sh` has exited; a cleanup scrub that hangs is ended at the cleanup's time limit, and the VM
  is still stopped;
- the sampler at the end of a stage B run: a stage that ends while a census sample is
  in progress waits for it, and the run is accepted with one census sample per machine
  sample, plus the one taken before the sampler starts; a census sample still running 30 s after the end is ended
  and recorded as failed, and the full run is rejected (`census_failed`);
- cleanup not complete, each stated on the terminal and in `cleanup.log` with exit 3:
  the hung scrub above; a scrub that fails after an accepted run, which stays
  accepted, and after a rejected run, whose rejection is still written and printed; a
  `limactl stop` that hangs, ended at the limit with the VM left running; the route
  not closing, after a window and as the guard's load on a booted VM (the run is
  refused, and the cleanup's close, or its load, fails too, stated once), and a
  window's close failing on a VM the run started, which the cleanup still stops;
  closing the route the fault test left open failing (the fault deletes the guard's
  table, so the cleanup states the failure once, does not mount the data disk on the
  open route, still scrubs and stops the VM); the stage's unit not stopping while it
  still runs (a unit that has ended and is gone, after a stage without an exit file
  or with another run's, is no failure: exit 1); the cleanup's fetch of the run's
  files failing; the run's folder in the VM not removed after an accepted run; and a
  scrub before the setup failing, which stops the run with the route never opened
  and the VM stopped;
- refused, one each: not on mains power, a bad profile name, a missing source or
  dump, no dump named, no `notes_dir`, an unknown fault, a fault with another profile,
  a bad run name, uncommitted slice files, an uncommitted change to `../lib/guest-quiet.py`,
  an uncommitted change to slice 4's harness
  (stage D) or an untracked file in slice 3's sources (stage C), an existing private
  folder, `lima.yaml`
  unreadable, the boot provision not updated, the VM not starting, setup or install
  failing, the route check failing, an earlier stage still
  running or stage units that cannot be listed (before anything in the VM is touched:
  no close, copy or scrub), a stage started after the run's first look or units that
  cannot be listed then (at the stage's start: no stage unit starts), a stage without
  an exit file, an exit file from another run, the fetch
  of the run's files after the stage failing (no acceptance is written), and a quick
  run whose check for an install fails (neither answer), before anything is
  installed;
- rejected, one each: the stage failing, a planted name, no names lists, a word
  outside the vocabulary, a failed machine sample, the VM not Running in a sample,
  another machine Running, mains power lost during the run, a sleep, slice files
  changed during the run, an injected fault;
- Ubuntu's own upgrades: every stage masks them once, before any setup, and reads the
  guest's state right before its stage unit and right after it, and `host.txt` says
  whether the guest changed; a failed mask (`apt_busy`) stops the run before any
  window opens, an upgrade running at the stage's start before the stage starts; a
  reboot, changed packages, a restarted postmaster and an unread state each reject
  the run, a quick one included; against the shared helper's stand-in guest
  (`../lib/guest-quiet-standins`), its snapshot is taken after the masking and before
  the stage unit in stages A to D and compared after it, a guest whose units were not
  masked runs no stage, and a package change under the stage (dpkg's status in a full
  run of stage A, unattended-upgrades' log in a quick one, apt's history in stage C, an
  apt job run in stage D) rejects the run (`guest_package_state_changed`);
- the sample's names file: a run of the sample whose lists differ from it is
  rejected (`sample_names_changed`) and names the refresh command, and so is one
  whose file holds a line outside the four lists; a profile inside this directory
  with a copy of the file, and a byte-identical copy of the whole sample, are not
  compared and not recorded as the sample's; the refresh refuses a run of a profile
  with `notes_dir`, a run of another profile in `.runs`, a run not recorded as the
  sample's, a run from before `sample/app` changed, a run rejected for another
  reason, and a list that does not match its manifest, each leaving the file
  unchanged; from the rejected sample run it writes a file that decodes to that run's
  lists;
- core dumps: every stage turns them off once, after the upgrades are masked and
  before any window; dumps an earlier run left (an apport report of `sleep`, a
  systemd-coredump core of `node`) are removed by the scrub before the first window,
  which then opens and the run is accepted, with each named by program and time only
  in `core-dumps.txt` and only their count on the terminal and in the output; a dump
  that cannot be removed stops the run before any window, with the VM stopped (exit 3,
  as the cleanup's scrub fails too); a probe stored on disk stops the run before any
  window or install; a crash in the install window stops the run naming the program,
  counted from that window's cursor, while one in the Neon setup's window is stated
  and the stage still runs; a crash during the stage rejects the run
  (`core_dump_during_stage`) and a journal unreadable after it as
  `core_journal_unreadable`, each stated in `host.txt`; a crash between the install's
  close and the stage, or logged only after the stage's count, rejects the run
  (`core_dump_during_run`), and a journal unreadable for that count as
  `core_journal_unreadable`; a journal unreadable at the run's start, a window's open
  or close, or the stage's start stops the run before what it guards; the handler's
  check fails before the stage (no stage runs) or after it (`core_handler_not_kept`,
  `not kept` in `host.txt`).

Every scenario also fails on a shell error, on a command the stand-ins do not know,
on any terminal line other than a fixed message or a time-stamped line from the VM,
and, for a run that started the VM, on the VM left running.

## The sample

`sample/` is a small Node server over a generated database of 200,000 rows. The
database has an extension, a view, a sequence, a trigger and its function, and an
index over the extension's type. Its dump records one of its two migration files,
so the schema check and prepare have work to do. Its profile is a complete example of
the format.
`sample/profile/leak-names.txt` holds the names lists a sample run writes, for the
offline leak test (fault tests, below), each name in hexadecimal: the commit check
scans this folder with another application's names, which may share one with the
sample. Three things guard it:

- every run of the sample (the profile at `sample/profile`, by its path) compares the
  file byte for byte with what the refresh would write from the lists the run wrote,
  and is rejected (`sample_names_changed`) on any difference; the terminal names the
  lists that differ (or says the file holds lines outside the four lists) and the
  refresh command. Such a run also records the sample as it is then, the hashes of
  `sample/profile` and `sample/app`, in `sample.txt` in its private folder;
- the file is written only by `./refresh-sample-names.sh .runs/<run id>`, which
  refuses a run whose private folder is not in `.runs`, that has no `sample.txt` (any
  other profile, a copy of the sample included) or whose `sample.txt` differs from
  the sample as it is now, that was rejected for any reason but
  `sample_names_changed`, or whose lists do not match the stage's manifest. It
  checks that what it wrote decodes to the run's lists and prints counts only;
- the names stay hexadecimal, so no scan reads them as text; no real name is
  exempted, read or renamed around.

When the sample's schema or paths change, its next run is rejected; refresh the file
from that run and commit it with the change.

## Profile format

A profile is a directory with `profile.json` and the files it names; relative paths
are relative to that directory.

| key | meaning |
|---|---|
| `name` | lower-case letters, digits, dashes; names the results directory |
| `source` | the application: a directory, or a `.tar.gz` of it |
| `dump`, `dump_sql` | a `pg_dump -Fc` file, or SQL that builds the data inside the VM (the sample) |
| `notes_dir` | the folder that holds each run's private folder; required outside this directory |
| `install.command`, `install.env` | run as `mfapp` in the source, in a route window |
| `build.command`, `build.env`, `build.output`, `build.network` | run as `mfapp` in a snapshot of the installed tree; `output` is the directory whose size is reported; `network: true` builds once in the install window |
| `framework_version` | a command run in the golden build that prints the framework's version number |
| `start.command`, `start.env` | starts the server in the built tree |
| `secrets` | names of secrets generated inside the VM, usable as `{SECRET_<name>}` in env values |
| `visitor.login`, `visitor.hash_command`, `visitor.seed_sql` | the visitor account. The command prints the hash of the password in `$PASSWORD`. The SQL gets `:'visitor_id'`, `:'visitor_login'` and `:'visitor_secret_hash'` |
| `login_tables` | tables logging in may write; a write anywhere else fails the run |
| `schema_check.script`, `.as_restored`, `.after_prepare` | the schema check (run as `postgres` with `APP_DIR`, `PSQL` and `PG*` set; exits 0 when it ran) and the counts it must print at each point |
| `prepare` | optional hook, run the same way after the schema check; prints `result applied=N`; a non-zero exit stops the run |
| `prepared_tables_differing_all_columns` | required: how many tables differ between prepared copies over every column (only in date and time columns; method, step 3) |
| `outbound_expected` | optional: `packets` and `lookups` the application is expected to send between the start and end checks; stated, they are checked (`outbound_as_expected`) |
| `private_names`, `leak_allow` | names the leak check always checks; names it must not check, for a word its rules miss ([The leak check](#the-leak-check)) |
| `ready_path` | the login page, polled for the first 200 |
| `session.login.http` | the login request: `method`, `path`, `json` or `form`, `headers`, `varying` |
| `session.login.browser` | the form: `path`, `fields` (label and value), `submit` (button name), `wait_path` |
| `session.steps` | each: `path`; `items` with `expect` and either `json` (a dotted path to a list) or `regex` (counts matches); optional `capture` (`{"NAME": "dotted.path"}`, usable as `{NAME}` in later paths), `workspace: true`, `expect_status`, `varying` |

Placeholders: commands take `{PORT}` and `{BASE_URL}`; env values also take
`{DATABASE_URL}`, the `PG*` values and `{SECRET_<name>}`; session paths and bodies
take `{LOGIN}`, `{PASSWORD}` and captured values. Secrets never go on a command line.

## Stage B

Stage B copies the whole application while it runs, signed in, with its database
connections held: its server and its own copy of the database. It measures how long
each copy takes from the fork command until it answers the signed-in page from its own
database, and what each further copy costs.

### Running it

`./run.sh --stage b [--quick] [--servers LIST] [--boot-diag | --restore-diag] [--profile DIR]` runs it
the way stage A runs, with these differences:

- the VM is `mf-real-app-b` with its data disk `mf-real-app-b-data`, made from the
  same `lima.yaml` (4 CPUs) with 12 GiB in place of its 8 GiB: `run.sh` sets the memory
  when it creates the VM and each time it starts it, and refuses a VM it finds running
  with other memory. Before anything else it refuses to start unless the host's memory
  (`vm_stat`) meets the run's floor; `host.txt` records the VM's memory, the host's free,
  inactive and speculative memory and the floor (see [Stage B's sizes](#stage-bs-sizes)).
  Stage A's VM is never touched;
- the unit is `mf-stage-b-<run id>`, and accepted runs go to
  `results/<profile name>/stage-b/full/` and, for a quick run of the sample, to
  `results/sample/stage-b/quick/` (git-ignored);
- slice 1's code (`measurements/database-fork/guest`) is taken from the pinned commit
  `S1_COMMIT` in `run.sh` with `git archive`, and the run refuses when the hash over its
  files differs from `S1_SHA`. `run.sh` copies it to `/opt/mf/s1` in the VM, and
  `host.txt` records the commit and the hash. The local tag `real-app-stage-b-slice1`
  points at that commit so that a gc cannot prune it, and
  `tests/test_stage_b.py` fails when no ref contains it;
- `--servers`, for a quick run only, limits the run to the pairs of the listed server
  methods (`cold`, `criu`, `fc`, `fc_both`, separated by commas), so that a quick run
  can be split to stay short; `host.txt` records the list (`server methods:`). `run.sh`
  refuses it for a full run, for stage A and with any other name;
- `--boot-diag` runs [the boot diagnostic](#stage-bs-boot-diagnostic) in place of the
  measurement: always a quick run, refused for stage A, with `--servers` and with a
  fault; an accepted one stays in its private folder, never in `results/`, the sample's
  too. `host.txt` records `boot diagnostic: yes` (`no` for every other stage B run);
- `--restore-diag` runs [the restore diagnostic](#stage-bs-restore-diagnostic) the same
  way, refused also with `--boot-diag`. `host.txt` records `restore diagnostic: yes`
  (`no` for every other stage B run);
- the restore diagnostic and every run with `fc` or `fc_both` but the boot diagnostic
  (every run without `--servers`, or with a list that names either) need
  `MF_UFFD_HANDLER`, the handler [`uffd/build.sh`](#the-uffd-handler) built, since each
  microVM copy is restored by a handler of its own ([Firecracker](#firecracker)).
  `run.sh` refuses a handler whose sha256 is not the one `uffd/handler.sha256` records,
  copies it with that file to `/opt/mf-uffd` in the VM, and `host.txt` records
  `uffd handler: SHA-256 <sha256>` (`none` when the run needs none);
- after stage A's setup, `guest/setup-b.sh` installs, in its own window with the route
  open (marker `/var/lib/mf/setup-b-v4`): the PostgreSQL driver for Python that slice
  1's code uses, CRIU with iptables (its network lock), Firecracker and its kernel (see
  [Firecracker](#firecracker)), and the microVMs' root filesystem, made only while
  `appdata.py` finds nothing (see [The VM and its route out](#the-vm-and-its-route-out)); `versions.txt`
  records CRIU's version beside the kernel's, how the servers' io_uring is turned off
  and the kernel's `kernel.io_uring_disabled`;
- then `guest/setup-neon.sh` sets up [Neon](#neon) in a window of its own (marker
  `/var/lib/mf/setup-b-neon-KEY`, where KEY is `lib.sh`'s `neon_key`: 16 hex digits of
  the sha256 over `setup-neon.sh` and slice 1's Neon stack, the files it copies into
  `/opt/mf-neon` and changes there; a change to either sets Neon up again, and the stage
  reads Neon as set up only from that key's marker). A failure there does not stop the run: `run.sh` says
  so, closes the window, and the stage reports the Neon pairs among the methods that made
  no copy, with the command of the step that failed;
- the cleanup scrub is `stage_b.py scrub`, which stops what stage B started
  (`guest/sweep-b.sh`: every process in a copy's or a microVM source's namespace, the
  namespaces, the forwarders, every Firecracker process and uffd handler, the CRIU images in
  `/dev/shm/mfb-criu`, the microVMs' API sockets in `/run/mfb-fc`; it empties the huge
  page pool, and removes every container, running or stopped, and Neon's network),
  removes the copies' files, the source's data
  directory and Neon's storage, then runs stage A's scrub. Where Docker is installed
  but not running (just after the VM starts it can still be starting, or it failed),
  `sweep-b.sh` starts it and waits, at most 120 s (`MF_DOCKER_WAIT`); if it still does
  not run, the sweep exits 3 and the scrub fails, saying `scrub: Docker did not start`.
  `sweep-b.sh` also fails when the container list cannot be read, `docker rm -f` fails,
  or a container is still listed after it; the scrub fails with it, and on
  any namespace, database, application, microVM, uffd handler or forwarder process or container left
  (a container list that cannot be read counts as one). `net.sh close` runs `sweep-b.sh` too, and `net.sh
  open` refuses while any of it is left (see [The VM and its route out](#the-vm-and-its-route-out)).
  On a VM where the application's user does not exist yet (a new VM's first scrub runs
  before `setup.sh` makes it), the scrub and the source checks count no process as that
  user's instead of failing. Only an offline test proves this: the runs reuse
  `mf-real-app-b`, where the user exists, so no quick run goes through that path;
- every machine sample also takes a census of the host's virtual machines (below).

### The census of the host's virtual machines

`limactl list` shows Lima's machines only. Every virtual machine on the host, whatever
started it (Lima, Colima, Docker Desktop), runs as a Virtualization.framework process,
so stage B also takes a census of those with the measurements lib's helper,
`../lib/vm-census.sh` (described, with its limit and the idle load it was set against,
in [../lib/README.md](../lib/README.md#vm-censussh-the-virtualizationframework-machines-on-the-mac)):

- `run.sh` takes a sample (`vm-census.sh sample mf-real-app-b`) before it starts the
  VM, with each machine sample and once more at the end, into `vm-census.txt` in the
  private folder (`census_sample` in `lib.sh`). A sample is appended whole; when the
  helper exits non-zero without its own failed line (killed, or aborted before it
  printed), a failed line in its format is appended (`sample aborted, exit N`), so the
  sample counts as failed instead of the intervals either side of it being joined.
  At the end of a run that went to the end, the sampler finishes the pair it is in (the
  machine sample and its census sample) before it stops (`end_sampler` in `run.sh`), so
  each machine sample has its census sample. A pair still running 30 s
  (`SAMPLE_PAIR_S`) after the end is ended, and a failed line (`sample aborted after 30
  s`) stands for its census sample. What is still left 5 s later is killed; the shell's
  notice of that kill goes to the private `sampler.log`, never the terminal.
- `host.txt` gets the helper's SHA-256 and its report (`vm-census.sh report`), which
  names the run's own VM and writes every other only as "other VM 1", "other VM 2"
  and so on, with no process ID, path or name. In the committed full run of 2026-11-28
  the memory figure ("RSS in MiB") is macOS `ps` rss, which counts a page once for
  each mapping and counts file pages, so it is not memory use: for the stage B VM it
  reads 9,800 to 39,333 MiB, more than the VM's 12 GiB. The helper now reports each
  VM's footprint from `footprint` instead ([../lib/README.md](../lib/README.md)). No check
  or reason uses the figure, so the run's judgment does not depend on it.
- A full run is rejected by the helper's reasons, written `new_vm` (another VM
  appeared after the first sample), `other_vm_cpu` (the other VMs together used more
  than the limit, 0.25 of a core, averaged over an interval) and `census_failed` (a
  sample failed, or the helper could not judge the file). A VM that ends during the
  run is reported and is no reason. A quick run records the report and is not judged
  by it.
- A full stage B run refuses uncommitted changes to the helper, as to this
  directory's files, so it is judged by the helper of its commit.

Stages A, C and D take no census; their check covers only `mf-*` machines.

### Method

Stage B first does what stage A does up to the comparison between restores: the build,
the restore of the dump, the golden copy and the prepare hook. Then:

1. **The source.** A writable snapshot of the golden data directory runs as the
   source's server, the application starts from a snapshot of the built files, and the
   profile's session signs in once. Its cookies are kept, and each later request to the
   source sends them and keeps the ones it gets back. When another source on the same
   database signs in, a source whose kept cookies no longer bring the signed-in page
   takes the new ones. The source's server runs in a
   process ID namespace of its own, whose first process leads its own session, so that
   CRIU can dump its whole tree. That first process has no parent-death signal: CRIU
   would restore the signal with the copy, and the copy would be killed as soon as CRIU
   exits. The source's stop kills the namespace's first process instead, which ends the
   whole namespace.

   Every server of stage B, each source and each cold copy, starts with one command and
   so runs as the same tree. `guest/nouring.py` comes first. It is a seccomp filter
   that answers `io_uring_setup` alone with `ENOSYS`. CRIU cannot dump a process that
   holds an io_uring, and Node's libuv makes one for its event loop whenever the kernel
   allows it (`UV_USE_IO_URING` governs only its file operations); refused, it uses
   epoll. The filter covers the server only, not the rest of the machine. Under the
   filter, a shell stays root, starts the application as its user (the same user stage A
   runs it as) and ends with it. That shell is the namespace's first process. CRIU takes
   the namespace's `/proc` through the first process, and a process without privilege
   cannot mount one.

   The one difference between sources is around that tree. In a microVM, the shell's
   parent is the microVM's init; on the machine, the shell is the first process of the
   source's namespace. Each source, once signed in, reports on its server's tree
   (`nouring.py --report`; a microVM's init writes the report to its console once the
   application listens). Two checks read the report:
   - `source_app_user` passes when the shell alone runs as root and every other
     process runs as the application's user. A process counts as a user's only when its
     real, effective, saved and file system user IDs are all that user's. The check
     records the counts only.
   - `source_io_uring_off` passes when every process is under the filter and no
     io_uring is open.

   So no figure compares a server with io_uring and one without, or one tree with
   another. `versions.txt` says how io_uring is turned off and gives the kernel's
   `kernel.io_uring_disabled`; a check reports it as `absent` on a kernel without that
   setting, such as the microVM's. Before each copy, every live database server (the
   source's and each earlier copy's of its own) must report autovacuum off and no
   autovacuum worker, VACUUM or ANALYZE running, or the stage ends (`no_maintenance`,
   which records counts only; see [Database conditions](#database-conditions)). Then one
   request to the source with its kept cookies must bring the signed-in page
   (`source_session_kept`); when it does not, the pair fails before its window opens and
   no copy is made. That request makes the source's pool hold connections, and the count of
   the application's connections to its database must be at least 1
   (`source_holds_connections`). The pairs of `fc` and `fc_both` fork a source of
   their own, which runs in a microVM with the same sign-in and the same held
   connections (see [Firecracker](#firecracker)).
2. **A copy.** Each copy gets a network namespace of its own (`guest/netns-b.sh`):
   loopback is its only link, it has no route, and a rule set drops and counts every
   packet that is not on loopback. The copy's server and database answer on the
   source's address and port inside it, so the application runs unchanged and has no
   route out. `netns-b.sh check` proves that before anything runs in it: one link, no
   route, the rule set as written and every probe (as root and as the application's
   user) blocked (`copy_route_closed`). "As written" means the namespace's rule set,
   listed without its counts, is the one `create` loads (loaded into a scratch namespace
   to list it the same way), and that it has a guard's shape whatever `create` says: the
   output, input and forward chains each with policy drop, no rule in forward, the
   output chain ending in the counted drop, and no verdict but accept and drop. A copy whose route is not closed ends the stage. A
   microVM's namespace has one more link, `tap0`, whose only other end is the
   microVM's fixed address; the rule set lets that address through and nothing else.
   Beside it, in a table of its own (`mfbresets`) that drops nothing and that `check`
   does not compare, a set counts the TCP resets the namespace sends from the
   database's port 5432 to the application, on loopback or at the microVM's address,
   one count per port of the application's end (`netns-b.sh resets`, for the write
   test's evidence of a dead connection).
3. **The fork.** Each copy is made by one server method and one database method:
   `cold`, `criu` and `fc` each with the six database methods below, and `fc_both`,
   whose database is in its microVM's snapshot (`in_vm`), and last `cold`, `criu` and
   `fc` with the database by [Neon](#neon) (`neon`), so there are 22 pairs. Timed
   from one clock reading: for `criu`, CRIU's dump of the running source (see
   [CRIU](#criu)); for `fc` and `fc_both`, the snapshot of the paused source microVM
   (see [Firecracker](#firecracker)); then a btrfs snapshot of the source's built files
   (a reflink of the microVM's drives for `fc` and `fc_both`), then, except for
   `fc_both`, the database by one of slice 1's methods, called through slice 1's own
   `Bench.fork`:
   - `dump`, `wal_log`, `file_copy` and `file_clone` make a database `copyN` in the
     source's server. The copy reaches it through `guest/nsfwd.py`, which listens on
     the source's port inside the copy's namespace and connects to the source's
     server outside it. The new database is owned by the application's role. On
     PostgreSQL 16 the setting for the copy way is not sent (16 copies files one way
     only); the clone setting is sent, so the server answers for it;
   - `snap` and `cpreflink` copy the source's whole data directory (a btrfs
     snapshot, `cp -a --reflink=always`) and start a second server on it inside the
     copy's namespace (`guest/pgb16/postgres` runs it as the postgres user with a
     socket directory of its own).

   Slice 1's first answer (a fresh connection that answers `SELECT 1`, as the
   application's role over TCP) ends the database's time. Each database method takes
   the same path for every kind of server: a database in the source's server, and a
   Neon branch, is made and first answered from the VM's own namespace, where that
   server is; a second server is started and first answered in the copy's namespace.
   Then the server: `cold` starts the application from the copy of its files, with its
   database set to the copy's; `criu` restores the dump in the copy's namespace; `fc`
   and `fc_both` restore the snapshot in a Firecracker of the copy's own there. The
   copy's time ends at the signed-in page (the profile's step marked `workspace`) with
   the expected status and item count. The deadline is 120 s. CRIU's restore runs
   iptables in the copy's namespace (its network lock), so once a restored copy
   answers, `netns-b.sh restored` repeats the check there and adds a control that
   must answer, a connection to the restored server's port on loopback inside the
   namespace, so that a probe failing for another reason is not taken for blocked
   (`restored_route_closed`, which prints counts only). A restored copy whose route
   is not closed ends the stage.
4. **The session from before the fork.** While the copy is timed, the page is
   requested with the source's kept cookies only, and nothing signs in. A copy that
   answers, but not with the page by the deadline, has not kept the session
   (`session_kept` 0) and has no page time. Only after its window is it signed in
   afresh, to tell whether it serves the page at all.

   Every sign-in of stage B, at a source or at a copy, waits until the run has had
   fewer than 2 in the last 65 s. An application may limit sign-ins, for example to 3
   in 60 s, and a sign-in counts from when it ended, failed or not. The run records its
   sign-ins and the most in any 60 s (sample `sign_ins`), and `sign_ins_under_limit`
   fails when that is 3 or more.
5. **Its own database.** The copy's fingerprint (every table's row count and hash)
   must equal the source's, except for the tables the profile lists as written by
   logging in, and the application must hold at least one connection to the copy's
   database (`copy_own_database`).
6. **A write.** With two copies up, the session runs once more through the first, in
   attempts. The three databases are read just before and just after each attempt,
   and an attempt that changed the source, the second copy, or a table of the first
   copy outside those logging in writes fails the check, whether it signed in or not.
   An attempt wrote when every page was right and at least one table of the first copy
   changed. A first attempt that did not is a stale connection only when the evidence
   says so, every fact read: the copy restored at least one of the source's
   connections and holds none of their database ends (so neither `cold`, which
   restores none, nor `fc_both`, whose database is restored with them), the failing
   step was answered with a 5xx (not a request that failed, a 4xx or a wrong 2xx
   page), it wrote no table in the copy, a fresh connection from the copy signed in to
   its database and completed a query (`probe_db_answered` 1), and the namespace sent
   at least one reset from the database's port toward the port of a restored
   connection during the attempt. The counter is read once the attempt's sign-in has
   waited for the run's sign-in limit, just before its first request, and again after
   it; resets toward any other port (a connection made since the restore, such as a
   forwarder's own) are recorded apart and are not evidence. A stale first attempt is retried once through the
   same copy, under the run's sign-in limit. Then the last attempt is judged as one
   sign-in always was: the tables changed in the first copy since its fork must be
   among the tables logging in writes, at least one must change, and none may change
   in the source or in the second copy (`write_isolated`). Any other failed attempt,
   or a failed retry, fails the check; a sign-in whose request failed with
   `sign_in_failed` 1 and the error's number. Either way the phase goes on to the next
   pair.
7. **The source still serves.** After each method's copies, the profile's steps run
   against the source with its kept cookies, with no sign-in, and every step must pass
   (`source_still_serves`). A request that fails fails the check, and the copies are
   still removed.
8. **Cleanup.** Every copy is removed before the next pair: its application server, its forwarder,
   its database or second database server, its microVM, the processes left in its namespace,
   its files, its CRIU images and its namespace. Then nothing may be left: no copy namespace, file tree,
   CRIU image or database, no database or application process outside the VM's own
   namespace, no application process that is not the source's, and no microVM and no
   forwarder but the microVM sources' own (`copies_cleaned`). Anything left ends the stage.

Each socket operation of stage B's HTTP requests (the connection, the send and each
read) ends after 104 s (`REQUEST_S`, [Bounds](#bounds)), so a request answered slowly but without a pause
that long can take longer. The timed waits, a microVM source's ready page (`FC_READY_S`) and a
copy's signed-in page (the 120 s deadline), also cap each operation at the time left to their
deadline, so no request of theirs runs past it, and an answer that completes after the deadline
is not in time (error 1): never ready, never the page. Each call to the Firecracker API ends after 60 s. A request
that fails (an operation that gets no answer in time, or a broken connection) fails
that session only: the source's sign-in, a copy's page, the write or the source's steps.
Stage B records it as in [What a copy reports](#what-a-copy-reports) and goes on.

A method that PostgreSQL refuses as a result, not as a failure, passes
`method_outcome` and is reported with its SQLSTATE, the reason and the statement:
`wal_log` and `file_copy` with 55006 (the source database has other sessions, which it
always has here), `file_clone` with 42704 (the server has no such setting) or 55006.
Any other failure fails the check. The statement is reported only in the fixed forms
of `COMMANDS` in `stage_b.py`; any other is withheld.

A quick run makes 1 round of 2 copies per pair; a full run makes 5 rounds of up to 3
copies per pair, the pairs' order rotated by one each round, so every timing has at
least 5 repetitions. The rounds run in fork groups, one per source microVM, and
`fc_both`'s pair makes all its rounds after the other pairs (see
[Firecracker](#firecracker), "One source microVM at a time").

### Database conditions

Stage B runs its databases as slice 1 (database-fork) runs its own, so that a copy's
cost here and there is measured under the same conditions: every cluster it makes,
the golden copy and every copy made from it, runs with `autovacuum = off`, and the
golden copy is settled with `VACUUM (FREEZE, ANALYZE)` then `CHECKPOINT`, so no
maintenance is due in a copy. Background maintenance writes to a cluster's files at
any time, and those writes are no part of what a copy costs. Neon's computes get the
same setting from slice 1's `config.json`, and the golden timeline the same settling
(see [Neon](#neon)). `no_maintenance` checks it before each copy's measured window.

Every database server stage B starts, the sources', every copy's and every arm's, also
runs with `huge_pages = off`: the pool of huge pages is the microVMs' (see [Each copy in
the pool](#firecracker)), and a server left at PostgreSQL's `try` takes its shared
memory from the pool once the pool exists, so that a server started before it (the
process source's) would hold none while its copies did. Every server is golden's data
directory or a copy of it, so each has the setting from `mf.COPY_COST`; `fc_both`'s
server in its microVM too, and Neon's computes get it from `guest/setup-neon.sh`. Each
source's and copy's sample records its server's setting (`huge_pages_setting`: 0 off,
1 try, 2 on, -1 unread). `db_no_hugetlb`, read once each source has signed in and once
each copy is measured, counts this VM's PostgreSQL processes (`postgres_processes`, a
Neon compute's among them), the hugetlb KiB they hold, each mapping counted once
(`postgres_hugetlb_kib`), and their hugetlb mappings, with a page in or not
(`postgres_hugetlb_areas`), from their `smaps`, with the setting of the source's or
copy's own server just read (`huge_pages_setting`); it fails unless both counts are 0
and the setting is 0, and the run goes on. The setting is what covers `fc_both`'s
server, whose processes are in its microVM, not this VM. For every other server one is
expected here (`server_expected` 1), and a count of no PostgreSQL process fails. A
process whose `smaps` could not be read (a backend that ended meanwhile) is counted in
`postgres_unread` and fails nothing, unless more than half of them could not be read:
then too little was read to say none holds any, and it fails.

Stages A, C and D keep PostgreSQL's defaults (autovacuum on, the golden copy
analysed, `ANALYZE` then `CHECKPOINT`): they replay the application on its own
database, and that is the setting it runs with. Stage A is measured so. The conditions
are `mf.REPLAY` and `mf.COPY_COST` in `guest/mf.py`; only stage B chooses the second.

### Stage B's sizes

Each arm gets resources comparable to the process arm's database (the local PostgreSQL
16 server the `cold` and `criu` pairs fork from), so that a figure measures the fork
method and not a starved setup.

- **The process arm's database.** PostgreSQL's own sizes from `initdb`:
  `shared_buffers` 128 MB, no local file cache (PostgreSQL has none), and no CPU or
  memory limit: it shares the VM's 4 CPUs and page cache with everything else. The
  process source's sample records the value read from the server
  (`shared_buffers_mib`).
- **Neon's computes.** Slice 1's stack, read offline from its pinned commit, gives a
  compute `shared_buffers` 1 MB (`compute_wrapper/var/db/postgres/configs/config.json`),
  no local file cache (neither `neon.max_file_cache_size` nor `neon.file_cache_path` is
  set, so it is off), and no memory or CPU limit (its compose file sets none, and its
  `NeonEnv` starts a branch's compute with `docker run` and no `--memory` or `--cpus`).
  1 MB is smaller than the process arm's, so `guest/setup-neon.sh` sets our copy in
  `/opt/mf-neon` to 128 MB, the process arm's and not more; the local file cache stays
  off in both arms and neither has a limit. Slice 1's own stack is left as it is. Once a
  Neon source's compute answers, `neon_buffers_match` compares its `shared_buffers`
  with the process arm's server's, in MiB (`neon_mib`, `local_mib`); a difference fails
  it, and that source's pairs are reported among the methods that made no copy.
- **`fc`'s microVM** (the application only): 2 vCPUs and 768 MiB (`FC_VCPUS`,
  `FC_MEM_MIB` in `guest/stage_b.py`), the sizes the stage was built with. No microVM
  gets more vCPUs than the VM's CPUs less 2 (`FC_FREE_CPUS`, `fc_machine`), and each
  gets at least 1: on the VM's 4 CPUs, 2.
- **`fc_both`'s microVM** holds the application and its database, so it gets `fc`'s
  memory plus what the database gets in the process arm: 768 MiB, plus the process
  arm's `shared_buffers` (128 MiB), plus the golden data directory's size, which the
  process arm's database has in the VM's page cache. The last two are read at run time,
  and the microVM source's sample records the vCPUs, the memory and the data
  directory's MiB (`vcpus`, `mem_mib`, `data_mib`). With the real profile, the
  microVM's memory is 3110 MiB, of which 2213.0 MiB is for the data directory
  (`results/real/stage-b/full/summary.md`). The guest kernel reported 3108 MiB of
  memory in quick runs 1 to 3 (quick-run output is not committed). Every measured microVM's memory is rounded up to whole 2 MiB
  pages, since it boots on huge pages ([Firecracker](#firecracker)). Its vCPUs are `fc`'s 2, so the
  database it holds runs on fewer CPUs than in the process arm, where it shares the
  VM's 4 unbounded.
- **`fc_both`'s source was never ready on 4 KiB pages** (the quick runs below; their output is not committed), for the cause under
  [The cost of 4 KiB pages under nesting](#the-cost-of-4-kib-pages-under-nesting). Its
  source microVM did not answer its ready page within 300 s in the real profile's first full run or
  in any of the 3 quick runs after it. Runs 1 and 2 gave it 4 vCPUs, `fc`'s 2 plus the
  database's, capped at the VM's 4 CPUs.
  - Quick run 1 (`fc` and `fc_both`, 4 vCPUs): `fc`'s source, on 2 vCPUs, was ready
    in 53 s, and `fc_both`'s never was. The guest's steal was 65 to 1954 ticks per
    console line (median 211).
  - Quick run 2 (`fc_both` alone, 4 vCPUs): 1511 tries in 300489 ms, none answered.
    The application used about 0.7 of a CPU and never opened a database connection.
    The console's 2 s loop wrote 27 lines in about 300 s, one every 11 s. The
    Firecracker threads used about 3.6 of the VM's 4 CPUs, the VM's load was 3.9 and
    its available memory 10701 MiB. The guest's steal was 12 to 183 ticks per line.
    The host's load was 2.3 to 3.3 on 14 CPUs, on AC power.
  - Quick run 3 (`fc` and `fc_both`, 2 vCPUs each, one source at a time, 2 of the
    VM's CPUs free): `fc`'s source was ready in 50 s, and `fc_both`'s, started after
    it had stopped, never was: 1228 tries in 300107 ms, none answered. The application
    used about 0.44 of a CPU and never opened a database connection. The console's
    loop wrote about one line every 8 s or more. The VM's load was 2.1 and its
    available memory 10654 MiB. The guest's steal was 0 to 12 ticks per line (median
    2), and `fc`'s 0 to 43 (median 0). The host's load averaged 4.1 on 14 CPUs, on AC
    power.

  Quick run 3 refutes what runs 1 and 2 had suggested: that a microVM whose vCPUs
  equal the VM's CPUs leaves none for the VM itself. MicroVMs keep 2 vCPUs, and 2 of
  the VM's CPUs stay free, because steal fell with them.
- **The VM.** 12 GiB. Besides the microVMs, the VM holds about 0.95 GiB: its system
  (about 250 MiB), the process source's database (230 MiB) and application (255 MiB),
  the harness (100 MiB) and Docker (100 MiB) (no committed file reports these). One source microVM runs at a time (see
  [Firecracker](#firecracker), "The microVM sources"), so `fc`'s (768 MiB) is stopped
  before `fc_both`'s starts.
  - Every measured microVM's memory is in the huge page pool, which is reserved
    before its source boots: the source's memory plus each live copy's bound (see
    [Firecracker](#firecracker), "The pool"). A pool page is taken from the VM's
    memory once it is reserved, whether a guest touches it or not.
  - `fc`: 768 + 3 × 592 = 2544 MiB in a full run, 768 + 2 × 592 = 1952 MiB in a quick
    one.
  - `fc_both` (its source's memory in whole pages, 3110 MiB in the real profile's
    runs): 3110 + 3 × 1770 = 8420 MiB in a full run, 0.95 + 8.2 = 9.2 GiB with the
    rest; 3110 + 2 × 1770 = 6650 MiB in a quick one. A bound above about 2394 MiB would
    not fit a full run's pool in the 12 GiB with the rest and a reserve of about 1 GiB;
    its reservation would come up short and be refused (`huge_pool_reserved`).

  Stage A ran at 8 GiB and its results stay as they are; stage
  B's VM differs only because `fc_both` was given these sizes. A full run needs the host
  to have 14000 MB free or inactive at the start (12 GiB and a reserve), because a vz VM
  does not hand the pages its guest has used back to the host. A quick run may count the
  host's speculative pages (clean read-ahead, which the kernel reclaims first) toward
  the 14000 MB, with 12000 MB of it free or inactive. `run.sh` refuses below the run's
  floor.
- **What the run records.** Each source's sample records its database's fingerprint
  time (`fingerprint_ms`, timed on its own) and this VM's available memory once it
  signed in (`memavailable_mib`); each copy's sample records the available memory after
  its measurements. `summary.md` gives the sizes per source and this VM's available
  memory at its lowest over every read, the failure states' included.

### CRIU

CRIU, called directly; slice 2 drove it through Podman. What differs from slice 2's
path: there is no Podman layer (CRIU dumps the source's process tree itself), and the
restore runs in a fresh network namespace, the copy's. Podman is not used because a
copy that shared the source's network namespace or files would undermine the copy's
isolation and the write test.

- **The dump.** `criu dump --leave-running --tcp-established`, with iptables as the
  network lock, of the source's tree, which keeps running. It runs with CRIU's pagemap
  cache off (`CRIU_PMC_OFF=1`): CRIU 4.2 on this kernel otherwise stops at a `BUG` in
  `pagemap-cache.c` on about one dump in four, when the server's stack lands where its
  cache window runs on into the guard areas CRIU lists after it. Each copy gets a dump of
  its own, in memory (`/dev/shm/mfb-criu/copyN`); the images' bytes are reported, CRIU's
  logs go to the private notes, and the images are removed before the copy's memory is
  read. A failed dump fails `server_made` (step `dump`), forks no database, and the
  pair is reported among the methods that made no copy.
- **The restore.** In the copy's namespace, `guest/stage_b.py` bind-mounts the copy's
  files where the source's are (in a mount namespace of the restore's own) and runs
  `criu restore --restore-detached --tcp-established`; the server's log file is
  replaced by the copy's own (`--inherit-fd`). The restored server is found as the first
  process of its process ID namespace in the copy's namespace. A failed restore fails
  `server_made` (step `restore`); a restore passes it.
- **Where the restored connections lead.** The restored server holds the source's
  connections to its database, with the same addresses. Inside the copy's namespace
  those addresses lead to the copy's side only: with a database made in the source's
  server, the forwarder (`guest/nsfwd.py NETNS PORT PORT FROM=TO`) renames the source's
  database to the copy's in each new connection's startup message (answering an
  encryption request with "none" first); with a data directory of its own, the copy's
  own server answers there. `write_isolated` proves that a write through the copy
  reaches neither the source nor the other copy.
- **What a CRIU copy reports.** Beside the times of any copy: the dump's and the
  restore's time, the images' size, and the connections: those the source held at the
  dump (each restored in the copy), those of them still open in the copy once it
  answered (the application's end), those whose database end is open in the copy
  (`restored_db_open`), those it opened anew, those the source still has after the dump, and the
  source's database backends from before the dump that are still there after it.
  These show what the server's connections do after a restore and what the TCP repair
  of the dump does to the source, which keeps running with the same connections.

### Firecracker

`fc` forks the application's server as a microVM snapshot, with its database made by
one of slice 1's methods outside it; `fc_both` forks the server and its database at
once, as one snapshot of a microVM that runs both.

- **What runs.** Slice 2's Firecracker (v1.18.0, aarch64) and guest kernel (6.1.155
  from Firecracker's CI), from the same addresses and with the same sha256 hashes
  (`guest/setup-b.sh` checks them). The root filesystem is not slice 2's: slice 2 uses
  Firecracker CI's Ubuntu 24.04 image, which has neither the application's Node nor
  PostgreSQL 16. Stage B's is made by `setup-b.sh` from the VM's own root (without its
  data disk, the default database folder, caches, logs, crash and core dumps, spools,
  `/srv`, browsers, the harness and the kernel's modules), so that stages A
  and B run the same application stack. It lies on the data disk (btrfs), and each
  microVM gets a reflink of it to write to.
- **The microVM sources.** The process source of the other pairs stays the source of
  `cold` and `criu`; `fc` and `fc_both` each fork a source of their own, booted once per
  run in a namespace of its own (`mfbs1` for `fc`, `mfbs2` for `fc_both`, made like a copy's, with `tap0`;
  `source_route_closed`), with the vCPUs and memory of [Stage B's sizes](#stage-bs-sizes),
  which its copies' snapshots keep. It boots on 2 MiB huge pages (`huge_pages: "2M"`),
  its memory rounded up to whole 2 MiB pages, from a pool reserved first (below): on
  4 KiB pages at this stack's nesting a source took up to minutes to be ready and a
  copy seconds to answer (see [The cost of 4 KiB pages under
  nesting](#the-cost-of-4-kib-pages-under-nesting)). Its drives, in order: the root filesystem, a read-only
  configuration drive (the application's environment and the server's command, which is
  every stage B server's, with `guest/nouring.py`, `guest/fc-init.sh` as the microVM's
  init, `guest/nsfwd.py`, `guest/procstate.py` and the `diagnostics` file), the
  application's built files, and for `fc_both` a snapshot of the golden data directory.
  Its init mounts them, starts PostgreSQL (`fc_both`), relays the microVM's port 3080 to
  the application and starts the server. In a quick run only, it then writes one console
  line of counts every 2 s, numbered (`seq`), each against the one before
  (`guest/procstate.py`, read when a session through the microVM fails). Both modes'
  drives carry `procstate.py` and the `diagnostics` file; the file holds 1 in a quick run
  and 0 in a full one (`DIAGNOSTICS`), and only 1 starts the loop. A full run starts
  none, so its microVMs, and the snapshots its copies restore, run no diagnostics. A forwarder in the source's
  namespace makes the application answer on the source's address there; for `fc`,
  another one leads the microVM's database connections to the process source's
  server. The source then signs in with the profile's session, like the process
  source, and holds connections the same way before each copy
  (`microvm_source_ready`; the time from its start to the ready page is reported as
  `boot`). A source that does not answer signed in is dropped: its pairs are reported
  among the methods that made no copy, with the reason.
- **One source microVM at a time, in fork groups.** The two microVM sources never run
  together (`fork_groups` in `guest/stage_b.py`). The forks phase runs its pairs in
  groups: the first holds the `cold` and `criu` pairs and `fc`'s, with `fc`'s source;
  then `fc`'s source is stopped and `fc_both`'s booted, and the second group holds
  `fc_both`'s pair. Without `fc` (dropped, or not in `--servers`), the other pairs join
  `fc_both`'s group. A group makes all its rounds, the pairs' order rotated within it,
  before the next group starts, so
  `fc_both`'s copies are all made after every other pair's, not interleaved with them:
  a comparison of `fc_both` with the other pairs includes whatever changed over the
  run's time between the two groups (the host's load, the VM's page cache, the data
  disk's use). Each group's sample (`fork_group`) records its microVM server, its pair
  count and the seconds from the stage's start to its rounds' start, after its source
  was booted, and to their end (`start_s`, `end_s`), so the gap between the groups is
  seen; and `summary.md` gives each group's times and, with two groups,
  states this. `fc_both` first ran beside `fc`'s source, and in quick run 1 never
  answered (see [Stage B's sizes](#stage-bs-sizes)).
- **The pool.** Before a microVM source boots (Neon's `fc` source too), `reserve_pool`
  sets `vm.nr_hugepages` to the pages of its memory plus each live copy's bound
  (`pool_pages`; the mode's copies per repetition, all live until the repetition ends).
  A copy's bound (`copy_bound_mib`) is the most huge-page memory a copy of its server
  was seen to use, times its server's `COPY_BOUND_MARGIN`, in whole 2 MiB pages, and
  never more than the source's memory. A quick run and a full run take the same bounds,
  so a full run's copies are held to bounds its quick runs ran under. `fc`'s margin is
  1.5, because copy 1 lives longer in a full run than in a quick one, and its guest's
  pages are brought in as it touches them, so it can take more the longer it runs;
  `fc_both`'s is 1.25, because its copy's hugetlb memory can grow no further than its
  guest's memory. The most seen
  (`COPY_HUGETLB_MAX_KIB`) is the largest `copy_in_pool` `hugetlb_kib` of every copy,
  a retried write's copy too, in the last four quick runs of 2026-11-28 with every
  server (output not committed). Each is from copy 1 of a repetition, the copy that takes the write test's
  sign-in:
  - `fc`: 403456 KiB (the last run's `snap` copy, stale at the first attempt and
    written at the second), so its bound is 592 MiB of 768;
  - `fc_both`: 1449984 KiB (the first and the third of the four), so its bound is
    1770 MiB of 3110.
  The pool is reserved by `fill_pool`, the same way before every measured source and
  never inside a timed window: the VM's dirty pages are written out and its page
  cache, dentries and inodes dropped (`sync`, `vm.drop_caches` 3), its memory
  compacted, and `vm.nr_hugepages` set, up to `POOL_TRIES` (3) times while the pool
  holds fewer pages than needed. So every source boots, and the first pairs after it
  run, with the VM's caches dropped. `huge_pool_reserved` records the pages needed and
  reserved, the tries, whether every drop was written (`cache_dropped`), the VM's
  available memory before the first try (`memavailable_mib`), the page size, the
  memory, the copies, the bound and the pool's state then (see "Each copy in the
  pool"). A pool still short after its tries, or a default huge page that is not
  2 MiB, fails it: the pool is emptied, the source stopped, its pairs reported among
  the methods that made no copy (`the huge page pool could not be reserved`), and the
  next group goes on. A source's stop empties the pool, so each group reserves its
  own, and records a `pool` sample (`at` `stopped`) of what the pool still holds; the
  cleanup's `sweep-b.sh` empties it too.
- **The copy.** Firecracker's API pauses the source, writes a Full snapshot (its state
  and memory files) into the copy's folder, `cp --reflink=always` copies the source's
  drives there, and the source is resumed. The copy's database is then made (`fc`), a
  uffd handler of the copy's own ([The uffd handler](#the-uffd-handler)) is started in
  its namespace to serve the snapshot's memory file, and a Firecracker of the copy's
  own, started in the copy's folder and namespace, loads the snapshot with the `Uffd`
  memory backend on that handler's socket and resumes it. The copy's guest memory is
  then on the source's huge pages, which the handler fills from the memory file as the
  guest touches them. The drives are named by paths relative to Firecracker's
  working folder, so the restored microVM opens the copy's drives, not the source's.
  For `fc`, the copy's forwarders lead its database connections to the copy's own
  database, as for a process copy. A failed snapshot or restore fails `server_made`
  (step `snapshot` or `restore`) and the source is resumed in any case.
  Firecracker's API socket file exists from its bind, before it listens, so each API
  call whose connection is refused, or whose socket file is not there yet, tries again
  every 20 ms while that Firecracker runs, for up to `API_CONNECT_S` (2 s); after that,
  or at once if Firecracker has ended, the call fails with that error.
- **Checks.** Each drive the copy's microVM holds open must be one of the expected
  drives in the copy's own folder (`microvm_own_drives`), and the drives must be
  reflinks: on btrfs, and less than a tenth of their bytes the copy's alone
  (`drives_reflinked`; a full copy fails it).
- **What a microVM copy reports.** Beside the times of any copy: the time from the pause
  to the written snapshot, the time the source was paused (from the pause to its
  resume), the restore's time, the snapshot's size, and the connections, as for CRIU
  (for `fc`, the microVM's connections to its database end in the copy's namespace;
  for `fc_both`, the database's own backends in the microVM). And, read at its page,
  its Firecracker's and its handler's faults and memory (`fc_` and `handler_`, then
  `minflt`, `majflt`, `hwm_kib`, `rss_kib`, `hugetlb_kib`, `page_kib`; -1 unread).
- **Each copy's times from its restore.** `copy_timing` gives, in milliseconds from when
  the snapshot's load was asked for (never a time of day; `null` when not known): the
  load's end (`load_end_ms`); the copy database's readiness check, slice 1's first
  answer (a fresh TCP connection as the application's role, `SELECT 1`, every 2 ms,
  which PostgreSQL refuses while it starts), from its start to its end
  (`db_check_start_ms`, `db_check_end_ms`), its failed tries and whether it was answered
  (`db_check_failed_tries`, `db_check_answered`; -1 for a copy with no check, `fc_both`);
  what the copy's own server's log says (`db_log_read` 1 when read, `db_ready_ms` when it
  was first ready to accept connections, `db_redo_done_ms` when its recovery's redo was
  done, `db_starting_up_lines` the connections it refused while starting; only a
  cluster method's copy has a log, and one whose times are in a zone neither UTC nor the
  VM's own is not read); and the copy's first response and page on the kept session
  (`first_response_ms`, `page_ms`). For a cluster method the database is answered
  before the restore, so its times are negative. Each sign-in through the copy records
  when each step began (`copy_step_start`: `step`, `during`, `since_restore_ms`).
- **Each copy's console as counts.** `app_log` counts the copy's console lines (the
  serial console, where the guest's application writes) in a `window`: 1 from the
  restore to the end of the copy's own checks, 2 the write test's sign-in. Its
  `lines`, those of the kernel, of Firecracker and of the harness (`kernel_lines`,
  `firecracker_lines`, `harness_lines`) and the application's (`app_lines`); of the
  application's, the requests by their status's class (`status_ok`,
  `status_redirect`, `status_client_error`, `status_server_error`, and `status_500`),
  the lines naming each public error of JavaScript, Node.js, Python or the database
  clients (`error_<key>`, as `PUBLIC_ERRORS` in `guest/stage_b.py` keys them) or any
  other (`error_other`), Node.js's connection error codes (`code_<key>`), PostgreSQL's
  messages of a server starting or a connection ended (`message_starting_up`,
  `message_connection_ended`), and the lines with none of these (`app_plain`). Counts
  only: no line, name or path is recorded.
- **Each copy in the pool.** Before a microVM copy is stopped, `copy_in_pool` reads its
  Firecracker's hugetlb KiB against its bound (`hugetlb_kib`, `bound_kib`), whether its
  Firecracker and its handler still run and how each ended (`fc_running`, `fc_signal`,
  `fc_exit`, and the same for `handler_`), and the pool's state (`pool_state`): its
  `HugePages_Total`, `_Free`, `_Rsvd` and `_Surp` (`pool_total`, `pool_free`,
  `pool_rsvd`, `pool_surp`), and the hugetlb KiB each process maps, read from its
  `smaps` (`Private_Hugetlb` and `Shared_Hugetlb`): the source's Firecracker
  (`source_hugetlb_kib`), the running copies' Firecrackers (`copies_hugetlb_kib`), their
  running uffd handlers (`handler_hugetlb_kib`) and every other process
  (`others_hugetlb_kib`, of which PostgreSQL's processes `others_postgres_kib`). A
  mapping several processes share (PostgreSQL's shared memory in each of its processes)
  is in each of their sums; `shared_counted_twice_kib` is how much more than once.
  `unexplained_kib` is what is in use that the source, the copies and the others do not
  hold, a handler's pages counted as shared with its copy; `unexplained_distinct_kib` is
  what is in use that no process maps, each mapping counted once (-1 for either when any
  part is unread). Once the copy is removed,
  whether it was restored or its method made none after the snapshot, a `pool` sample
  (`at` `removed`) reads the same again. A source over its memory, pages no process
  holds, and another process's pages tell apart where pages the copies did not take
  went. The check passes only when both run and the copy is within its bound. A copy's pages are
  placed by its handler, so a copy whose pool page cannot be had ends with its
  handler: the handler's copy of the page fails (ENOMEM), it exits (`handler_exit`
  101), and on its way out it kills its Firecracker (`fc_signal` 9). Firecracker maps
  the memory without a reserve, so a page it faults in itself without one is SIGBUS
  (`fc_signal` 7), and one whose fault KVM could not serve exits (`fc_exit`). By the
  time the check reads `pool_free`, a killed copy's pages are back in the pool, so it
  is not 0 after such an end. Each fails the check, which is recorded, and the copy is removed
  as any other; a copy killed before its page also fails `copy_answered`. The run goes
  on, and is rejected for the failed check. A copy whose Firecracker never started has
  no place in the pool to check.
- **Without `/dev/kvm`.** Firecracker needs KVM; when the VM has no `/dev/kvm`
  (nested virtualization not offered), the `fc` and `fc_both` pairs are reported among
  the methods that made no copy, with that reason and `test -c /dev/kvm`.
- **Without a uffd handler.** `uffd_ready` checks that the VM's kernel has userfaultfd
  and that the handler is in `/opt/mf-uffd` with the sha256 `run.sh` copied beside it
  (`uffd_kernel`, `uffd_handler`). If either is missing, no microVM source boots and
  every `fc` and `fc_both` pair, Neon's `fc` included, is reported among the methods
  that made no copy (`the uffd handler is not ready`).

### Stage B's boot diagnostic

A diagnostic, never a measured run, to tell apart what slows the `fc_both` source's
boot (see [Stage B's sizes](#stage-bs-sizes)): microVM sources of several sizes booted
one at a time, with no forks and no sign-in. `./run.sh --stage b --boot-diag` starts it
(see [Running it](#running-it)); the stage gets `MF_BOOT_DIAG=1` and runs `BootDiag` in
`guest/stage_b.py`, which refuses it for a full run and with `MF_SERVERS` or `MF_FAULT`.
Its findings are under [The cost of 4 KiB pages under
nesting](#the-cost-of-4-kib-pages-under-nesting).

- **Phases.** Stage B's phases up to the process source, as in a quick run, then
  `bootdiag`. It needs `/dev/kvm` (`diag_kvm`; without it the stage ends). Each microVM
  server's drives are built once (`fcdiag1` for `fc`, `fcdiag2` for `fc_both`, in the
  application's folder), and each boot starts from reflinks of them in its own folder,
  so that no boot reads what an earlier one wrote. The scrub removes those folders.
- **Arms** (`DIAG_ARMS`). `fc_both` at 1024, 2048 and 3108 MiB; `fc` (the application
  alone, its database the process source's) at 3108 MiB, which separates the size from
  what the microVM runs; and `fc_both` at 3108 MiB on huge pages. The vCPUs are those of
  [Stage B's sizes](#stage-bs-sizes). Each arm boots twice (`DIAG_REPEATS`), the ten
  boots in an order shuffled for each run (`diag_plan`), so that no arm always boots
  first or after the same one; the `diag_plan` sample records the order.
- **One microVM at a time.** Before each boot, `diag_one_microvm` requires no
  Firecracker process in the VM (a failure ends the stage), and each boot's microVM is
  stopped, and its folder removed, before the next starts.
- **The cap.** Each boot waits for its ready page at most `DIAG_READY_S` (180 s) from
  Firecracker's start; one that does not answer by then is recorded not ready, with how
  the wait went.
- **Huge pages.** Firecracker v1.18.0 takes `huge_pages: "2M"` on aarch64 and backs the
  guest's memory with 2 MiB hugetlbfs pages, which must be reserved before it starts.
  The huge arm compacts the VM's memory and sets `vm.nr_hugepages` to the pages it needs
  (1554 for 3108 MiB) just before its boot, and back to 0 after it; no other arm touches
  the pool. When the pool holds fewer, or the default huge page is not 2 MiB, that boot
  does not start.
- **The record.** One `diag_boot` sample per boot, numbers only, every key always there
  (-1 for what was not read): the boot's number, arm, repeat, server, memory, huge pages
  and vCPUs; whether it booted, or why not (`boot_error`, `BOOT_ERRORS`: 1 its huge pages
  could not be reserved, 2 a step before Firecracker's start failed, with the traceback
  in the private notes); whether it was ready and the ms to it, and how the wait went;
  from the guest kernel's stamped console lines, the ms from its first line to its first
  `smp: Brought up`, its first clocksource switch, its first `Run … as init process` and
  its last ext4 mount of a drive other than the root (`smp_ms`, `clocksource_ms`,
  `init_ms`, `last_mount_ms`), with the count of those mounts and the memory the guest
  kernel reports available and in all; the median of the guest's steal over its
  procstate lines; this VM's steal median over its reads every 2 s and its available
  memory at the start and at its lowest; Firecracker's ticks and major faults over the
  boot and its threads by state at the end; and for the huge arm the pages needed, held
  and their size. `summary.md` gives the plan, a row per boot in the order they ran and
  the checks. The consoles (`fc-diag<n>.log`) stay in the private notes.
- **Its size.** At most one microVM runs, of up to 3108 MiB (as huge pages for the huge
  arm), beside the process source; the run lasts the phases up to the source and ten
  boots of at most 180 s each with their setup.

### Stage B's restore diagnostic

A diagnostic, never a measured run, to tell apart what a microVM copy's restore costs
on 4 KiB pages, on 2 MiB huge pages and with its memory served by a page fault handler
(Firecracker's `Uffd` backend). `MF_UFFD_HANDLER=<handler> ./run.sh --stage b
--restore-diag` starts it (see [Running it](#running-it)); the stage gets
`MF_RESTORE_DIAG=1` and runs `RestoreDiag` in `guest/stage_b.py`, which refuses it for a
full run and with `MF_SERVERS`, `MF_FAULT` or `MF_BOOT_DIAG`. Its findings are under
[The cost of 4 KiB pages under nesting](#the-cost-of-4-kib-pages-under-nesting).

- **Phases.** Stage B's phases up to the process source, as in a quick run, then
  `restorediag`. It needs `/dev/kvm` (`diag_kvm`; without it the stage ends).
- **Sources** (`RDIAG_SOURCES`). Two `fc` sources of `RDIAG_MEM_MIB` (768 MiB), booted
  and signed in as the measured path's `fc` source is (their database the process
  source's), which run throughout: source 1 (`mfbs1`, `fcsrc1`) on 4 KiB pages, source 2
  (`mfbs2`, `fcsrc2`) on 2 MiB huge pages (`huge_pages: "2M"`, its memory rounded up to
  whole 2 MiB pages). An `rdiag_source` sample per source records its ready time and,
  once signed in, its Firecracker's faults, resident peak, hugetlbfs pages and largest
  page size (2048 KiB for a guest on huge pages).
- **The pool.** Before source 2 starts, the VM's memory is compacted and
  `vm.nr_hugepages` set to the pages of source 2 and one copy (`rdiag_pool_pages`: 768,
  1.5 GiB); its record has the pages needed, held and in use once it signed in. The pool
  is set back to 0 at the end, and at once when it holds fewer or the default huge page
  is not 2 MiB: source 2 then does not start (`source_error` 1) and its arms' copies are
  recorded unrestored.
- **Arms** (`RDIAG_ARMS`). `a`: a `File` restore of source 1. `b`: a `File` restore of
  source 2 with `huge_pages: "None"`, so that the copy runs on 4 KiB pages from the same
  memory. `c`: a `Uffd` restore of source 2 on its huge pages, its page faults served by
  the handler. Each arm restores three times two copies (`RDIAG_REPEATS`,
  `RDIAG_COPIES`), the 18 copies in one order shuffled for each run (`rdiag_plan`), so
  that no arm always restores first or after the same one; the `rdiag_plan` sample
  records the order and whether the VM can serve a `Uffd` restore (`uffd_kernel`: its
  kernel has userfaultfd; `uffd_handler`: the handler is there, executable, with the
  sha256 `run.sh` copied beside it). Without either, the `c` copies are not restored.
- **A copy.** Made as the measured path makes an `fc` copy: the disk settled, the
  source's session from before the snapshot checked kept (never a sign-in in the timed
  window), a namespace of its own with its route checked closed (`copy_route_closed`), a
  Full snapshot of the paused source taken for it with reflinks of its drives
  (`snapshot_source`, the measured path's), then a Firecracker loaded from it
  (`rdiag_load`) and waited for its signed-in page at most `DEADLINE_S` (120 s). There is
  no database fork: the copy's server reaches the process source's database itself, by
  its own name. For a `c` copy the handler (`ip netns exec <ns> mf-uffd-handler <socket>
  <vm.mem>`) runs in the copy's namespace and must open its socket within
  `UFFD_SOCKET_S` (5 s) before Firecracker starts. Each copy is kept `RDIAG_HOLD_S`
  (4 s) after its page, so that its console's procstate lines and this VM's reads cover
  it, then stopped with its handler and removed.
- **One copy at a time.** Before each copy, `diag_one_copy` requires the sources'
  Firecrackers alone and no handler (a failure ends the stage), and after it
  `copies_cleaned` requires nothing of it left, a handler included.
- **The record.** One `rdiag_copy` sample per copy, numbers only, every key always there
  (-1 for what was not read): the copy's number, arm, repeat, copy of the repeat and
  source; whether it was restored, or why not (`restore_error`, `RESTORE_ERRORS`: 1 its
  source does not run, 2 the VM cannot serve a `Uffd` restore, 3 the source lost its
  session, 4 the snapshot failed, 5 the handler, Firecracker or the load failed, with the
  traceback in the private notes); whether it answered and kept the session; the ms from
  the source's pause to the snapshot's end (`capture_ms`), to the source's resume
  (`paused_ms`), to the first response (`first_response_ms`) and to the signed-in page
  (`page_ms`), of the drives' reflinks after the snapshot (`files_ms`), and from the
  restore's start to the load's end (`restore_ms`) and to the page (`server_ms`); the
  snapshot's bytes; the copy's
  Firecracker's and, for a `c` copy, the handler's minor and major faults, resident peak
  and present, hugetlbfs pages and largest page size when the page came (`proc_memory`);
  the guest's steal median over its procstate lines; and this VM's steal median and
  lowest available memory over the copy. `summary.md` gives the plan, a row per source
  and per copy in the order they ran, each arm's lower medians over its copies that kept
  the session, and the checks. The consoles (`fc-rdiag<n>.log`), the handlers' output
  (`uffd-rdiag<n>.log`) and the route checks stay in the private notes.
- **Its size.** The process source, the two sources of 768 MiB (source 2 on the pool)
  and one copy of 768 MiB at a time (on the pool for a `c` copy): the pool's 1.5 GiB, and
  at most 1.5 GiB of guest memory outside it (source 1 and an `a` or `b` copy), in the
  VM's 12 GiB. The run lasts the phases up to the source, the
  two sources' boots and sign-ins, and 18 copies of a few seconds each with their 4 s
  hold.

#### The uffd handler

The handler is Firecracker v1.18.0's on-demand example
(`src/firecracker/examples/uffd/on_demand_handler.rs` and `uffd_utils.rs`), called as
`<socket> <memory file>`, built as a crate of its own (`uffd/Cargo.toml`), with one
change, `uffd/no-populate.patch` (sha256
`bfd84a06ed3258191b172e1d4e53200ca75df1594261e77d93e0fe651422b275`): upstream maps the
memory file with `MAP_POPULATE`, which reads all of it into the handler before the
first fault is served; the patch maps it lazily (`MAP_PRIVATE` alone), as a `File`
restore maps its memory, so that arm `c` is comparable to arms `a` and `b`. It
therefore differs from upstream's handler.

`uffd/build.sh <Firecracker v1.18.0 source tarball> <out folder>` builds it in a
throwaway Lima VM, `mf-uffd-build` (`uffd/lima-build.yaml`: no host folder mounted, no
port forwarded), and deletes the VM, also when the build fails; nothing is installed on
the host. In the VM, `uffd/build-in-vm.sh` checks the tarball's sha256
(`89f02fe6867edcf0a0154305d5533a611e48eaa99ba11d24aa2f076492bef615`), installs Rust
1.97.0 from its tarball, checked by sha256
(`4c88fe30a748a8853c19f4e8876a64b32005bc4cbcde48e93732d06a430e808a`), applies the
patch, and builds with `cargo build --release --offline --locked` from vendored crates
at the versions of `uffd/Cargo.lock` (sha256
`c7072e4dbaabaa743cb38fea396498f09e6c435f2b61494949f777fe4ab81c4d`), which is upstream's
lock reduced to the handler's packages: every package at upstream's locked version, the
handler's own the only one upstream does not lock. Two builds gave the same binary,
whose sha256 `uffd/handler.sha256` records
(`05f3b6747259159531e2576c5d0872257991fd2271c7b346ef790392a4261c08`). Only the binary is
copied into the stage B VM, by `run.sh`, which refuses one with another sha256; `host.txt`
records `uffd handler: SHA-256 <sha256>` (`none` for a run that needs no handler). The
measured `fc` and `fc_both` copies use the same handler as arm `c`.

### Neon

The `neon` pairs fork the database by slice 1's Neon method: a branch of a timeline in
Neon's storage, served by a compute of its own. They run last, after every other pair's
copies are removed and the other sources stopped.

- **Setup.** `guest/setup-neon.sh` installs Docker, copies slice 1's Neon stack
  (`/opt/mf/s1/neon`, from the pinned commit) to `/opt/mf-neon`, points its compute
  image at Neon's PostgreSQL 16 compute and its storage at the data disk
  (`/data/neon`), pulls the storage image and builds the compute image, each by the
  digest in the script. Every compute runs with autovacuum and `huge_pages` off (see
  [Database conditions](#database-conditions)): the setup adds database-fork's entry for
  autovacuum, and one in its layout for `huge_pages`, to the copied `config.json`, after
  `fsync`, each when the pinned copy does not have it yet, and fails when the file sets
  either to anything else. The same
  step sets the compute's `shared_buffers` to the process arm's 128 MB in place of
  slice 1's 1 MB (see [Stage B's sizes](#stage-bs-sizes)). That compute image is Debian 11, whose packages are now served
  only from archive.debian.org, so the build reads its packages from there. A failed
  step is reported by its command, as written in the script. `versions.txt` records both
  images, or `not set up`. The stack's
  containers run only on Docker's bridges, which the firewall lets talk to the VM and to
  each other and nothing else (see [The VM and its route out](#the-vm-and-its-route-out));
  the route is closed again before any of the application's data is loaded.
- **The golden timeline.** Slice 1's `NeonEnv` brings the stack up (storage, safekeepers,
  the main compute). The application's role and database are made there, the source's
  database is loaded with `pg_dump` piped to `pg_restore` (their messages go to the
  private notes; the count of `pg_restore`'s error lines is reported), the database is
  settled as the golden copy is (`VACUUM (FREEZE, ANALYZE)`, then `CHECKPOINT`), the
  timeline is flushed and uploaded (slice 1's `settle`) and the main compute stopped (`neon_golden`: the load's time and that count).
- **The Neon sources.** Each kind of server forks a source whose database is a branch of
  the golden timeline with a compute of its own: `cold` and `criu` a process source in a
  namespace of its own (`mfbs3`, made like a copy's, `source_route_closed`), from a
  snapshot of the built files of its own, its database reached through a forwarder to
  the compute's port; `fc` a microVM source (`mfbs4`) made as in
  [Firecracker](#firecracker), whose database connections lead to that compute. Each
  signs in and holds connections as the other sources do (`neon_source_ready`); one that
  does not is stopped and its pairs reported among the methods that made no copy.
- **The copy.** The database is slice 1's `NeonEnv.fork`: a branch at the source's last
  flushed position (LSN) and a compute for it, the compute published on a port of the
  VM. The copy's forwarders lead the database port of its namespace (`cold`, `criu`) or
  of its microVM (`fc`) to that port, so the copy reaches its own branch. Slice 1's first
  answer, as the application's role over TCP, ends the database's time. A fork that
  fails fails `method_outcome` with Neon's fixed command.
- **What a Neon copy reports.** Beside the times of any copy: the branch's bytes in
  Neon's storage (local, remote and safekeeper) and the compute container's writable
  layer, both added to the copy's own bytes; the compute's processes count in the
  copy's memory.
- **Cleanup.** A copy's removal deletes its compute and its branch. The phase then
  stops the Neon sources (their computes and branches too) and takes the stack down. A
  copy's compute (`mfneon_c_copyN`) or a branch that no source holds, left behind,
  fails `copies_cleaned`. The processes in Docker's containers are counted there, not
  as processes outside the VM's own namespace.

### What a copy reports

Per copy (`samples.jsonl`, kind `copy`): the time to the signed-in page and its parts
(files, database, server; the page's and the server's time only for a copy that kept
the session), the first response of any kind, the responses that were not
the page, whether the session from before the fork was kept, the copy's connections to
its database, the proportional memory (PSS) of its processes (its namespace, its
forwarder and its backends in the source's server; `pss_mib`) with its uffd handler
left out, the handler's PSS apart (`handler_pss_mib`, 0 for a copy without a
microVM), the drop in available memory, the bytes only the copy's files and data hold
(`btrfs filesystem du` exclusive), and the growth of the data disk's use. The handler
runs in the copy's namespace, and its PSS is the page cache of the snapshot's memory
file it reads the guest's pages from. Each copy has a memory file of its own, so that
cache is not shared between copies: in the full run of 2026-11-28 a handler's PSS was
within -1.4 to +12.8 MiB of its RSS for `fc` and -10.9 to +58.5 MiB for `fc_both`. It
is page cache, which the kernel can drop, so the copy's PSS leaves it out and the
summary gives it apart. It does not stand in for the guest's memory: it was 0.3 to
14.5 MiB above the guest's hugetlb memory for `fc` copies, but -101.4 to +49.2 MiB
from it for `fc_both`'s. The summary's wording still calls this cache shared, which it is not.
PSS and the drop in available memory
both leave out hugetlb pages, which a microVM's guest memory is (its Firecracker's
`fc_hugetlb_kib`), so the summary's cost of each further copy gives PSS, the handler's
PSS, that hugetlb memory (0 for a copy without a microVM) and PSS and hugetlb together,
which compare `fc` and `fc_both` with `criu` and `cold` alike. Per removed copy
(`copy_end`): the packets its rule set
dropped. A CRIU copy adds what [CRIU](#criu) lists, a microVM copy what
[Firecracker](#firecracker) lists, a Neon copy what [Neon](#neon) lists; `fc_both` has
no database time of its own. Per source (`source`) the tables and held connections, its
database's fingerprint time and the sizes and available memory of [Stage B's
sizes](#stage-bs-sizes), per
microVM source (`boot`) its time to the ready page, per fork group (`fork_group`) its
times as [Firecracker](#firecracker) says, and once per run Neon's load
(`neon_golden`) and the run's sign-ins (`sign_ins`). Every source, the ones that fail
their sign-in included, records its sign-in in numbers and step letters only, never a
body, header, name or value. Before it signs in (`source_rows`), its database against
golden: its tables, the golden tables it lacks, those with fewer or more rows, the rows
missing, and the tables the visitor's seed wrote (those whose fingerprint differs from
before the seed), which hold the rows the sign-in reads: how many are missing, short of
rows, and identical to golden over every column and without the date and time columns
(`read` 0 when the database could not be read). After it, per step (`sign_in_step`):
the letter, the status and the expected one, whether the step counts items
(`count_expected`), whether the count matched (`count_matched`, 1 for a step that
counts none), whether a capture failed, the step's milliseconds (`ms`, -1 when not
known) and, for a copy's sign-in, what it was for (`during`: 2 the page, 3 the write).

A session whose request fails (an operation with no answer in `REQUEST_S`, refused, reset, or
not HTTP) records, with its server, method, repetition and copy where it has them, and
`during` (1 the source's sign-in, 2 a copy's page, 3 the write, 4 the source's steps, 5
the maintenance read):

- `session_failure`: the failed step's letter, `error` (1 no answer in time, 2 refused,
  3 reset or closed by the peer, 4 another OS error, 5 an answer that is not HTTP, 0 when
  no request failed: a copy whose server stopped), the milliseconds
  it waited (`waited_ms`) and the steps answered before it (`answered`). A copy that
  answers no request of its page's window, or whose server stops in it, is such a
  session at the page's step: `waited_ms` is the window and `answered` the requests
  answered with another page;
- `session_answer`, per step answered before it: the letter, the status and the
  milliseconds;
- `failure_state`, how the server stood just after.

A microVM source that ends, or does not answer its ready page within `FC_READY_S`
(300 s) of its start, records `ready_failure` (`ready_facts`): the requests it was sent
(`attempts`), how many were answered with another status (`answered`), the last such
status (`last_status`, -1 for none), the last failed request's `error` (as above, 0 for
none), `waited_ms`, and whether the microVM still ran (`vm_running`). Then it records
`failure_state` with `during` 6, and the source is unavailable. `summary.md` gives the
wait in a line under the sources.

`failure_state` always holds every one of its keys. Each part ends after 5 s
(`PROBE_S`), and a part that cannot be read for any reason (a namespace that is gone, a
server's handle that fails, a query that does not answer) is recorded as unread
(`..._read` 0, counts -1) while the others are still read; nothing it meets ends the
stage. Its parts, in order:

- whether its server runs (`server_running`);
- this VM's load over the last minute, times 100 (`vm_load1_x100`), and its available
  memory in MiB (`vm_memavailable_mib`), read from its `/proc`;
- in its namespace, `procstate.py --once` read twice 2 s apart (`namespace_...`): the
  application user's processes by state (`app_running`, `_sleeping`, `_disk_wait`,
  `_zombie`, `_other`), their CPU ticks, user and system, at the second read
  (`app_ticks`), and how many of them spent ticks between the reads (`app_advanced`)
  or none (`app_still`); the TCP sockets of those processes toward the database's port,
  found by inode among their open files, by state (`to_db_ESTABLISHED`, `_SYN_SENT`,
  `_CLOSE_WAIT`, `_other`), and of the ESTABLISHED ones those with a retransmission
  counted (`to_db_retransmitting`) and those with a timer on (`to_db_timer_on`); and
  the sockets on the database's port there that do not listen (`at_db_...`, the other
  end in the namespace: a forwarder's or a database server's); and of the machine's
  CPUs, the ticks spent waiting on disk (`cpu_iowait`) and taken by the machine under it
  (`cpu_steal`) between the reads;
- for a microVM, its console read twice 2 s apart (`guest_...`): the counts of its last
  whole line at the second read, how many lines it wrote (`guest_lines`), the last one's
  number (`guest_seq`), the milliseconds since the console was last written at the
  first read (`guest_age_ms`), whether a line came between the reads
  (`guest_advanced`) and the application's ticks at each (`guest_ticks_first`,
  `guest_ticks_second`). A full run's microVMs write no lines (`guest_read` 0, counts
  -1, `guest_lines` 0). A guest that no longer runs stops writing; one whose
  application is starved or blocked writes lines whose ticks stay. A line being written
  as the console is read is skipped for the whole one before it. The guest's line
  carries its own `cpu_iowait` and `cpu_steal`. At the same two moments, its
  Firecracker process is read from this VM's side (`fc_...`): its CPU ticks and major
  page faults between the reads (`fc_ticks`, `fc_majflt`) and its threads by state at
  the second (`fc_threads_running`, `_sleeping`, `_disk_wait`, `_other`). These are read
  in both modes, so a full run's stalled microVM shows whether Firecracker got CPU or
  waited on paging even with its console quiet;
- the database's client backends (`db_backends`, `db_active`, `db_idle`,
  `db_idle_in_transaction`, `db_active_waiting`) with the sessions its server accepted
  for it (`db_sessions`);
- last, a fresh connection to the database from the namespace (`probe_read`,
  `probe_connected`; `probe_answered` and `probe_ms` for an answer to PostgreSQL's SSL
  request; then `probe_db_answered` and `probe_db_ms` for a completed query, -1 after
  an S). The probe signs in as the application does, with the application's role and
  password (trust, cleartext, MD5 or SCRAM-SHA-256, whose server signature it checks)
  to the copy's database (`fc_both`'s server in its microVM as `postgres`, which it
  trusts from the namespace's end), sends `SELECT 1` and needs its row, its completion
  and the server ready again. A renaming forwarder answers the SSL request itself, so
  only `probe_db_answered` shows that the database answered. Failures are numbered as
  `error` (`probe_error`, `probe_db_error`), with 6 for a server that answered with an
  error (starting up, out of connections, the login refused): it answered, but would
  not serve the application.

Read `to_db_` against `at_db_` per connection. An application socket that is
ESTABLISHED with no `at_db_` one in the namespace has its other end outside it (the
source's server in its own namespace, or a forwarder's far side); `at_db_` sockets with
no application socket belong to another process (a forwarder holding a connection the
application has closed). A connection the application holds ESTABLISHED, its ticks
still and with retransmissions or a timer on, waits on its peer. For `fc_both` the
database runs in the guest, so both ends of the application's connections are in the
`guest_` counts, not the namespace's.

What runs in which mode: `failure_state`, with every part above, runs in both modes,
and only once a session has failed and its wait has ended, so none of it is in a
measured time. The microVMs' procstate loop runs in a quick run only; a full run's
microVMs and the snapshots its copies restore run none. The available-memory reads of
the samples (see [Stage B's sizes](#stage-bs-sizes)) are the reads the copy's memory
drop already takes, and a source's is taken once it has signed in, before its first
copy. `run.sh` reads the host's free memory once, before the run starts.

The record counts only the application's own. procstate runs as root, and the
application's sockets are told by inode, so the reads' own processes and the probe's
connection do not count; the probe comes last, so this record's reads do not see it. A
later record of the same server can see it: its closed sockets in `at_db_other`, and,
when the server accepted its startup message, a session in `db_sessions`.

A copy's page whose sign-in is answered but wrong records `failure_state` too, and so
does a write test's sign-in answered with a wrong status or page. Each write attempt
records `write_attempt`: its number (`attempt`), `outcome` (`written`,
`stale_connection` or `failed`), the first wrong step's letter and status (`step`
`none` and `status` -1 for an attempt with every page right; the failed step's letter
and `status` -1 for a request that failed), the milliseconds since the copy was
restored (`since_restore_ms`, -1 when not known), the namespace's resets from the
database's port during it toward the ports of the restored connections (`db_resets`)
and toward any other port (`db_resets_other`), those toward the restored ports during
any wait for the sign-in budget before it (`db_resets_wait`, recorded only, never
evidence of a stale connection), each -1 when the counter could not be read,
`restored_connections` and `restored_db_open`, `probe_read` and `probe_db_answered` of
the `failure_state` taken after a failed or wrong sign-in (0 for an attempt with every
page right, which takes none), and the four counts of what
it changed: `tables_written` in the first copy, `tables_outside_login` of them,
`tables_changed_in_source` and `tables_changed_in_other_copy` (-1 each, and the
outcome `failed`, when a database could not be read after it). Each `isolation` sample
has the same counts for the pair's last attempt against the fork, with `attempts`,
`stale_first` (1 when the first attempt was a stale connection), `attempts_leaking`
(the attempts that changed anything outside the first copy's login tables) and
`sign_in_failed`. `summary.md` gives the medians with minimum and maximum per
pair of server and database method, the server forks' capture, pause and restore, the
pairs that did not make a copy, the write tests (with the failed sign-ins, and the
stale first attempts over the first attempts, per server and method), the
sessions whose request failed (step, error and wait), this VM's available memory at
its lowest, and the bounds (see [Bounds](#bounds)).

Every other psql call of stage B (the seed, the fingerprints, the row and connection
counts, the maintenance read, the drop of a copy's database and the count of those
left) gives its connection and each statement 300 s (`QUERY_S`), and psql ends after
twice that and 2 s more, killed with every process of its process group (the `runuser`
or `ip netns exec` before it, and psql under it). A query that fails or does not end in
that time fails the check that reads it, recorded with `db_read` 0 and where it was not
read (`unread_where`: 1 the maintenance read, 2 a copy's own reads, 3 the write test, 4
anywhere else in a copy), and the first one ends that check's reads:

- in a pair's copy, `copy_own_database` (`unread_where` 2); the copy's sample is kept with
  its page's time, `connections` -1 when they were not read, and `db_read` 0, and the
  pair goes on to its write test (if two copies answered), the source's steps and its
  cleanup. Elsewhere in the copy, `copy_own_database` with `unread_where` 4;
- in the write test, `write_isolated` (`unread_where` 3; its `isolation` sample too,
  and the attempt's `write_attempt` when the read after a sign-in failed);
- a live cluster, `no_maintenance` with the counts read before it, `unread_where` 1 and
  `source_cluster` (1 the source's server, 0 an earlier copy's), and a `failure_state`
  (`during` 5) of that source or copy. An earlier copy's cluster fails this copy only.
  The source's ends every pair still to run whose source's database is in that server,
  reported among the methods that made no copy with the reason "the source's database
  server did not answer"; the other pairs go on, Neon's included;
- the count of copies' databases left, `copies_cleaned`, the count -1.

A seed that fails ends stage A's check of it. A source whose fingerprint or
connections cannot be read ends its phase: the process source the run, a microVM
source as one that does not answer signed in. Stage A's phases (the build, the dump,
the restores and the golden copy) query through stage A's `mf.Pg`, which has no bound
(see [Not covered](#not-covered)).

### Bounds

The bounds are `REQUEST_S` (104 s, each socket operation of a request), `QUERY_S` (300
s, a psql call's connection and each statement), `PROBE_S` (5 s, each part of a
`failure_state`) and `FORWARDER_S` (10 s, a forwarder's start), all in
`guest/stage_b.py`. Each run records what they bound: a `bounds` sample
with both bounds, the longest answered request's longest step (`longest_step_ms`),
the longest psql call that ended (`longest_query_ms`), the longest fingerprint
(`longest_fingerprint_ms`) and how many were taken (`fingerprints`), and one
`fingerprint_time` sample per fingerprint (`ms`). `summary.md` gives them in one line
(`Bounds: ...`). A call that did not end is not counted. Before the final run, each
bound is set to at least 4 times the quick run's longest of what it bounds, and never
below its value before.

They rest on the real profile's quick run of stage B of 2026-11-27 (output not
committed), with every pair, at commit fa6579f with `REQUEST_S` 30 s and `QUERY_S` 300 s. It took 29.7 min and
reached the end phase. Its longest answered step took 25774 ms, so `REQUEST_S` is
104 s (4 times that, rounded up). Its longest psql call took 10797 ms; 4 times that is
under 300 s, so `QUERY_S` stays 300 s. It took 57 fingerprints, the longest 6627 ms;
each is several psql calls, each under `QUERY_S`. A step is a whole request, so 4
times the longest step is more than 4 times its longest socket operation. What the
basis does not cover:

- Three sessions got no answer within the old 30 s: two microVM copies' pages (each
  waited 30 s with no step answered) and one sign-in of the fc_both source (38 s in
  all). Their requests did not end, so they are not in the longest step; with 104 s
  they may end, or fail later.
- Neon's three pairs and fc_both's copy did not run, because their sources did not get
  ready (`neon_source_ready`, `microvm_source_ready`), so no request or psql call of
  theirs is in the basis.
- The host was busy during the run: its 1-minute load average was 3.6 to 10.5 (median
  5.9) on 14 cores, with 7.5 to 13.3 GiB free or inactive and 25 GiB of swap in use.
  Slower answers than an idle host gives push the basis up, not down.

### Its tests

`tests/test_stage_b.py` tests `guest/stage_b.py` without a VM. Each acceptance rule
has a test that fails when the rule is removed: which refusals are a result, the
public reason and statement, the signed-in page, the copy's route facts, its own
database, the write's isolation, and every kind of leftover in the cleanup. It proves
the [database conditions](#database-conditions): a stage B cluster's settings and the
golden copy's settling, and `no_maintenance` (each count fails it, as does no cluster
read; it reads the source and each earlier copy with a server of its own; a count that
fails it ends the stage before the measured window; a cluster that does not answer
fails it with that cluster's state and ends only the pairs that need it, the source's
the pairs of its server and an earlier copy's this copy, while the other pairs, Neon's
included, still run). `tests/test_stage.py` proves that stage A
and a plain `mf.Pg` keep today's settings and that no guest file but `stage_b.py`
chooses database conditions. It runs
slice 1's `Bench.fork` from the pinned commit against a stand-in driver: the methods
match, a template copy refused for sessions sends only the copy statement and reports
it, a clone setting refused is kept with its SQLSTATE, and the first answer is the
application's role over TCP. It runs `nsfwd.py` over loopback (bytes, the half-close,
and with a rename the declined encryption request and the renamed startup message).
For CRIU it proves the dump's and the restore's commands (the restore's script runs
against stand-ins for `mount` and `criu`: the copy's files bound first, no restore when
that fails, the copy's log in the place of the source's), the connections read from
`ss`, the facts derived from them (the restored connections' database ends open in the
copy among them), how the restored server is found, and `make_copy`'s
server step with the machine stubbed: each database method's path the same for every
kind of server, the dump before the files and the database, the
forwarder's rename for a CRIU copy only, and a failed dump or restore reported without
a page wait. For Firecracker it proves the microVM's configuration (drives by relative
paths in order, the configuration drive read-only, vCPUs and memory, `tap0`),
`fc_both`'s size (`fc`'s memory plus the process arm's shared buffers and data
directory, each rounded up to a MiB), every microVM's vCPUs (2, never more than the
VM's CPUs less 2, at least 1), one source microVM at a time with the machine stubbed
(`fc`'s stopped before `fc_both`'s boots, each pair forked with only its own source's
microVM up, `fc_both`'s pair after the others, the other pairs joining `fc_both`'s
group when `fc`'s source does not answer), the fork groups' samples and their lines in
`summary.md`, the data
directory's size by blocks and entries, the reflink and
own-drives rules (a full copy, a drive deleted or outside the copy's folder, one
missing or extra), the connections read in a microVM's namespace, the failure reasons,
and `make_copy` with Firecracker's API stubbed: the pause, the snapshot, the drives'
copy and the resume in that order before the database and the restore, the forwarders
per database method, `fc_both` with no database fork, and a failed snapshot (the source
resumed) or restore reported without a page wait. For Neon it proves which target slice
1's first answer serves as the application's role, the Neon pairs left to their own
phase, the phase's order with the stack stubbed (up, load, a source per kind of server,
the copies, then the sources stopped and the stack down), a failed setup, step or source
reported with its command and the other pairs untouched, the golden timeline frozen and
checkpointed before it is settled, the setup's `config.json` step on slice 1's file from
the pinned commit (the two entries added once after `fsync`, one the file already has
kept, `shared_buffers` set to 128 MB, nothing else changed, a second run a no-op, a
file with autovacuum or `huge_pages` on or without `shared_buffers` refused), `neon_buffers_match` failing on a compute whose
`shared_buffers` differ (the source dropped), the source each server forks,
`make_copy` for each kind of server (the CRIU dump in the Neon source's namespace and
from its folder, the fork outside every namespace, the forwarders to the compute's
port, the copy's database and its reported bytes), a microVM copy's PSS without its
uffd handler and the handler's PSS apart, a restored copy given the ports of the
connections its restore brought back (CRIU's local ports, Firecracker's peer ports,
none for `fc_both`), a failed fork, the removal of a
Neon copy and the stop of a Neon source (its own server only), and the leftover counts
of a copy's compute and branch. For failed sessions (`FailedSessions`) it runs each
phase with a client that gets no answer or a reset: a write test whose sign-in hangs
fails `write_isolated` with the copy's state and the forks phase goes on to `fc_both`
and `neon`; a reset at the source's steps fails `source_still_serves` and the pair is
removed; a copy's page and a source's sign-in that hang are recorded; a copy that
answers no request of its page's window (hanging, refusing, or its server stopped) is a
failed session with its state; a write test's sign-in answered with wrong statuses is
recorded with the copy's state; and a static test fails any client made without
`REQUEST_S` (shown to catch one). `TimedWaitDeadline` runs the ready wait and a copy's
page wait against loopback servers that stay silent or trickle a whole answer out past
the deadline, a connection that stalls and a client whose answer completes just after
the deadline: each wait ends by its deadline and none counts as ready or as the page,
while a server that answers in time is ready and gives it; a static test fails a
request of a timed wait (`wait_*`) made without its deadline (shown to catch one).
`FailureState` proves procstate's counts (the
processes' ticks from a stand-in `/proc` tree, the processes that spent ticks between
two reads, only the application's own sockets toward the database with their
retransmissions and timers, the CPUs' iowait and steal between two reads), the
console's two reads (its last whole line when the last one is torn, the lines
advancing or not, the console's age), Firecracker's process read by its number at the
same two moments (ticks, major faults, threads by state; unread when it is gone), this
VM's load and available memory, the database's
activity read and unread, the queries' 5 s bound, a state that cannot be read at all
(a namespace path that is gone, a server's handle that fails) recorded whole as unread,
and the fresh connection against local listeners that answer, hang, close or refuse,
and through a renaming `nsfwd.py`, which tells a stuck database from one that answers.
Against a stand-in server that checks each way of signing in (SCRAM-SHA-256 by RFC
7677's example too), it proves that only a completed query counts as answered: an
error at startup, at sign-in or to the query, a query without its row, a query never
answered and a SCRAM server signature that does not check do not.
`StuckDatabase` runs a fingerprint against a database that never answers (stand-ins
for `psql` and `runuser`, which keeps psql as its child): it ends at its bound as
unread, and psql and its own process are gone after it. It proves that a forwarder that
never says it is ready is stopped at its bound, that stage B's seed goes through a
bounded handle, and that every database handle of stage B carries `QUERY_S`; a static
test fails stage A's `mf.Pg` queried from stage B, made directly or by another name, a
handle made with a timeout of none or 0, by keyword or by position, and a call of a
stage A method that queries `mf.Pg` and that stage B does not override (shown to catch
each). A run's bounds record (the longest request, psql call and fingerprint, a psql
call that did not end left out) and its summary line are proved too, as are a source's
fingerprint timed on its own, and the summary's sizes per source and this VM's lowest
available memory over every read. `FailedSessions`
proves that a write test whose database hangs, before or after its sign-in, fails
`write_isolated` after one bounded wait and the pair goes on, and that a copy whose
database does not answer fails `copy_own_database`, keeps its sample, and the pair goes
on; a live cluster that does not answer fails `no_maintenance` with its state, and the
pairs it ends are not forked. For the write's attempts it proves that a failed first
attempt is not a stale connection when any one fact is missing (a `cold` or `fc_both`
copy, a 4xx, a wrong 2xx page, a request that failed, an unread reset counter or no
reset, a reset only while the sign-in waited for its limit, a reset only toward a
connection made since the restore, a database that does not answer or answers its probe
with an error, a table written) and is then not retried; that
a stale attempt which changed the source, or a failed one which changed the second
copy, fails; that a stale attempt and a good retry pass with both attempts recorded,
and a failed retry fails; that the retry keeps the run under its sign-in limit; and that
the `copy_db_stopped` fault stops the first cluster copy's server, whose attempt is then
recorded failed and not retried, and fails its write as not read.
`StopPostmaster` stops a stand-in server named by its pid file and waits for it to end.
The microVM's init runs its
own lines against stand-ins for `python3` and `sleep`: a quick run's configuration
drive starts the procstate loop, a full run's does not. For the
[boot diagnostic](#stage-bs-boot-diagnostic), `BootDiagnosticRecords` proves the plan
(each arm twice, in an order the seed shuffles), that only the huge arm asks Firecracker
for huge pages, the milestones read from a console (first or last stamped line, an
unstamped one ignored), the guest's steal, this VM's reads and the huge page pool's
writes; `BootDiagnosticRun` runs `phase_bootdiag` with Firecracker, the namespaces and
this VM stood in for: one microVM at a time, each stopped before the next and the
diagnostic stopped when one is found running, each wait bounded by the cap and a late
boot recorded not ready, every record whole whether the boot was ready, late, refused
or short of huge pages, the pool reserved and released by the huge arm alone, the
stage's refusals of `MF_BOOT_DIAG`, and the scrub removing the drive folders. For the
[restore diagnostic](#stage-bs-restore-diagnostic), `RestoreDiagnosticRecords` proves
the plan (each arm three times two copies, in an order the seed shuffles), the pool's
pages rounded up to whole 2 MiB pages, each arm's `snapshot/load` body, when the VM can
serve a `Uffd` restore (the handler's sha256, mode and presence, the kernel's setting)
and the memory read from `/proc`; `RestoreDiagnosticRun` runs `phase_restorediag` with
Firecracker, the handler, the namespaces and this VM stood in for: the sources first and
throughout, the pool reserved for the huge source and released, one copy at a time with
the handler for arm `c` alone, the diagnostic stopped when another microVM or handler is
found, a huge source short of pages or on another page size and a source that is not
ready recorded with their copies unrestored, the handler's socket wait bounded, every
record whole whatever became of the copy, the stage's refusals of `MF_RESTORE_DIAG`, and
the scrub failing while a handler is left. For the measured microVM path,
`MeasuredPool` proves a copy's bound (the margin over the most seen, in whole pages,
never over the source, the source's memory when none was seen), the pool's pages for
the source and every live copy, a reservation that leaves the bound on the source, the
caches dropped before each try and a short pool tried again until it is whole, one
still short after its tries or on another page size refused by its check and emptied,
a drop that could not be written recorded, `fill_pool` and `pool_state` against a
stand-in `/proc` (the pages in use that the source, the copies and the other processes
do not hold; unread when a holder is gone), `db_no_hugetlb` against one (a server's
pages counted once, a mapping with no page in and private pages each failing it,
Firecracker's pages not a server's, a backend's unread `smaps` counted and not failed
on up to half of them, more than half failing, no server where one is expected failing
and none for `fc_both` passing, a setting of try, on or unread failing), a server's
`huge_pages` read as unread when it does not answer, each kind of source's sample
recording its own server's setting with `db_no_hugetlb` after it, checked against that
setting, a failure recorded and the source still used,
each copy's
sample recording its own server's setting (a cluster copy's, a database in the
source's server, a Neon compute) with `db_no_hugetlb` after it, a failure recorded and
the copy going on, a source's memory rounded up and the pool
reserved before it boots, the pool emptied by a measured source's stop alone and once,
with its state recorded once, the pool read with the copy running and again once it is
gone (and not for a source without a pool), each copy read against its bound before it is stopped
(within it passes; over it, killed by SIGBUS, Firecracker exited, the handler exited,
or the handler exited and killed its Firecracker each fail with the copy still removed; never started, not read), the handler stopped,
reaped and its socket removed after its Firecracker;
`CopyBounds` proves a quick run bounds its copies by the same most seen as a full run;
`NeonRules`
proves each measured source reserves its pool for the mode's copies, a short pool drops
its server's pairs by name while the next group goes on, and a VM without a ready
handler boots no microVM source and drops every microVM pair. Each of these was shown to
fail with the rule it proves removed. The summary tests run `summary_diag` and
`summary_rdiag` too. The fixed-string vocabulary test also takes the command
of each step of `setup-neon.sh` (what a failed setup reports) and every line
`net.sh check` prints, the Docker probes included, which run only once the Neon setup
has built its compute image, and the keys of every set of facts given to a stage B
check or sample: a static test resolves each `**facts` to the rule that makes it, a
dictionary written out, or the keywords the function's callers pass, and fails when
it comes from a rule the vocabulary test does not call (shown to catch one). Those
probes run offline with Docker, `systemctl`, `ip`
and `timeout` replaced: with the image and no egress every probe is blocked and every
control answers; once the Neon setup is done, no Docker, Docker not running or no image
fails the check, and before it they do not; a network where no container runs fails
its control; and a container that reaches out fails the check. The faults run with the machine's
commands replaced: a copy left running fails `copies_cleaned` and ends the stage, so
does a copy's microVM left running (and every other microVM is stopped), and a copy's
route left open fails `copy_route_closed` before anything starts in it. `netns-b.sh
check` runs with `ip`, `nft` and `timeout` replaced: a rule set as `create` writes it
(with or without the microVM's link) is as written, its counts and handles aside; a
policy of accept, an added accept, a rule in forward, the counted drop gone or the
microVM's link let through without one is changed; a rule set whose reference has the
same fault is still changed; and no rule set, no reference or a reference that did not
load fails the check. `netns-b.sh resets` prints the reset counts per port, and
`resets unread` when the set cannot be listed; stage B reads that, or a port without a
count, as unread. The summary,
with every kind of sample, goes through the vocabulary check. `setup-b.sh` does not make
the microVMs' root filesystem while `appdata.py` finds anything, and leaves every folder
data can lie in out of it. `sweep-b.sh`, run with Docker replaced, removes every
container, running or stopped, and fails on a `docker rm -f` that fails (even with
nothing left), on a container still listed after it and on a list that cannot be read,
starts a Docker that is starting, failed or stopped and goes on once it runs, leaves a
running one as it is, exits 3 without asking Docker anything when Docker does not
start or its start does not return within its wait, and passes without Docker; it
empties the huge page pool, and passes on a kernel without one;
`stage_b.py scrub` fails on a failed sweep and on a container left, says when Docker
did not start, and keeps only the run's folder it is given;
`setup-b.sh` refuses to start without its run, which its check is given.

The sessions' tests run with the clock and the application replaced:
- No run of sign-ins, however quick, puts 3 in any 60 s, and a failed sign-in counts.
- Too many sign-ins in 60 s fail `sign_ins_under_limit`.
- A static check finds no sign-in outside the budget, and no source's sign-in whose
  cookies are not kept and shared.
- The source keeps the session only when its page comes, and only then are its
  cookies replaced.
- Only a source on the same database whose session ended takes another's cookies.
- A copy's page time is its first page on the kept cookies, with no sign-in in it.
- A copy that lost the session is signed in only after its deadline, has no page
  time, and never signs in when it never answered.
- A source that no longer keeps the session fails its pair before the fork.
- The source still serves on its kept cookies.

`tests/test_appdata.py` tests `guest/appdata.py` on a scratch folder, with the machine's
commands replaced: an empty machine, an unchanged install and an empty install folder
pass; an application user's temporary files (each entry of a tree, in `/tmp` and
`/var/tmp`; another user's pass), a database's shared memory segment and anything an
application user owns in `/dev/shm`, any core dump, and both application users' IDs (a
missing user is none) each count; CRIU's images count once; an entry in each folder
of subject data, CRIU's images, an entry beside an
install's own, and a file or link in place of an install folder each refuse; a file
written into an install's home after its window, a file changed in its built tree, a
change of the same size, a changed mode, a removed file and an install without a
manifest each refuse, and the manifest is kept outside the install, readable by root
only; a symbolic link or a hard link out of an install, and an install entry that is a
link, refuse, and links within an install pass; the install window's form passes
exactly `profile.json` and its source, and any other entry, a missing one, another
profile's folder, a folder that is a link and a link or hard link out of it refuse;
another run's folder refuses in every form, and the run's own passes only holding its
windows' records (the stage's output, the install window's record, another file, a
record that is a file, a link or a hard link, and a folder that is a link each refuse),
and the records it allows are the windows `run.sh` closes before the install's; each
kind of process, stage B's namespaces, an active stage unit, running and stopped
containers and a container list that cannot be read refuse; it prints counts only; and
`net.sh open` runs it in each form before the route opens, passes only its counts on and
refuses any other form.

`tests/fullrun.sh` runs stage B's path through `run.sh` against stand-ins: the VM made
under its own name, setup and the setup windows (the Neon setup's too, and a failed
Neon setup stated, its window closed and the stage still run; its keyed marker, which the
same files skip, a marker of any other name does not, and a changed `setup-neon.sh` or
Neon stack file sets up again), slice 1's code copied in with its hash
recorded, stage B's scrub (and not stage A's), the refusals when slice 1's code cannot
be read, has another hash or setup fails, an unknown fault, the four faults rejected,
`--servers` reaching the stage and `host.txt` and refused for a full run, for stage A
and with an unknown name, `--boot-diag` running quick, reaching the stage and `host.txt`
and kept out of `results/`, and refused for stage A, with `--servers` and with a fault,
`--restore-diag` running quick, reaching the stage and `host.txt`, copying the handler
and its sha256 into the VM and kept out of `results/`, and refused without
`MF_UFFD_HANDLER`, for a handler or a recorded sha256 that differ, for stage A, with
`--servers`, with `--boot-diag` and with a fault; the handler needed by every run with
`fc` or `fc_both` but the boot diagnostic, refused when it is missing or its sha256
differs, and not needed for `cold` and `criu` alone; the handler's sha256 reaching
`host.txt`;
and an interrupt that stops stage B's unit, runs its scrub
and then stops the VM. Its stand-ins for `lsof`, `ps`, `footprint`, `limactl list` and the census's
clock (perl's, 30 s per sample) prove the census: a sample before the VM starts, one
with every machine sample and one at the end, the run's VM found by its disk;
`host.txt` with the helper's SHA-256, the helper in the clean-tree count and its report,
naming no process; a full run rejected for others that are busy, a VM that appears,
the run's VM held by no process and `ps` failing; a VM that ends reported without
stopping or rejecting the run; a quick run recording the load without being rejected;
a change to the helper refusing a full stage B run; and stage A taking no census. Its
stand-ins for `vm_stat` and `limactl list`'s memory prove stage B's memory: the VM
created and started with 12 GiB and `host.txt` recording it, the host's free, inactive
and speculative memory and the run's floor, for a full run and a quick one; a full run
1 MB under 14000 MB free or inactive (however much is speculative), a quick one 1 MB
under 12000 MB free or inactive or 1 MB under 14000 MB with speculative, or a `vm_stat`
that fails, refusing stage B before anything starts; a full and a quick run exactly on
their floors passing them; a VM found running with other memory refused and left as found; and
stage A reading no host memory and keeping 8 GiB.

## Not covered

- The shared helper's snapshot and comparison are proved offline only against its
  stand-in guest; they run for real only in the VM. A change to the guest made by
  something other than apt and dpkg (a snap refresh, for example) is not seen.
- Stages C and D make their fresh copies by stage A's restore path, not by stage B's
  forks.
- Stage C's replays answer the application's clock and random reads through the
  preload library only (`LD_PRELOAD`), not slice 3's tracer: a read the library does
  not intercept stays real and shows as a difference. In the VM, node 22's
  `crypto.randomBytes`, `crypto.randomUUID` and `Math.random` differ between two
  replays of one recording, although the library answers each random read it sees from
  the recording. So the random control is not shown to make node's random output
  repeat.
- `control_one_process` counts the processes that open the library. A server that
  forks workers without `exec` shares the loaded library and opens nothing, so it
  counts as one process while its workers replay from shared log offsets; node does
  not fork without `exec`.
- Stage D logs in by the page's `fetch` of the profile's HTTP login, not through the
  form (stage A's step 10 covers the form). Requests of a page to other hosts fail
  with the route closed, in the live visits too, and Chromium's own background
  traffic is counted with everything else in the VM.
- Reading slice 4's harness from its commit (`git archive`, when its folder is
  missing) is run by no test: the offline full-run test gives the folder. The full
  runs of stages C and D read the harness from its folder.
- Quick runs are not made alone; their timings are provisional.
- The census's reading of the real `lsof`, `ps` and `limactl` on macOS is proved only by
  running it on the host; the tests use stand-ins with the same output and exits. It
  sees virtual machines run by Virtualization.framework only, not ones run by another
  hypervisor (QEMU's own, for example), and it measures their CPU time, not their disk
  or memory traffic.
- CRIU's dump and restore themselves (the process ID namespace, the bind mount in the
  restore's mount namespace, `--inherit-fd`, the network lock, the restored
  connections) are proved only by a run in the VM; the offline tests prove the
  commands and what is derived from their results. The same holds for Firecracker:
  the microVMs' boot from `guest/fc-init.sh`, the root filesystem `setup-b.sh` makes,
  the snapshot, its load in another folder and namespace, and the restored
  connections. And for Neon: `setup-neon.sh`, slice 1's stack on PostgreSQL 16, the
  load, the branches and their computes.
- Not every call of stage B is bounded. Stage A's phases that stage B runs as they are
  (the dump, the restores and the golden copy, among those it lists) query through
  `mf.Pg`, which has no bound; the static test sees calls of them, not the phase list
  that names them. CRIU's dump and restore, the Neon load's `pg_dump` and `pg_restore`,
  and the `docker` calls run with no timeout. A hung one holds the stage until the run
  is stopped.
- A statement count is what PostgreSQL executed for the application's role between
  two steps, read 300 ms after the response. Statements the server runs later
  (background work) land in the next step or nowhere.
- Two parts of the stage are proved only by a run in the VM: that the counters are
  read after the start check's probes and before the end check's (the order in
  `StageA.run`; the offline tests replace the probes), and the SQL that leaves date
  and time columns out of the second fingerprint (`TIME_COLUMNS`; the offline tests
  give the comparison its fingerprints).
- The VM's setup script (`guest/setup.sh`) is run only in the VM, while the VM does
  not carry its marker (`/var/lib/mf/setup-v2`), so once per VM; no offline test runs
  it.
- Two output files hold text that only the machines produce: `versions.txt` (the
  VM's software and version strings) and the host's model and processor lines in
  `host.txt`. No offline test puts them through the vocabulary check; a run does.
- Two kinds of output text are put through the vocabulary check by a run only: text
  written by a helper that `summary_md` calls (such as `fmt`), which the fixed-string
  test does not read and the line test (lines of `summary_md` only) does not cover;
  and keys that reach `samples.jsonl` through a dictionary a helper returns (the
  memory, comparison and outbound facts). A word there outside the vocabulary passes
  every offline test and rejects every run, so a quick run finds it.
- The leak check finds names, not content written without them (for example a
  number copied from a page). The vocabulary check limits output to the harness's
  own words, numbers and hashes; it cannot tell a number copied from a page from a
  measurement.
