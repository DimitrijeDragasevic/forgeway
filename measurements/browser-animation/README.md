# Browser animation

**Question.** Does a page with CSS `@keyframes` animations render identically, in its screenshot and its serialised page, on every run under Chromium's virtual time with frame control (`HeadlessExperimental.beginFrame`), when each frame's time is stepped from the navigation's first lifecycle event (`init`) or from the virtual-time base? And does that hold across separate browser processes, not only within one?

**Status.** One accepted full run (`results/`), of commit `d247a7f`. "Results" gives its figures and the conditions it was made under. The plan's `commit` variant was measured as `init`, because this build emits no `commit` lifecycle event. Whether `init` is Chromium's commit point is not verified, so the plan's question, whether stepping frames from the navigation commit renders identically, is unanswered.

## Results

The run is of commit `d247a7fe9b85a219ee6a6eaee8b1a3c09426902c`, with sources hash `42d8d7d2225cb41b1fdfa27108ddee9269d4263b69bcd10d556fdd9c047c4ac1` and no uncommitted changes (`source.txt`). It used Ubuntu 24.04.5 on Linux 6.8.0 aarch64, Node 22.11.0, Playwright 1.65.1 and `chrome-headless-shell` 159.0.8154.6 (`versions.txt`; `summary.json`, `build`). The VM's own run of the offline Node tests passed: checks 38, run-one 12, analyze and compare 15, 0 failures (`tests.txt`).

### Run conditions

- **Date and window.** 2026-11-27, 01:47:17 .. 01:48:58 host local time (`host-power.txt`). Host local time is UTC+1: `versions.txt` gives the VM's time zone as UTC offset +0100, and it is dated 2026-11-27T00:47:25Z, inside the window.
- **Commit.** The run recorded harness commit `d247a7f` (`source.txt`); the branch was later rebuilt only to reword a merge message, and commit `cba481658fce0b3c811c5bcfb6e367e44b3b953f` has the identical tree `d82f9f33a2b41c33047a2e8f43dff4f4e1530956`. The results come from the harness at the final's commit `d247a7f`, whose sources hash `results/source.txt` records as `42d8d7d2225cb41b1fdfa27108ddee9269d4263b69bcd10d556fdd9c047c4ac1`. Later commits changed the harness, so the results are of the run at `d247a7f` and not of today's tree. `1f01c90` makes `run.sh` mask the guest's automatic package jobs and reject a run whose guest packages changed, and `8aa0f18` counts and records the guest-quiet helper in the clean-tree check. `ab04279`, `3d08eb7`, `caf77f2`, `dc0292c`, `f40a800`, `06dea82`, `d8f0b1c`, `052e147`, `6adf7e2` and `93a014d` changed the `run.sh` header, how the leak check searches (a file that holds a NUL byte, and bytes rather than UTF-8 characters), the tests, and two checks that can reject a full run (`sample-gap`, `sampler-died`); they change which runs are accepted, not what a run measures. `c4721e2` is a census test. Others, `c3b0cf9`, `8ca33bf`, `95e5c47`, `6df8495` and `0d7e2f7` among them, touched only `results/` and this README. `git log cba4816..HEAD -- measurements/browser-animation` lists every commit since the final (`d247a7f` is not in this branch's history; `cba4816` is its rebuilt twin). The current sources hash therefore differs from the recorded one. The census helper's own hash, which `results/source.txt` records apart (`389e3222…`, `../lib/vm-census.sh` at `d247a7f`), no longer matches either: `f4502ce`, `4a5696b` and `9baf43c` changed how it takes a list of machines and disks, and `7804c60` and `e58351d` changed the memory it reports from `ps` RSS to each VM process's physical footprint, so a census memory figure of today's harness is not the one in `results/`.
- **Host.** Mac16,5 (Apple M4 Max, 36 GB memory), macOS 26.6.2, Lima 2.3.0. The VM `mf-browser-animation` is `vz` with 4 CPUs and 4 GiB (`host-info.txt`).
- **Power.** On `AC Power` at start and at end, 100%, charged (`host-power.txt`).
- **Sleep.** No Sleep entry in the window (`host-power.txt`, "host Sleep entries in the window").
- **Guest package jobs.** This run predates the masking of Ubuntu's automatic package units and the package-state check, so `host-power.txt` has no verdict. A later audit of the guest's logs found no package job or package change in the run's window: clean.
- **Machines.** 4 samples about every 30 s, at 01:47:24, 01:47:55, 01:48:26 and 01:48:56. Each shows only `mf-browser-animation` running (`host-power.txt`).
- **Census.** 6 samples, 0 failed, 01:47:17 to 01:48:58. The limit for the other VMs together is 0.25 core, averaged over each sample interval of at least 10 s. At the start there were 3 other VMs, started on 2026-11-13 (two) and 2026-11-18, and no VM was new since the start. The other VMs together used at most 0.095 core (01:47:55..01:48:26), with a mean of 0.094 core over 102 s. The verdict is `pass`. The run's own VM used 1.751 and 1.747 core in the two intervals that list it (`host-power.txt`). The gap check (`sample-gap`, 45 s), added after this run, would have accepted it: from the sampler's first census sample on, its longest interval was 32.5 s as the report joins them (01:48:26..01:48:58, which takes in the last interval, of 2 s). The check that the sampler was still running at the end (`sampler-died`) did not exist at this run, so whether it was is not recorded.
- **Not in `results/`, read by hand outside the run.**
  - Before the run, the host was on mains power from 01:42:01, checked every 15 s with `pmset -g batt`, and had been for 5 minutes at 01:47:01.
  - Host swap (`sysctl vm.swapusage`) was 20456.19M used of 21504.00M (about 95%) at 01:47:12, and the same at 01:49:05. It can bear only on the spread of the unstepped control, whose frame times come from Chromium's own clock. The stepped variants and `still` each gave one outcome in 100 runs.
  - The quick run before the full run (`.quick-results/`, not committed) was of commit `9735b51` (not in this branch's history; `178c2a1`, its rebuilt twin, has the identical tree), sources hash `61dfbf46…`, and it passed. The full run's sources hash is `42d8d7d2…`, because `d247a7f` changed `harness/checks.js`, which runs in the VM. The change is to how the init − base value is formatted, and its new test passed in the VM before the series (`tests.txt`: "an init − base that rounds to zero from below is reported as 0.000"). No quick run was made of `d247a7f`.
- **What the run exercised.** The full run is the only run of `d247a7f` in the VM. Its tests passed in the VM before the series, the new one among them (`tests.txt`), and the series passed every check (`checks.txt`).
- **Provisioning.** The VM had been provisioned before the run, so `vm/provision.sh` installed nothing in it. Its logging of the install steps to `~/provision.log` did not run. The leak check covers the output whatever provisioning printed.

### What the run measured

Each signal is given as runs identical to run 0 / size of the largest group / number of distinct outcomes, over 100 runs per cell.

| figure | value | source |
|---|---|---|
| cells, runs per cell, browser sessions | 6, 100, 600 (one per run) | `table.md`; `checks.txt` |
| failed runs | 0 in every cell (limit: at most 5 per cell) | `checks.txt` |
| checks | 34 `check ok`, 0 `CHECK FAILED` | `checks.txt` |
| `keyframes`, `unstepped`: screenshot, serialised page, both | 1 / 3 / 77, 100 / 100 / 1, 1 / 3 / 77 | `table.md` |
| `keyframes`, `unstepped`: screenshot groups by size | 4 of 3 runs, 15 of 2 runs, 58 of 1 run | `summary.json`, `cells[].stats.shot.groups` |
| `keyframes`, `init`: all three signals | 100 / 100 / 1 | `table.md` |
| `keyframes`, `base`: all three signals | 100 / 100 / 1 | `table.md` |
| `still`, each variant: all three signals | 100 / 100 / 1 | `table.md` |
| `keyframes` against the control: `init` and `base` | screenshot `tie`, serialised page `same`, both `tie` | `table.md`; `summary.json`, `againstControl` |
| `still` against the control: `init` and `base` | `same` for all three signals | `table.md`; `summary.json`, `againstControl` |
| `keyframes` screenshot, `init` against `base` | one outcome each, with different digests (`8f52bdf9…` and `e3cb571d…`) | `summary.json`, `cells[].stats.shot.groups` |
| `keyframes` serialised page | one digest (`681d451c…`) in all three variants | `summary.json`, `cells[].stats.dom.groups` |
| frames with damage, of 41 | `keyframes`, `init`: frames 1 to 13 and 41, in all 100 runs. `keyframes`, `base`: all 41, in all 100 runs. `keyframes`, `unstepped`: frames 1 to 3 and 41 in all 100 runs, frames 4 to 27 in 98 runs (frame 4) falling to 2 runs (frame 27), frames 28 to 40 in none. `still`, each variant: frames 1 and 41, in all 100 runs | `runs.jsonl`, `frames[].damage` |
| `keyframes` example screenshot: left edge of the `transform` and the `left` box | `init`: x ≈ 365 and 243, where the animations stand at about 1216 ms (364.8 and 243.2). `base`: x = 192 and 128, where they stand at 640 ms | `examples/keyframes-init/g1-size100-run000.png`; `examples/keyframes-base/g1-size100-run000.png` |
| `keyframes` diagnostics after the capture frame | `init`: timeline 1665.268 ms, each animation started at 16 and current 1649.268 ms. `base`: timeline 1680 ms, each animation started at 1040 and current 640 ms. The same in all 100 runs of each | `runs.jsonl`, `probe` |
| `still` | one screenshot (`cc6c02f3…`) and one serialised page (`820dd7a5…`) in all three variants | `summary.json`; `examples/still-*/` |
| init − base, each `init` cell | 0.000 ms in 100 runs (recorded, not limited) | `checks.txt`; `table.md` |
| the navigation's lifecycle events, all 600 runs | `init` at the base (0.000 ms), then `DOMContentLoaded`, `load`, `networkAlmostIdle` and `networkIdle` at base + 10.000 ms; no `commit` | `runs.jsonl`, `lifecycle` |

Both stepped variants gave one screenshot in 100 runs of the `keyframes` page, each from 100 browser sessions. The unstepped control gave 77 distinct screenshots in 100 runs.

`base` drew what its frame times give. Its capture frame's time puts the animations at 640 ms, the diagnostics report 640 ms, and the example screenshot shows the boxes at 640 ms. `init` is reproducible, but its frame times did not drive the page. With `init` at the base, its capture frame's time also puts the animations at 640 ms, so a page driven by its frame times would match `base`'s screenshot. It does not. Its screenshot shows the animations at about 1216 ms, neither the 640 ms its frame time gives nor the 1649.268 ms its diagnostics report. Its page had no damage on frames 14 to 40, so it stopped changing after frame 13. Frame 13 is issued at 1024 + 13 × 16 = 1232 ms of virtual time, which is 1216 ms after the animations' start at 16. That the screenshot shows frame 13's state at its virtual time is an inference that fits these figures; `results/` does not show it. Why the page followed virtual time rather than the frame times given, and why it stopped after frame 13, is not known. In every cell the serialised page was the same in all 100 runs, so here it told no runs apart. `still` gave one screenshot under every variant, so the screenshot method showed no variation of its own. This holds for one build on one VM in one boot ("What this does not cover").

## What is run

Two pages, served from the VM by `site/server.js` on `127.0.0.1:8765`:

- `keyframes`: four boxes, each with its own `@keyframes` animation of a different kind: `transform` (2 s, linear, infinite), `opacity` (1.5 s, ease-in-out, alternate, infinite), `left` (3 s, linear, infinite) and `background-color` (2.5 s, `steps(10)`, infinite). The page has no script.
- `still`: the same layout with nothing animated. It is the control for the screenshot method: a variant whose `still` runs differ is not measuring animation.

Each page is run in three variants. They differ only in the `frameTimeTicks` that `beginFrame` is given (`VARIANTS` in `harness/lib.js`):

| variant | frame k (1 to 41) is given |
|---|---|
| `unstepped` | no `frameTimeTicks`: Chromium takes the frame time from its own clock. This is the control. |
| `init` | init + k × 16 ms, where init is the timestamp of the navigation's `Page.lifecycleEvent` named `init`, its first lifecycle event. This build emits no event named `commit` ("What this does not cover"). |
| `base` | base + 1024 + k × 16 ms, where base is the `virtualTimeTicksBase` that `Emulation.setVirtualTimePolicy` returns. This is the virtual time at which the frame is issued. The anchor is the one `measurements/browser-determinism/` uses, but the schedule is this slice's (below: no frame during the navigation), so this is not that slice's condition. |

A cell is one page in one variant. A full run makes 100 runs per cell and a quick run 5, one run at a time.

## One run

Every run starts a browser process of its own (`runOne` in `harness/lib.js`):

1. Start `chrome-headless-shell` with `--deterministic-mode` through Playwright's `chromium.launchServer`, which gives the process id, and drive it through `chromium.connect`. Record the version the browser reports (`browser.version()`); a browser that reports none fails the run. The context has a fixed viewport (800 × 600, scale 1), time zone `UTC` and locale `en-US`.
2. Enable page lifecycle events and pause virtual time at a fixed epoch (2026-01-01 12:00 UTC); record the base it returns.
3. Navigate, then grant 64 budgets of 16 ms (1024 ms of virtual time) under `pauseIfNetworkFetchesPending`, with no frame issued. The page must then be `complete` and carry its own title, or the run fails.
4. Take the navigation's lifecycle events: those whose frame and loader are the ones `Page.navigate` returned. An `init` run without an `init` event fails here, before any frame, and names the events it saw.
5. Issue 41 frames, each after one more 16 ms budget, with `interval` 16. The 41st carries the PNG screenshot.
6. Serialise the page (`page.content()`), then read diagnostics: `document.timeline.currentTime`, `performance.now()` and each animation's start and current time. They are read after both signals, so they cannot change them, and they are not compared.
7. Close the browser and its server, whatever the outcome.

Every variant runs this same schedule of budgets and frames; only the `frameTimeTicks` differ. The record of a run holds its session, the browser version, the base, the `init` timestamp, the lifecycle events, the `frameTimeTicks` actually sent with each frame and whether `beginFrame` reported damage for it (`hasDamage`, as `frames[].damage`), the SHA-256 of the screenshot and of the serialised page, and the diagnostics; a failed run holds its error instead of the hashes.

## Sessions

A run's session is the browser process it ran in, named by the VM's boot id, the process id and the process start time (field 22 of `/proc/<pid>/stat`, read after the last `)` of the command name). A process id can be reused; with its start time and the boot it names one process. Two runs with the same process id and different start times are two sessions.

Equality must hold across separate browser processes, so each run starts its own and a run proves it: no two runs share a session, and every cell's successful runs come from at least 2 sessions. The groups of identical outcomes are formed over the runs of all those sessions, and `summary.json` lists every session key and, for each group, how many sessions it spans.

## What is compared

For each cell, the runs are grouped by the exact SHA-256 of the screenshot, of the serialised page, and of both together. Nothing is masked. A failed run is an outcome of its own. For each of the three signals, the run reports:

- how many runs are identical to run 0;
- the size of the largest group;
- the number of distinct outcomes.

It also reports, for each page and stepped variant, the largest group of each signal against the largest group of the `unstepped` control (`againstControl` in `summary.json`): `same` or `differs` when each side has one largest group; `tie` when a side has two or more groups of the largest size (among them a side whose every run is distinct), so that it has no largest group; `n/a` when a side has no successful run. It reports, for each cell, the offset init − base in ms with the number of runs that had it (`initOffsetMs` in `summary.json`, the last column of `table.md`).

## Checks

`harness/checks.js` writes one `check ok:` or `CHECK FAILED:` line per check to `checks.txt`, and any failed check fails the run:

- A full run has 100 runs per cell.
- Each page has its `unstepped` control, and at least one of its runs succeeded.
- There are no cells outside the series, and every cell holds runs 0 to N−1, each once.
- A cell has at most max(1, 5% of its runs) failed runs.
- Every successful run has a session; no two runs share one; every cell's successful runs come from at least 2 sessions.
- Every successful run reports a browser version, and all report the same one.
- Every successful run sent 41 frames numbered 1 to 41, each with the `frameTimeTicks` its variant defines (none for `unstepped`), and a successful `init` run has an `init` timestamp.
- For each `init` cell, a `check ok:` line reports init − base over its successful runs, in milliseconds to three decimals (a difference that rounds to zero is `0.000`, from either side). It is recorded, not limited: no value fails it.
- Each variant of the `still` page gives one screenshot and one serialised page. A difference in `keyframes` is the measurement, not a failed check.

## Outputs

An accepted run puts these files in `results/` (or `.quick-results/`):

- `table.md`: the build; one row per cell with its failed runs, its sessions, the three measures for each signal and the init − base offsets; then each stepped variant against the control.
- `summary.json`: per cell, the measures and every group with its digests, run count, member runs and session count; the comparison with the control; every session key; the build (`build`: the sources hash `run.sh` records in `source.txt`, the Node and Playwright versions, and the browser version the runs report from the browsers they launched, or null when they do not report one and the same).
- `runs.jsonl`: one line per run.
- `checks.txt` and `tests.txt` (the offline Node tests, run in the VM before the series).
- `versions.txt`: the OS, Node and Playwright versions, the VM's CPUs and memory, its time zone as a UTC offset only (not the zone's name), the browser binary every run launches (its path under the VM user's home, written `~/`), the sources hash, the constants and the variant definitions.
- `examples/<page>-<variant>/`: the screenshot and serialised page of the first run of each of the three largest groups, named with group size and run.
- `measure.log`, `host-info.txt`, `host-power.txt` and `source.txt`.

The raw files of every run stay in the VM until the next run.

## Comparing two series

`harness/compare.js --a DIR --b DIR --out comparison.md` compares two series by their `summary.json`: for each cell and signal, the largest groups (`same`, `differs`, `tie` or `n/a`, as against the control above) and whether the two sets of digests are the same. A difference is a finding, and the script exits 0. `comparison.md` also says whether the two series ran in different boots of the VM (the boot ids of their session keys): only then is it a comparison across boots. The script refuses, exits 1 and writes nothing when the two series were not made from the same build (sources hash, Node, Playwright or browser version, each named with both values) or one does not record its build, when they share a browser session (they are then not separate series), when one names no session, or when they do not cover the same cells with the same run counts.

This is how a later series is checked against `results/`. `run.sh` has no repeat mode: a later full run replaces `results/`, and the accepted one stays in git. For example:

```
mkdir -p /tmp/first
git show <commit>:measurements/browser-animation/results/summary.json > /tmp/first/summary.json
node measurements/browser-animation/harness/compare.js --a /tmp/first --b measurements/browser-animation/results --out /tmp/comparison.md
```

## How to run

```
measurements/browser-animation/run.sh --quick   # 5 runs per page per variant, output in .quick-results/ (git-ignored)
measurements/browser-animation/run.sh           # 100 runs per page per variant, output in results/
measurements/browser-animation/test/offline.sh  # the offline tests; no browser or VM is started
```

`run.sh` works as `measurements/browser-determinism/run.sh` does, without its repeat mode, on its own Lima VM `mf-browser-animation` (files under `~/ba` in the VM):

- It refuses to start on battery at or below 50%, and a full run refuses to start on battery at all (exit 4).
- A full run refuses to start while another `mf-*` machine is running or when the machines cannot be listed (exit 5). It samples the machines about every 30 seconds and is rejected if another one ran, a listing failed, or the sampler was no longer running at the end (`sampler-died`).
- Every run also takes a census of the Virtualization.framework virtual machines on the host, Colima's and Docker Desktop's included, with `../lib/vm-census.sh` (method, CPU limit and what it does not cover in `../lib/README.md`): before its machine starts, with each sample from the machine's start on, and at the end. Its anonymous report goes to `host-power.txt`. A full run whose first census sample fails refuses to start (exit 5), and a full run is rejected if a virtual machine appeared that was not there at the start, if the others together used more than the limit over a sample interval, if a census sample failed, or if two census samples from the sampler's first on were more than 45 s apart (`sample-gap`; the gap from the sample before the machine's create and start to the sampler's first is not counted). A quick run only records the census.
- A full run refuses to start with uncommitted changes in `site/`, `harness/`, `test/`, `vm/`, `run.sh`, `../lib/vm-census.sh`, `../lib/guest-quiet.sh` or `../lib/guest-quiet.py` (exit 2). These helpers are not in the sources hash; `source.txt` records their own SHA-256s. In the VM, `vm/measure.sh` refuses `RUNS` for a full run, and refuses to run outside Linux (exit 2).
- It holds `caffeinate -i` while it runs, and a run during which the host slept is rejected.
- Ubuntu's automatic package jobs are kept out of every run, a quick one too, with `../lib/guest-quiet.sh` (`../lib/README.md`, "guest-quiet"). Before `vm/provision.sh`, `apt-daily.timer`, `apt-daily-upgrade.timer` and `unattended-upgrades.service` are masked and a package job still running is waited out. A guest that cannot be quieted, or is not quiet just before `vm/measure.sh`, is not measured (`guest-not-quiet`). The guest's package state (dpkg's status, apt's history, the dpkg and unattended-upgrades logs, apt's periodic stamps and the units' runs) is taken just before `vm/measure.sh` and compared just after it. A state that changed or could not be read rejects the run (`guest-changed`), and `host-power.txt` records the verdict.
- A run whose output holds one of these patterns is rejected (`leak`): 1 the host user (`id -un`), 2 the host (`scutil --get LocalHostName`), 3 `/Users/`, 4 `/home/`, 5 the host's time zone (`readlink /etc/localtime` after `zoneinfo/`), its city alone, and the city with spaces for underscores. Patterns 1, 2 and 5 ignore case. A zone that names no place (under `Etc/`, or without a `/`, such as `UTC`) adds no pattern 5. Every file of the output is searched as text and byte by byte (in the C locale, so a byte that is not valid UTF-8 hides no match after it on its line; the patterns are ASCII, and ignoring case means ASCII case), a file that holds a NUL byte among them, except PNG images (known by their signature, not their name): they are the screenshots, the output's only binary files, and their compressed pixels could spell a short pattern by chance. The run's messages name the file and the pattern's number, never the text matched. A pattern that cannot be read, a file list that cannot be made or a search that fails rejects the run as `leak-check-failed`.
- It creates the VM if it is missing and provisions it with `vm/provision.sh` (Node 22.11.0, Playwright 1.65.1, `chrome-headless-shell` only), which downloads once. The installers' output stays in the VM in `~/provision.log`; a failed step prints its end. It copies in the files git lists with `vm/sync.sh`, runs `vm/measure.sh`, copies the output out, and stops a VM it had to start.
- An interrupted run exits 130, 143 or 129 and leaves the destination unchanged; a run that did not end leaves `.staging/`, and the next call refuses (exit 6) and says what to do.

**Acceptance.** Output is collected in `.staging/`. A run is accepted only when every step and every check passed, the host did not sleep, the guest was quiet and its package state unchanged, the output names no user, host, time zone or home directory and, for a full run, no other machine ran, the sampler ran to the end, and the census passed with no gap over 45 s. An accepted run replaces the destination through the `.accepting` journal and `.replaced/`. Any other run goes to `.rejected/<time>-<reason>/` (git-ignored), with the reason `checks-failed`, `step-failed` (a failed offline test among them), `guest-not-quiet`, `guest-changed`, `copy-failed`, `host-slept`, `leak`, `leak-check-failed`, `not-alone`, `sample-failed`, `sampler-died`, `new-vm`, `other-vm-cpu`, `census-failed`, `sample-gap` or `replacement-in-progress`, and `run.sh` exits 3.

## Tests

`test/offline.sh` runs the following and exits 1 if any fails. `--node` runs the Node tests only, as `vm/measure.sh` does.

- `test/checks.js`: each check catches its bad case in a made-up series (`test/made-up.js`), among them a cell whose outcomes come from one session, and two runs that share a process id but not a start time counting as two sessions; the session key read from a stand-in `/proc`; runs of two browser versions, or a successful run without one.
- `test/run-one.js`: the driver against a stand-in browser and CDP session: the `frameTimeTicks` of each variant, one schedule for all variants with no frame during navigation, the `init` event of the navigation's own loader and main frame (each other lifecycle event at a timestamp of its own, so an anchor on load, an earlier loader's `init` or a subframe's gives another value), the browser version read from the launched browser, the failures, and the browser closed in every case.
- `test/analyze-compare.js`: `analyze.js` end to end on made-up files, including the build it requires and ties for the largest group, and each refusal and finding of `compare.js`, including a different build and the boots line.
- `test/pipe-guard.sh`: no shell script of the slice pipes a command into `grep -q`. Under `pipefail` the writer can die of SIGPIPE once `grep -q` has matched and left, and the pipeline then fails. The guard first proves it flags the bad forms and passes the safe ones.
- `test/run-sim.sh`: `run.sh` against stand-ins for `limactl`, `pmset`, `caffeinate`, `ps`, `lsof`, `footprint`, the census helper's clock (`perl`), `id`, `scutil` and `readlink`: acceptance, rejections (the census's among them, a host sleep logged in more entries than a pipe holds, each of the five leak patterns with the zone's name, its city and its city with spaces, a leak in a text file that holds a NUL byte, a leak after a byte that is not valid UTF-8 under a UTF-8 locale, a leak pattern that cannot be read, census samples further apart than allowed, and a sampler that died), the gap from the sample before the machine's start to the sampler's first not counted as one, a PNG image whose bytes spell a leak pattern accepted, the `versions.txt` that the real `vm/measure.sh` writes, in a stand-in VM whose time zone is the host's (in `/etc/timezone`, `/etc/localtime` and `timedatectl`), accepted under a zone with a place and under `Etc/UTC`, refusals, interrupts (after which no process of the run is left, a census sample in progress included), the sync file list, the sources hash passed to `vm/measure.sh`, and guest-quiet against the guest stand-ins of `../lib/guest-quiet-standins/` (the units masked before provisioning and the state read before and after `vm/measure.sh`; a package change under a full and a quick run rejected; a guest whose units cannot be masked not measured).
- `../lib/test-vm-census.sh` and `../lib/test-guest-quiet.py`: the tests of the census and guest-quiet helpers `run.sh` uses, so that a change to a helper that breaks them fails this slice's tests too.

## What this does not cover

- This build (159.0.8154.6) emits no `Page.lifecycleEvent` named `commit` for the navigation under paused virtual time. In each of the full run's 600 runs, the navigation's loader gave `init`, `DOMContentLoaded`, `load`, `networkAlmostIdle` and `networkIdle` (`results/runs.jsonl`). The variant therefore anchors on the navigation's first lifecycle event, `init`. Whether `init` is Chromium's commit point is not verified.
- In the full run, `init` fell at the base, to 0.000 ms, in every run. So `init` frame k was given base + k × 16 ms. It got the same frames at the same virtual times as `base`, with frame times 1024 ms behind the virtual time at which each is issued. Its screenshot is at neither its capture frame's time nor its diagnostics' time, and its page stopped changing after frame 13 (Results). So the full run does not answer the plan's question, whether frames stepped from the navigation's commit render identically: `init` is not shown to be the commit point, it fell at the base, and its frame times did not drive the page.
- One machine, a Lima `vz` guest with software rendering, and one `chrome-headless-shell` build on arm64 Linux. Other builds, GPUs and machines are not tested.
- Two pages: CSS `@keyframes` on four properties, one capture frame, 656 ms of virtual time after the 1024 ms granted for load. CSS transitions, the Web Animations API, `requestAnimationFrame`, video, canvas, images and fonts are not tested.
- Whether the lifecycle timestamps are on the same virtual clock as `virtualTimeTicksBase` and the `frameTimeTicks` sent is not verified. The init − base offset in `checks.txt` and `summary.json` shows what each run saw; no value fails a check.
- `base` takes the anchor of `measurements/browser-determinism/` but not its frame schedule, so its results say nothing about that slice's condition.
- That slice's request-order and console signals are not compared here; neither page has a script or a subresource.
- All sessions of a series run in one boot of one VM. Equality across boots is shown only by `compare.js` on two series whose `comparison.md` says they ran in different boots.
- The census and the `mf-*` listing are read once before the machine's create and start, then from its start on, where the measurement starts. A virtual machine that appears during the create and start and is still there at the first sample after it rejects a full run as new (`new-vm`); one that both appears and ends within that window is seen by neither. From the start on, one that appears and ends between two census samples, at most 45 s apart, is seen by neither.
- The masking of the guest's package units and the package-state readings run only in the VM; the offline tests cover the decisions `run.sh` makes from them, with stand-ins. A change made by something other than apt and dpkg (a snap, for one) is not seen.
- There is no repeat mode in `run.sh`; a later series is checked against `results/` with `compare.js`, by hand.
- The diagnostics (timeline, `performance.now()`, animation times) and the damage of each frame are recorded, not checked or compared. A cause of any difference is stated only where a saved result shows it; the `init` screenshot's time is an inference (Results).
