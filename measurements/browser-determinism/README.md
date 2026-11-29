# Browser determinism

**Question.** Does a browser produce the same result on every run of the same page, and which controls are needed to make it do so?

**Status.** One accepted full run (`results/`) and its accepted repeat (`results/repeat/`), both of commit `5dfca3e`. "Results" gives their figures and the conditions they were made under.

## Results

Both runs are of commit `5dfca3ea169ebf3a35abc136f4e02a6281b310b7` with sources hash `07b65140dd1605eb3117a249d365e19ccf4f1bf112381503cacf2a8501062cee` (`source.txt` of each run). The results come from the harness at the final's commit `5dfca3e`, whose sources hash `results/source.txt` records as `07b65140dd1605eb3117a249d365e19ccf4f1bf112381503cacf2a8501062cee`. Later commits changed no measured behaviour. Among them, `417c17e` and `5c2a658` changed only pipe handling and shellcheck warnings in the scripts and added `test/pipe_guard.py` (the `host-slept` check in `run.sh` gives the same verdict, "not slept", on `results/host-power.txt` and `results/repeat/host-power.txt`), and `a84ca8c` changed a comment in `harness/analyze.js`; others edited only `results/` and this README. `git log 5dfca3e..HEAD -- measurements/browser-determinism` lists every commit since the final. The sources hash of the current tree therefore differs from the recorded one. Versions are in `versions.txt`: Ubuntu 24.04.5 on Linux 6.8 aarch64, Node 22.11.0, Playwright 1.65.1, both Chromium builds 159.0.8154.6. Times are host local time (UTC+1), on 2026-11-25.

| run | window (`source.txt`) | files |
|---|---|---|
| first run | 01:24:37 .. 04:02:55 | `results/` |
| repeat | 14:02:39 .. 16:42:40 | `results/repeat/`; it replays the first run's recordings, checked against `har-hash.json` (`repeat/comparison.md`) |

### Run conditions

Neither run had the host to itself or on mains power from start to end. The power source at start and end and the machine samples are in each run's `host-power.txt`; the rest was read from `pmset -g log` on the day of the runs:

```
pmset -g log | awk '$1" "$2 >= "2026-11-25 01:24:37" && $1" "$2 <= "2026-11-25 04:02:55"' > window.txt   # the repeat: 14:02:39 .. 16:42:40
awk '$4=="Sleep" || $4=="Wake" || $4=="DarkWake"' window.txt                  # host sleep and wake entries
grep -E 'Using (Batt|AC)' window.txt                                           # power source, as marked in assertion summaries
grep 'NoDisplaySleepAssertion' window.txt | grep 'Google Chrome'               # Chrome video wake locks (Created / Released)
```

- **First run.** It started on AC power (100%, charged) and was on battery from 02:52:58 (the first `Using Batt` line in the window) to its end (89%, discharging, `host-power.txt`). The host was in use: Chrome held video wake locks at 01:31:52–01:34:35, 02:33:32–02:33:53, 02:38:52–02:41:20 and 02:44:25–02:44:31. No Sleep, Wake or DarkWake entry in the window. 314 machine samples, at most 31 s apart: the first, taken before the VM had started, shows no machine running, and the other 313 show only `mf-browser-determinism`. Two Colima VMs and Docker Desktop's VM, started days before the run and not restarted, were also running; the run's check covered only `mf-*` machines, and their load was not recorded.
- **Repeat.** It started on AC power (94%, charging) and ended on AC power (100%, charged, `host-power.txt`). `pmset -g log` marks AC at 15:51:51, battery at 15:57:54 and AC again at 15:58:13, so the host was on battery for a short interval that began between 15:51:51 and 15:57:54 and ended by 15:58:13. The host was in use: Chrome held video wake locks at 14:00:12–14:08:10 (taken before the run started, so the window shows only its release), 14:25:30–14:33:59, 14:35:00–14:45:35 and 15:16:11–15:16:42. No Sleep, Wake or DarkWake entry in the window. 318 machine samples, at most 31 s apart: the first shows no machine running, and the other 317 show only `mf-browser-determinism`. Two Colima VMs and Docker Desktop's VM, started days before the run and not restarted, were also running; the run's check covered only `mf-*` machines, and their load was not recorded.
- **Guest package jobs.** Both runs predate the masking of Ubuntu's automatic package jobs and the check of the guest's package state (see "How to run"), so their `host-power.txt` holds no guest verdict. A later read of the guest's apt logs, apt periodic stamps and dpkg log found the first run qualified: at about 01:19 UTC (02:19 host time) apt-daily refreshed the package lists and downloaded upgrades, and changed no package. It found the repeat void as a run on a fixed guest: from 13:44:52 to 13:45:17 UTC (14:44:52 to 14:45:17 host time) apt-daily-upgrade ran unattended-upgrade, which upgraded 9 packages, installed 6 (kernel 6.8.0-151) and removed 6 (kernel 6.8.0-147), 21 package changes about 42 minutes into the repeat. Its figures after that time come from a guest whose packages differ from the first run's.

### What the runs measured

Each cell is runs identical to run 0 / largest group / distinct outcomes, over 100 runs. "first → repeat" is given where the two runs differ.

| figure | first run | repeat | source (in each run's directory) |
|---|---|---|---|
| cells, runs per cell, failed runs | 235, 100, 0 | 235, 100, 0 | `checks.txt`; `table.md`, main table |
| `analyze.js` checks | 502 ok, 0 failed, 0 notes | 502 ok, 0 failed, 0 notes | `checks.txt` |
| release-gap checks before the long cells | 9 ok, 0 failed | 9 ok, 0 failed | `controls-checks.txt` |
| cells left out after the tryout | `app` r3 (R+X) in modes 4v, 4 and 5: every try stalled on `learn.json`; R+X was 1 of 40 live visits | the same 3 | `checks.txt`; `table.md`, "Cells left out of the long runs" |
| tried cells, of them tried twice | 414, 0 | 414, 0 | `table.md`, "Cells left out of the long runs" |
| order series in 4v, 4 and 5 | every try stalled only for `app`'s single R+X order; every try passed for every other order (`app`: 6 none and 31 R; `slow`: 40; the other pages: 1 each) | the same | `table.md`, "Order series" |
| distinct recorded orders of 40 live visits | `static`, `timers`, `random` 1; `slow` 40; `app` 38 (visits: none 6, R 33, X 0, R+X 1) | the first run's recordings | `har/recordings.md` |
| `static`, every mode, all four | 100 / 100 / 1 | the same | `table.md`, main table |
| `timers`, all four: mode 4; modes 5 and 5h | 100 / 100 / 1; 99 / 99 / 2 and 98 / 98 / 2 | 100 / 100 / 1; 100 / 100 / 1 and 100 / 100 / 1 | `table.md`, main table |
| `timers`, screenshot: modes 3h, 3, 3s, 4v | 7 / 10 / 24, 2 / 9 / 23, 12 / 13 / 14, 9 / 23 / 16 | 14 / 23 / 16, 22 / 22 / 16, 16 / 22 / 11, 14 / 15 / 28 | `table.md`, main table |
| `random`, all four: modes 3h, 3, 3s, 5, 5h | 100 / 100 / 1 | the same | `table.md`, main table |
| `random`, all four: modes 4v, 4f, 4 (no injected random) | 1 / 1 / 100 | the same | `table.md`, main table |
| `slow`, all four, recordings with one outcome in every run: modes 2o, 2ot, 3, 2os, 3s, 4v, 4f, 4, 5 | 8 of 8 | the same | `table.md`, "Spread over recordings" |
| `slow`, all four, largest group over 8 recordings: modes 2, 3h, 5h (Playwright's HAR replay) | 68–88, 74–88, 75–86 | 76–91, 73–87, 76–90 | `table.md`, "Spread over recordings" |
| `app`, all four, recordings with one outcome in every run: modes 4v, 4, 5; mode 5h | 7 of 7 (r3 left out); 8 of 8 | the same | `table.md`, "Spread over recordings" |
| `app`, request order, no controls: modes 1, 1s | 53 / 53 / 2, 60 / 60 / 2 | 60 / 60 / 2, 70 / 70 / 2 | `table.md`, main table |
| `app`, request order, largest group over 8 recordings: modes 3h, 3, 3s | 65–80, 52–99, 56–95 | 61–71, 50–98, 57–98 | `table.md`, "Spread over recordings" |
| `app`, serialised page, modes without an injected clock or virtual time (1, 2, 2o, 2ot, 1s, 2os, 4f) | 1 / 1 / 100 in every cell | the same | `table.md`, main table and "Spread over recordings" |

- The two values of `app`'s request order with no controls differ in where the request for `bg.png` falls against the request for `learn.json` (`examples/app-1s-live/requests/g2-vs-g1.diff`, first run).
- In the first run, `app`'s console took a second value in two cells (1s live and 2 r1, 99 / 99 / 2 each); in both, the one differing run logged Chromium's line `info: Autofocus processing was blocked because a document already has a focused element.` (`examples/app-1s-live/console/g2-vs-g1.diff`, `examples/app-2-r1/console/g2-vs-g1.diff`). The repeat's examples are not committed.

### Controls

From `controls.json` of each run; "first / repeat" where the two differ.

| control | full build | shell build |
|---|---|---|
| `page.clock` `install(T)` then `pauseAt(T+100)` at once: `performance.now()` at load, 5 launches | 2, 1, 1, 1, 1 / 1, 0, 1, 1, 1 | 1, 2, 1, 1, 1 / 3, 1, 0, 1, 1 |
| `install(T)`, 50 ms of host time, `pauseAt(T+100)`: `performance.now()` at load | 51 / 52 | 56 / 55 |
| `pauseAt(T)` alone: `performance.now()` and `Date.now() - T`, 5 launches | 0/0 in every launch | 0/0 in every launch |
| `routeFromHAR` and the ordered replay on `static` | title `static`, no replay failure | the same |
| favicon under `routeFromHAR`: server hits / `request` event / `page.route` | 0 / 0 / 0 | 0 / 0 / 0 |
| virtual time, no frame control, 1024 virtual ms on `timers` | `complete`, 10 intervals, 3 frames | `complete`, 10 intervals, 2 frames |
| virtual time paused, no frame control: `page.screenshot()`; unforced click | returns; lands | returns; lands |
| `HeadlessExperimental.beginFrame` with a screenshot | not found, with every flag set tried | works only with `--enable-begin-frame-control` and `--run-all-compositor-stages-before-draw` together, or `--deterministic-mode`; refused otherwise |
| `page.screenshot()` | returns with every flag set tried | does not return in 10 s whenever `--enable-begin-frame-control` is set (alone, with the other flag, or through `--deterministic-mode`) |
| unforced click under `--deterministic-mode`: frames every 16 ms of real time; virtual time with frames only between actions | lands; `beginFrame` not found | lands; `page.click` times out after 5000 ms |
| `--js-flags=--random-seed=42`, 3 launches: `Math.random()`; `crypto.getRandomValues()` | the same value in all 3; a different value in each | the same value in all 3; a different value in each |
| `app`, `bg.png` answered third, virtual time with frame control: one total order; separate orders | — | 10 of 10 stalled on `bg.png`; 0 of 10 stalled |
| `app`, `learn.json` answered right after `base.js`: modes 2os, 4v, 4 | — | 0, 10 and 10 of 10 stalled, the stalls on `learn.json` |
| `app` recorded 5 times under virtual time without frame control | — | every recording class R; 0 of 45 replays in 4v, 4 and 5 stalled |

Release-gap series on `slow`, runs consumed in release order out of 200, first / repeat (`versions.txt`, "release gap series"; `controls.json`, `gapSeries`). Every run was released in recorded order and none failed; at 5, 10 and 20 ms every series in both runs had 200.

| build | recording | 0 ms | 1 ms | 2 ms |
|---|---|---|---|---|
| full | `r1` | 199 / 196 | 200 / 200 | 200 / 200 |
| full | made-up | 186 / 188 | 197 / 197 | 200 / 200 |
| shell | `r1` | 198 / 198 | 200 / 200 | 200 / 199 |
| shell | made-up | 195 / 186 | 199 / 199 | 200 / 200 |

### Run against repeat

`repeat/comparison.md` compares the two runs cell by cell on the three measures: of 235 cells, 148 have all three measures the same on every signal, and 965 of 1175 cell signals are the same. The cells left out after the tryout are the same three in both runs (`app` 4v r3, 4 r3, 5 r3), and the order series is the same (`table.md`, "Order series", of each run). Checks, release-gap checks and failed runs are as in the table above.

Cells with one outcome in every run, counted per signal from each run's `summary.json` (distinct outcomes 1, no failed run):

| signal | in both runs | first run only | repeat only | in neither |
|---|---|---|---|---|
| screenshot | 187 | 0 | 2 (`timers` 5, 5h) | 46 |
| serialised page | 148 | 0 | 2 (`timers` 5, 5h) | 85 |
| request order | 151 | 0 | 1 (`app` 2ot r2: 98 / 98 / 2 → 100 / 100 / 1) | 83 |
| console | 194 | 4 (`app` 2 r2, 2 r3, 3h r1; `timers` 4f) | 2 (`app` 1s live, 2 r1) | 35 |
| all four | 121 | 0 | 2 (`timers` 5, 5h) | 112 |

Every console cell that changed between one and two outcomes did so by one or two runs of 100 (99 / 99 / 2 or 98 / 98 / 2 in the other run, `repeat/comparison.md`).

### Which figures depend on host speed

The figures that changed between the runs come from cells where real time decides an order or a frame: `slow` under Playwright's HAR replay (modes 2, 3h, 5h, which answer at once, so arrival order follows the host) and with no controls; `app`'s request order in every mode with real-time scripts (1, 1s, 2, 2o, 2ot, 3h, 3, 2os, 3s, 4f); `timers`' screenshot in 3h, 3, 3s (the Playwright clock advanced in slices with real waits between them) and in 4v; the release-gap series at 0 to 2 ms; and the clock rows that include host time. These are figures for this host under the conditions above, not constants of the controls. The 100 / 100 / 1 cells under the ordered replay with injected or virtual time (`slow` in 2o, 2ot, 3, 2os, 3s, 4v, 4f, 4, 5; `app` in 4v, 4, 5 and 5h; `random` in 3h, 3, 3s, 5 and 5h; `timers` 4) were 100 / 100 / 1 in both runs, with the exceptions in the table above. The three left-out cells were judged after the ordered replay's bounded wait of 5000 ms of real time and were the same in both runs.

## What is run

Everything runs in the Lima VM `mf-browser-determinism` (Ubuntu 24.04 arm64, `vz`, 4 CPUs, 4 GB, no mounts). `site/server.js` serves the pages, the font, the application and the API inside the VM, and no run touches the outside network. The versions of Node, Playwright, both Chromium builds, pngjs, the font and the application are pinned in `vm/provision.sh` and recorded by each run in `versions.txt`. The host is recorded in `host-info.txt`. `host-power.txt` records the run's start and end time, the power source at both, the state of every Lima machine (`limactl list`) at the start and at the end, the running machines sampled about every 30 seconds in between, and the host's `Sleep` entries in the window. `source.txt` records the commit, any uncommitted change to the measured sources, and one hash over the measured sources: the files that `vm/sync.sh --list` names (the files git lists under `site/`, `harness/`, `test/` and `vm/`, tracked or untracked, never ignored ones) and `run.sh`.

Every browser context, in every mode and in the recording, uses viewport 800x600, scale factor 1, time zone `UTC` and locale `en-US` (`harness/lib.js`, `CONTEXT`). Each run is a fresh browser process and a fresh context. Runs are interleaved (run 0 of every cell, then run 1, and so on), two at a time, so that machine load reaches every combination alike.

**Pages** (`site/`):

| page | what it does | signals it is built to vary in with no controls |
|---|---|---|
| `static` | web font (Inter 400), gradients, shadows, SVG | none |
| `timers` | `setInterval` counter showing `new Date()`, a `setTimeout` chain that logs, a `requestAnimationFrame` animation, a CSS animation | screenshot, serialised page |
| `random` | `Math.random`, `Date.now`, `new Date`, `performance.now`, `crypto.randomUUID`, `crypto.getRandomValues`, a formatted time with its zone, a canvas drawn from `Math.random` | screenshot, serialised page, console |
| `slow` | 8 requests sent together. The server answers each after a random delay of up to 120 ms, with a random nonce. On each arrival the page appends an item and sends a follow-up request at once, so the page, request and console order follow arrival order. The page itself draws no random numbers and sets no timers | serialised page, request order, console |
| `app` | the real application: TodoMVC `examples/vanillajs` from the npm package `todomvc`, with the package's `learn.json`, which the example requests to draw its sidebar. The flow adds three todos, toggles the second, double-clicks the third and renames it, then filters Active and then All. The application's ids come from `new Date().getTime()` | serialised page, request order |

The last column is `PAGES.varies` in `harness/lib.js`. A full run checks it; a quick run notes where it did not hold (see "Checks").

## Modes

Each mode is its base plus one stated change. The short label is only a column key in `table.md`. Flags are the only Chromium command-line flags the harness adds; every mode also has Playwright's default launch flags. The definitions are in `harness/lib.js`, `MODES`.

| key | mode, in words | base | what it adds to its base | flags added |
|---|---|---|---|---|
| 1 | full Chromium build, no controls | — | Chromium, full build in new headless mode, launched with Playwright's default launch flags | none |
| 2 | full build, Playwright's HAR replay | 1 | every request answered by Playwright's `routeFromHAR` | none |
| 2o | full build, ordered replay | 1 | every request answered by the ordered replay | none |
| 2ot | full build, ordered replay in one total order | 2o | renderer-made answers (image, font, media) are kept in the one recorded order too; answers are ordered, requests are not (see Replay) | none |
| 3h | full build, HAR replay, injected clock and random | 2 | Playwright's `page.clock` and the injected random sources | none |
| 3 | full build, ordered replay, injected clock and random | 2o | Playwright's `page.clock` and the injected random sources | none |
| 1s | shell build, no controls | 1 | `chrome-headless-shell` instead of the full build | none |
| 2os | shell build, ordered replay | 1s | the ordered replay | none |
| 3s | shell build, ordered replay, injected clock and random | 2os | Playwright's `page.clock` and the injected random sources | none |
| 4v | shell build, ordered replay, virtual time | 2os | Chromium virtual time, without frame control | none |
| 4f | shell build, ordered replay, frame control | 2os | frame control, with frames issued every 16 ms of real time, without virtual time | `--deterministic-mode` |
| 4 | shell build, ordered replay, virtual time and frame control | 2os | virtual time and frame control together | `--deterministic-mode` |
| 5 | mode 4 with injected random | 4 | the injected random sources; the clock stays with virtual time | `--deterministic-mode` |
| 5h | mode 5 with Playwright's HAR replay | 5 | Playwright's `routeFromHAR` instead of the ordered replay | `--deterministic-mode` |

**`--deterministic-mode`.** In Chromium's headless layer this flag appends six flags: `--enable-begin-frame-control`, `--run-all-compositor-stages-before-draw`, `--disable-new-content-rendering-timeout`, `--disable-image-animation-resync`, `--disable-threaded-animation` and `--disable-checker-imaging`. It cannot be combined with `--site-per-process`. The source is `headless/lib/browser/command_line_handler.cc`, `HandleDeterministicModeSwitch`, at tag 159.0.8154.6. The controls table tries `--enable-begin-frame-control` and `--run-all-compositor-stages-before-draw` alone, both together and `--deterministic-mode`.

**Injected random sources.** An init script replaces `Math.random`, `crypto.getRandomValues` (every byte of the array) and `crypto.randomUUID` with one seeded generator. The script is `INJECT` in `harness/lib.js`. The V8 flag `--js-flags=--random-seed` is not used in any mode. The controls table measures what that flag fixes: it has one row for `Math.random` and one for `crypto.getRandomValues`, each over three launches.

## Replay

### Recordings

The recording is an input of the measurement, and it is recorded, kept and measured like one. At the start of a full run, `harness/record-har.js` records 40 live visits per page (5 in a quick run), one at a time and interleaved, with the full build, no controls and the same flow as the runs. Two features of a visit's recorded order change what a replay can do (`FEATURES` in `harness/recordings.js`):

- **R**: a renderer-made answer (image, font, media) was recorded before a page-made answer.
- **X**: a `fetch` or XHR answer was recorded before a script answer.

A recorded order's **class** is the features it has: none, R, X or R+X. Each distinct recorded order of a page is one recording, named `r1`, `r2`, … and stored as the first visit that had it. Most visits of `app` may each have an order of their own, so `r1` is not a typical visit: it is the order seen most often, which can be a handful of the 40.

The recordings that the long cells replay are chosen by one rule (`choose` in `harness/recordings.js`): `r1` is the most frequent order (a tie goes to the order seen first); then, for each class that occurred and is not yet covered, in the order none, R, X, R+X, that class's most frequent order; then the next most frequent orders, until 8 are chosen (`SPREAD`) or none is left. So a page's long cells replay exactly min(8, its number of distinct orders) recordings (the classes add at most three after `r1`), every class that occurred is among them, and a class that did not occur is stated as missing. Modes 4v, 4 and 5 measure fewer of them when the tryout left a cell out (see "Virtual time and the recorded order"). Every replay mode runs one long cell per page, mode and chosen recording; modes 1 and 1s have the recording `live`.

`har/` holds every distinct order (`<page>/r1.har`, `r2.har`, …), `recordings.json` (the whole series: the visits per class, every distinct order with its count, class and visits, the chosen recordings and the missing classes) and `recordings.md` (the same as a table per page, saying which orders the long cells replay; its rows are in frequency order, so the names are not in sequence). All of it is committed with the results; the visits that repeat an order stay in the VM. `har-hash.json` holds the SHA-256 of each file of `har/` and one over them all; a repeat checks its recordings against it.

A cell's figures belong to its recording, not to its mode: `table.md` names each cell's recording with its class, for example `r2 (X)`, and its spread section gives, per page, replay mode and signal, how many of the recordings gave one outcome in every run and the smallest and largest size of the largest group over them. It has a row only where at least two recordings were measured, and it counts only measured recordings: the recordings the tryout left out are not counted, and their number is given in brackets. What decides how a page's requests split into orders, on `app` in particular, is not known; the series records how often each order occurred, not why.

### How a recording is replayed

- **Playwright's HAR replay** (modes 2, 3h, 5h): `page.routeFromHAR` with `notFound: 'abort'`. It answers at once and ignores the recorded durations.
- **Ordered replay** (modes 2o, 2ot, 3, 2os, 3s, 4v, 4f, 4, 5): `orderedReplay` in `harness/lib.js`.
  - **Recorded order** is the order in which the recording received the answers: the order of Playwright's `response` events during the recording visit. `harness/record-har.js` stores each entry's position in that order in the HAR as `_arrival`, and the replay refuses a recording without it. The same definition applies in every mode that uses the ordered replay. Playwright's `requestfinished` event is not used; nothing committed here measures how it would order the answers.
  - Recorded order is kept separately for two kinds of answer. **Renderer-made** answers are those whose recorded resource type (Playwright's `_resourceType` in the HAR) is `image`, `font` or `media` (`RENDERER_TYPES`). On the pages here these are the web font and the CSS background `bg.png`, which Chromium requests during style and layout; an `<img>` or media element would be requested when the parser reaches it, and no page here has one. Every other answer is **page-made**: the document, stylesheets, scripts, `fetch` and XHR.
  - Each request is matched to the first unused recorded entry with the same method and URL.
  - A page-made answer becomes releasable once two things hold: its recorded duration has passed since the page sent the request, and every page-made entry earlier in recorded order has been released. If the page sends requests in a different order from the recording, the answers still go out in recorded order, and an answer waits for the requests recorded before it.
  - A renderer-made answer becomes releasable once its recorded duration has passed and every earlier-recorded renderer-made answer whose request has been sent has been released. It never waits for a request that has not been sent, and it is not held for page-made requests. Two renderer-made answers pending at the same time are thus released in recorded order, whatever their delays.
  - **One answer at a time.** Releasable answers go out one by one through a single lane: each `fulfill` is awaited, and then 5 ms of host time pass (`RELEASE_GAP_MS`) before the next one goes out. When a page-made and a renderer-made answer are releasable at once, the one earlier in recorded order goes first. Order is enforced by this spacing in host time, not by an acknowledgement from the renderer: nothing tells the replay that the page has consumed an answer. A loaded host may need a larger gap; the controls series below measures the gap on this host in every full run, and `analyze.js` fails the run if the chosen gap did not hold there.
  - Mode 2ot keeps every answer, renderer-made ones included, in the one recorded order. It orders answers, not requests: the browser still sends its requests in whatever order it reaches them. On `app`, the request order with no controls varies in where the request for `bg.png` (made during layout) falls against the request for `learn.json` (made by script). Whether 2o leaves that request order free, and so whether 2ot changes it, depends on where `bg.png` falls in the recording: an R recording answers it before page-made answers, a recording of class none answers it after them. Set beside mode 2o for the same recording, 2ot shows what the separation costs in run-to-run sameness for that recording, on a build where both can run; the full run's request-order cells give the figure per recording.
  - **Waits are bounded.** If an answer's recorded duration has passed and it has then waited 5000 ms of real time (`ORDER_WAIT_MS`) for the next page-made request in recorded order (in mode 2ot, the next request of any kind) to be sent, the run fails with the reason recorded and the waiting requests are aborted.
  - A request that is not in the recording is aborted and fails the run. A recorded page-made entry that the page never requests fails the run once a page-made answer recorded after it has waited for it for the bounded wait (`test/replay-queue.js` shows this); an unrequested entry that nothing waits for is not a failure.
- In every replay mode, a run fails if any request fails or the replay reports a failure. A broken replay is therefore a failed run, never a matching outcome.
- Chromium's own favicon request may bypass Playwright's request events and routes. A controls row counts, under `routeFromHAR`, the favicon requests that reach the server, appear in the `request` event, and reach `page.route`. The server answers `/favicon.ico` with an empty 204.

**Why renderer-made answers have their own order.** A request made during style and layout needs a frame, and with frame control (modes 4, 5 and 5h) the harness issues a frame only after a virtual-time budget ends. If a page-made answer recorded after such a request is held for it, the run can stall: the held answer waits for the request, and the request waits for a frame that comes only after the budget ends. On `app`, `bg.png` (the CSS background of `base.css`) is such a request. Two controls rows replay `app` under virtual time with frame control from a made-up recording with `bg.png` answered third, after the document and `base.css`: once in one total order (2ot's replay) and once in the separate orders (mode 4's replay). Each row gives how many runs stalled and on which request, and how often `bg.png` was answered third, and the whole order occurred, in the run's own live series (see "Controls table"). The made-up order keeps the rows the same whatever order the run's own visits recorded. They are rows, not modes.

**Release spacing.** Answers released in the right order but with no spacing do not reach the page in that order every time. The controls series replays `slow` with gaps of 0, 1, 2, 5, 10 and 20 ms, 200 runs per gap, build and recording in a full run, on two recordings: the run's own `r1`, and the made-up recording of `test/replay-order.js` (`slowReverse` in `harness/made-up.js`), in which all eight first answers become ready at once, the harder case. It counts the runs in which the page logged its answers in the order they were released. Gap 0 still releases one answer at a time, each after the previous `fulfill` has resolved. `RELEASE_GAP_MS` is 5 ms. The full run's own series is in `controls.json` and `versions.txt`, and `analyze.js` fails the run if 5 ms did not hold in it (see "Checks").

### Virtual time and the recorded order

A live recording is made in real time. Under virtual time (modes 4v, 4, 5 and 5h) the page does not always reach its requests in an order a live visit can record. The ordered replay holds a later answer until every page-made answer recorded before it has gone out, so in modes 4v, 4 and 5 (virtual time with the ordered replay, `STALL_MODES` in `harness/cells.js`) a recording whose order cannot occur there stalls. Mode 5h uses Playwright's HAR replay, which answers each request at once and holds no answer for another, so it cannot stall this way.

- **What was seen.** On `app`, `base.js` requests `learn.json` by XHR when it runs. In real time, `base.js` runs as soon as it is answered, so a live visit can record `learn.json` before the seven later scripts (class X). Under virtual time, `learn.json` was requested only after every script had been answered. Replaying an X recording under virtual time therefore stalls: the later scripts, recorded after `learn.json`, are held for a request that comes only after them, until the bounded wait ends the run. The `xhr-before-script` controls rows measure this on a made-up recording with `learn.json` answered right after `base.js`, under modes 2os (real time), 4v and 4: how many runs stall in each, and how often an X recording occurred in the run's live series.
- **What is not established.** Traces made while preparing this method, and not committed, showed an answered script not running until no other fetch was pending, and a 16 ms budget ending while script fetches were still pending, so the rule "virtual time pauses while any request is pending" does not describe everything that happened. Why Chromium does either is not established here.
- **How a run handles it.** Right after the recordings, before the controls and the long cells, every long replay cell (page, mode, chosen recording) is tried a few times (the tryout: a set of 3 tries in a full run, 2 in a quick run; `run.js tryout`, `harness/cells.js`). Each try that fails carries the kind of its failure: `stall` when the ordered replay's bounded wait ended it, `unrecorded` for a request not in the recording, `fulfil` when an answer could not be delivered (`orderedReplay` in `harness/lib.js`), and `error` for anything else. A cell with a try that failed in another way than the stall is tried once more with a set of the same size, and is then judged on the stalls and passes of both sets together: a stall or a pass of the first set is evidence about the cell, and a cell that sometimes stalls must not reach the long runs. A long cell has one of three outcomes; for a cell tried twice, "every try" below means every try of the second set and every try of the first that did not fail in another way:
  - every try passed: the cell is measured;
  - every try ended in the ordered replay's stall, in mode 4v, 4 or 5: the cell is left out of the long cells and reported as a result. It gets its own row in `table.md` (page, recording with class, the modes, the first reason, and how many of the live visits had that class), `checks.txt` lists it, and the run is not rejected for it;
  - anything else: stalls and passes mixed (over both sets, for a cell tried twice), a failure of another kind (in the second set, for a cell tried twice), no tries, or every try stalled in a mode other than 4v, 4 and 5. The run stops after the tryout, before the controls, and is not accepted; the message, also in `tryout-stopped.txt`, names each such cell with why it stops and its count of tries per kind in each set, and `run.sh` keeps the run as `tryout-stopped`.
- **The order series.** The tryout also tries every other distinct recorded order of each page in modes 4v, 4 and 5, with the same second set after a failure of another kind. These cells are never measured long and never stop the run; `table.md` counts them per page, mode and class: the recordings whose every try stalled, whose every try passed, whose tries only stalled and passed, and whose tries had a failure of another kind. Which classes stall is left to that table. `tryout.json` keeps every tried cell with its tries per kind, its outcome and its reasons, and for a cell tried twice the same of its first set (`first`); `table.md` says how many cells were tried twice.
- **Recording under virtual time.** A controls row records `app` 5 times under virtual time without frame control (mode 4v's time, shell build), gives the class of each recorded order, and replays each recording 3 times in each of modes 4v, 4 and 5.
- **What it means for the product.** A recording made in real time can hold an order that a replay under virtual time cannot keep. A product that records in real time and replays under virtual time has to do one of two things: record under virtual time too, or not hold later answers for a request that a script makes. The recording-under-virtual-time row measures the first. Mode 5h is a case of the second: it replays under virtual time with Playwright's HAR replay, which holds no answer for another.

## Page time and clocks

| modes | clock the page reads | how page time passes | recorded replay delay (page-made and renderer-made answers alike) |
|---|---|---|---|
| 1, 2, 2o, 2ot, 1s, 2os | real | real waiting | passes in real time while the page's clock runs |
| 3h, 3, 3s | Playwright's `page.clock`, set up by one `pauseAt(T)` before the page opens | the harness advances the fake clock with `runFor` in 10 ms slices, each followed by 10 ms of real waiting | passes in real time while the fake clock stands still, unless the harness is advancing it |
| 4f | real | real waiting, with a frame issued every 16 ms of real time | passes in real time |
| 4v, 4, 5, 5h | Chromium virtual time, starting at T | budgets of 16 virtual ms under the policy `pauseIfNetworkFetchesPending` | passes in real time; no virtual time passes while the replay holds an answer, but a budget can end while fetches are pending (see "Virtual time and the recorded order"). Answers go out in recorded order, spaced by the release gap in host time (see "Release spacing") |

T is 2026-01-01 12:00:00 UTC (`FIXED_EPOCH_MS`).

**Why one `pauseAt` call.** Playwright records each clock call in an init script stamped with the host's `Date.now()` (`packages/playwright-core/src/server/clock.ts` at v1.65.1). On each new document, the injected clock replays that log while not yet paused, and advances its ticks by the host's real time between two log entries (`packages/injected/src/clock.ts`, `_replayLogOnce`, at v1.65.1). So `install(T)` followed by `pauseAt(T')` adds the real time between the two calls to the page's `performance.now()`. A single `pauseAt(T)` has no such gap. The controls table measures both forms over repeated launches.

**Fixed capture time under virtual time.** In modes 4v, 4, 5 and 5h, navigation is given 1024 virtual ms. After that the page must report `readyState` `complete`, or the run fails. Each action of a flow is followed by 50 virtual ms. The `slow` page's completion flag must be set within 512 virtual ms. After that comes each page's fixed settle time: `timers` 1000 ms, `slow` 100 ms, the others 300 ms. Every capture therefore happens at the same virtual time in every run. In the real-time modes and the Playwright-clock modes, the harness instead waits until the condition holds and then gives 50 ms.

**Actions.** Every action of the `app` flow is followed by a check that it took effect: the item count, the completed class, the editing state, the new label, the URL hash, the selected filter and the visible count. An action that does not land fails the run. Playwright's `click` uses `force: true` only in modes 4, 5 and 5h. There the harness issues frames only between actions, and Playwright's check that the element is stable waits for frames that do not come. A controls row shows this. Every other mode clicks with Playwright's full actionability checks.

**Capture.** In modes without frame control, and in mode 4v, the serialised page is taken first. Then `page.screenshot({ caret: 'initial' })` runs, so that Playwright leaves the caret as the page has it. In modes 4f, 4, 5 and 5h, the screenshot is taken by `HeadlessExperimental.beginFrame` with one more frame, and the serialised page right after. Screenshot hashes are compared only within a mode.

## What is compared

Byte for byte, with nothing masked, per signal:

- **screenshot**: SHA-256 of the PNG file.
- **serialised page**: SHA-256 of `page.content()`.
- **request order**: SHA-256 of the ordered `METHOD url` list from Playwright's `request` events, failures included.
- **console**: SHA-256 of the ordered `type: text` lines, page errors included.

"All four" means identical in all four signals at once.

**Three measures per cell and signal** (`harness/table.js`, `results/table.md`), each taken over all runs:

- the number of runs identical to run 0;
- the size of the largest group of identical runs;
- the number of distinct outcomes.

A failed run is an outcome of its own: it matches no other run, it counts as one distinct outcome, and if run 0 failed, "identical to run 0" is 0. A separate column counts runs whose screenshot differs in at most 0.1% of its pixels from the representative of the largest screenshot group. The pixel total is read from the image. This column never replaces the exact one.

**Marked cells.** A cell is marked ° when its signal took a single value over the successful runs of the same build with no controls (mode 1 for the full build, 1s for the shell build). Such a cell cannot show an effect of a control.

## Checks

A run's outcome is a failed run, never a result, when:

- the browser fails to launch;
- the page does not load (wrong title or empty body);
- an `app` action does not take effect;
- a wait passes its limit;
- the replay fails.

The reason is stored in `runs.jsonl` and in the cell's `errors.txt`.

`harness/analyze.js` fails the measurement when:

- a cell (page, mode, recording) does not have exactly runs 0 to N-1;
- in a full run, a signal listed in `PAGES.varies` takes a single value in mode 1 or mode 1s. A quick run writes a `note:` line for it to `checks.txt` instead (for example `note: app mode 1s shows 1 value in requests over 5 successful runs; a quick run is too few runs to require more than one`) and is not rejected for it: some of this variation splits the runs unevenly, so 5 runs can all fall in one group. `app`'s request order with no controls took 2 values in each full run, with 47 of 100 runs outside the largest group in mode 1 and 40 in mode 1s in the first run, and 40 and 30 in the repeat (`results/table.md` and `results/repeat/table.md`, main table, request order);
- a cell has more than max(1, 5%) failed runs;
- in the controls series at `RELEASE_GAP_MS`, on either build and either recording of `slow`, more than max(1, 5%) runs gave no result, or a run with a result was not released in recorded order or not consumed in release order (`harness/controls-check.js`);
- a full run has other than 100 runs (`FULL_RUNS`) per cell, or its cells are not exactly every page in every mode with every chosen recording, less the cells the tryout left out;
- the tryout has a long cell that is neither measured nor left out (`run.js tryout` stops the run before the controls; the check guards the record).

Each check and its result is written to `checks.txt`, with one line per cell the tryout left out.

`vm/measure.sh` stops the measurement at the first step that fails:

- Before any recording it runs `test/replay-queue.js` (output in `replay-queue-test.txt`) and `test/replay-order.js` (20 runs per build, output in `replay-order-test.txt`). The second replays `slow` from the made-up recording in which all eight first answers become ready at the same moment in the reverse of request order, and fails unless every run was released in recorded order and consumed by the page in release order.
- Right after the recordings it runs the tryout (see "Virtual time and the recorded order"), which needs only the recordings, so a run it stops ends before the controls.
- As soon as `controls.json` is complete, `harness/controls-check.js` judges the release-gap series (output in `controls-checks.txt`), before the long cells; `analyze.js` judges it again.

Tests that run on the host from a clean checkout, without the machine (`run-sim.sh` is run by hand; nothing calls it):

- `node test/replay-queue.js` proves the ordered replay's queue with stand-in routes and no browser: recorded order, recorded delay, one answer at a time spaced by the release gap (one at a time also at gap 0), the bounded wait, that a run keeps its first failure and that failure's kind (a stall followed by the refused late request stays a stall), how renderer-made answers are ordered, and the refusal of unknown requests and of recordings without `_arrival`. One case runs on the real clock with lower bounds only; the others run the queue on a stepped clock of their own (the `clock` option of `orderedReplay`, which no run passes), so they check exact times and give the same result on a loaded host.
- `node test/recordings.js` proves the features and classes of a recorded order, that the order keeps the query string, the rule that chooses the recordings (every class's most frequent order, then the rest by frequency, not in the order first seen, up to 8 distinct orders, ties), the wording of missing classes, the check of a repeat's recordings against `har-hash.json` (a changed, a missing and an added file; a `.DS_Store` is ignored), and that the made-up `app` orders do not depend on the visit they are built from.
- `node test/tryout.js` proves the tryout's outcomes (mixed stalls and passes, a failure of another kind, no tries, and a stall outside 4v, 4 and 5 each stop the run), that a failure of another kind brings a second set and the cell is judged on the stalls and passes of both (a stall or pass of the first set never hidden) while `tryout.json` keeps the first and `table.md` lists the cells tried twice, that an order-series cell never stops the run, which cells are tried and expected, the order-series table, and, through `run.js` with a stand-in browser, that a removed recording file, a replay cell failing at launch and a cell stalling in mode 2o each stop the run naming the cell in the stop file, that a cell failing once passes its second set and the long cells run, that `run.js long` refuses a tryout that stops the run, and that a repeat stops when its left-out cells differ from the first run's.
- `node test/analyze-cells.js` proves `analyze.js`'s verdict on a made-up full run, one check per case: a run missing only the cells the tryout left out is accepted, with their row, the spread over recordings (its range from each recording's largest group, a row only where two recordings were measured, the left-out ones named and not counted) and the order series in `table.md`; a tryout with a long cell that is neither measured nor left out, a missing cell, a cell not expected, a cell short of a run, a full run asking for other than 100 runs per cell, a failed release-gap series, a page that did not vary where it is built to, and a cell over the failure-rate limit each reject it. On a made-up quick run (5 runs) with no variation, every signal built to vary gets a `note:` line and the run is accepted, and a cell over the failure-rate limit still rejects it.
- `node test/compare.js` proves that `compare.js` states the recordings are the first run's only when they pass the check against `har-hash.json`, lists the cells left out in both runs, and exits 1 for a changed recording, different left-out cells (each run's list stated, a cell left out only in the first run or only in the repeat), or a cell missing from one run or with a different run count.
- `python3 -I test/pipe_guard.py` (also the first check of `test/run-sim.sh`) fails on any shell pipeline in this slice's `.sh` files whose last stage stops reading early (`| grep -q`, `| grep -m`, `| head`, `| sed q`, `| awk exit`, `| read`): under `pipefail` such a pipeline fails with status 141 when the writer is still writing after a match. The safe form is `out=$(cmd) && grep -q pat <<<"$out"`; a line that is safe on purpose carries `# pipe-ok: <reason>`. It reads only `.sh` files, so shell inside other files is not covered.
- `test/run-sim.sh` runs the real `run.sh` on committed copies of the slice and `../lib` with stand-ins for `limactl`, `pmset`, `caffeinate`, `id`, `scutil`, `readlink` and, in two scenarios, `mv`. It proves that an accepted run replaces its destination; that every rejection, refusal and interruption leaves it unchanged; that accepted results are never deleted before their replacement is in place, whichever acceptance step was interrupted or failed, and with any combination of `.accepting`, `.staging`, `.replaced` and the destination present; that a failed machine listing at the start refuses a full run and one in a sample or at the end rejects it; that a journal that cannot be written leaves the destination unchanged; that a run the tryout stopped is kept as `tryout-stopped`; that TERM, INT and HUP during a long measure step exit 143, 130 and 129 at once with the step, the sampler and the machine stopped and the destination unchanged, that TERM also ends a step whose process group was stopped, and that a machine Running at the start is left Running after TERM and after a normal end; that after a KILL of `run.sh` neither the sampler nor the measure step survives, and the next call refuses and says the killed run started the machine, which is Running, and how to stop it, while a leftover `.staging` from a run that did not start the machine is refused with that said; that under `script`, in a terminal with `tostop` set, a quick run whose measure step writes to the terminal ends normally and Ctrl-C (INT) ends one at once; that the sources hash ignores git-ignored files and covers `run.sh`; that a repeat replays the first run's recordings and refuses without `har-hash.json` or `tryout.json`; that `vm/measure.sh` refuses a changed or a missing recording before it deletes or runs anything; and that a full run refuses `RUNS`, `MODES` and `CONC`. It covers another machine seen only in a middle sample by shortening the sampling interval with `BD_TEST_SAMPLE_S`, which `run.sh` honours only under the test's stand-in `limactl` and otherwise refuses to start with (exit 2). Against the guest stand-ins of `../lib/guest-quiet-standins`, it proves that the units are masked before provisioning and the guest's state is taken before the measurement (in a repeat, before the recordings are copied in) and compared after it, with the unchanged verdict in `host-power.txt`; that a package change under a full run, an unattended-upgrades log change under a quick run and an apt job run under a repeat each reject the run as `guest-changed`; and that a guest whose units cannot be masked is neither provisioned nor measured (`guest-not-quiet`). It proves that a full run with `../lib/guest-quiet.py` uncommitted is refused; that each leak pattern (the zone's name, its city and its city with spaces among them), a leak in a text file that holds a NUL byte and a leak after a byte that is not valid UTF-8 under a UTF-8 locale reject the run as `leak`, a quick run too, and a pattern that cannot be read as `leak-check-failed`; that a PNG image whose bytes spell a pattern is accepted; and that the `versions.txt` the real `vm/measure.sh` writes, in a stand-in VM whose fake zone names a place, with `run.sh`'s zone line, holds the UTC offset and `same`, `different` or `not read` and never the zone's name or city.
- `python3 -I ../lib/test-guest-quiet.py` proves the shared guest-quiet helper itself (see `../lib/README.md`).

`run.sh` accepts a run only when every step and every check passed, the output was copied out of the VM, the guest's package state was the same at the measurement's end as at its start, the output names no host user, host, time zone or home directory (see "Leak check"), and `pmset -g log` shows no host `Sleep` entry between start and end. A sleeping host pauses the VM, which changes timing-dependent results. A full run or a repeat is also rejected when another `mf-*` machine shows as Running in any sample or in the listing at the end, or when any of those listings failed.

## Outputs

An accepted run puts these files in `results/` (or `.quick-results/`):

- `table.md`: the results table, one row per cell, with the recording and its class; the spread over recordings; the cells the tryout left out, with the live frequency of their class; the order series; and the mode legend. The legend gives, for each mode, what it adds and what else changes in how the page is driven: fixed virtual-time budgets in 4v, 4, 5 and 5h; forced clicks in 4, 5 and 5h; the screenshot taken by `beginFrame` in 4f, 4, 5 and 5h.
- `summary.json`: per cell, the three measures, every group with its runs, the tolerant comparison and the failures.
- `runs.jsonl`: one line per run.
- `checks.txt`.
- `tryout.json`: every tried cell (long cells and the order series), with its tries per kind, its outcome (`passed`, `stalled`, `mixed` or `other`) and its reasons, from the deciding set; for a cell tried twice, `first` holds the same of its first set.
- `controls.json`: the controls table, the release-gap series (`gapSeries`), and the Playwright and browser versions.
- `controls-checks.txt`: the release-gap checks as judged before the runs.
- `versions.txt`: the versions, the constants (the release gap among them), the runs, tries and series sizes, the mode list with flags, one line per release gap, build and recording, and the guest's time zone as its UTC offset and whether it is the host's zone (`same`, `different`, or `not read`), never by its name: every browser context sets `UTC`, so the zone takes no part in what is measured. The committed runs' `versions.txt` predate this and name the zone.
- `replay-queue-test.txt` and `replay-order-test.txt`.
- `measure.log`.
- `host-info.txt`, `host-power.txt` and `source.txt` (the commit, the sources hash, the uncommitted changes in the sources and in `../lib/guest-quiet.sh` and `../lib/guest-quiet.py`, and those two files' SHA-256s, which are not in the sources hash).
- `har/`: every distinct recorded order, `recordings.json` and `recordings.md`; `har-hash.json` (see "Recordings").
- `examples/<page>-<mode>-<recording>/`: for each signal that took more than one value, the files of the representatives (lowest run) of the three largest groups, named with group size and run. Each representative after the first comes with a diff (text) or a pixel mask (screenshot) against the largest group's representative. `groups.json` lists every group, and `errors.txt` lists the failed runs.

The raw files of every run stay in the VM until the next run.

## Controls table

`harness/controls.js` tries each control in each build and records the observed value or the exact error. A call that may not return is limited to 10 seconds; one whole `app` run in the series rows on `app` is limited to 90 seconds. The rows are:

- Playwright's clock:
  - `install` then `pauseAt` at once, over 5 launches;
  - `install`, 50 ms of host time, then `pauseAt`;
  - `pauseAt` alone, over 5 launches.
  The rows give `performance.now()` and, for `pauseAt` alone, `Date.now() - T` at load.
- `routeFromHAR` and the ordered replay on `static`, and the favicon row (see "Replay").
- Virtual time without frame control:
  - `readyState`, the `setInterval` count and the animation frame count on `timers` after 1024 virtual ms;
  - `page.screenshot()`;
  - an unforced click.
- For no flags, `--enable-begin-frame-control` alone, `--run-all-compositor-stages-before-draw` alone, both, and `--deterministic-mode`: `HeadlessExperimental.beginFrame` with a screenshot, and `page.screenshot()`.
- An unforced click under `--deterministic-mode`, twice:
  - with frames issued every 16 ms of real time;
  - with virtual time and frames only between actions.
- `--js-flags=--random-seed=42`: `Math.random()` and `crypto.getRandomValues()`, each over 3 launches.
- The release-gap series (see "Release spacing"): per build, recording and gap, the runs consumed in release order, released in recorded order, the number of distinct console orders, the largest group and the failed runs.
- Shell build, on `app` from made-up recordings (`APP_ORDERS` in `harness/made-up.js`), 10 runs each in a full run, each row stating how often its order, and its feature, occurred in the run's live series:
  - `bg.png` answered third, under virtual time with frame control, in one total order and in the separate orders: how many runs stalled, and each outcome (see "Why renderer-made answers have their own order");
  - `learn.json` answered right after `base.js`, under the replay and time of modes 2os, 4v and 4: how many runs stalled, and each outcome (see "Virtual time and the recorded order").
- Shell build: 5 recordings of `app` made under virtual time without frame control, the class of each, and each replayed 3 times in each of modes 4v, 4 and 5: how many stalled, and each outcome.

Each run writes its rows to `controls.json`; "Controls" under "Results" gives those of the full run and its repeat.

## How to run

```
measurements/browser-determinism/run.sh --quick   # 5 runs per page per mode, output in .quick-results/ (git-ignored)
measurements/browser-determinism/run.sh           # 100 runs per page per mode, output in results/
measurements/browser-determinism/run.sh --repeat  # a second full run of the same sources and recordings, output in results/repeat/
```

A quick run applies the checks of a full run, except that it does not require 100 runs per cell or every cell, and that a page which did not vary where it is built to is a `note:` line in `checks.txt`, not a failed check (see "Checks").

`run.sh` does the following:

- It refuses to start on battery power at or below 50%, and a full run or repeat refuses to start on battery power at all (exit 4).
- A full run or repeat refuses to start while another `mf-*` Lima machine is running (exit 5), samples the machines about every 30 seconds, and is rejected if another one ran at any sample or at the end. A quick run may overlap other machines; `host-power.txt` shows whether it did.
- A full run or repeat refuses to start when the machines cannot be listed (exit 5), and is rejected if a listing fails in a sample or at the end.
- A full run or repeat refuses to start with uncommitted changes in `site/`, `harness/`, `test/`, `vm/`, `run.sh`, `../lib/guest-quiet.sh` or `../lib/guest-quiet.py` (exit 2); the last two run in the guest in every run. A repeat refuses to start without an accepted full run in `results/` with its recordings in `results/har/`, `har-hash.json` and `tryout.json`, or when the sources hash differs from the one in `results/source.txt` (exit 2). In the VM, a full run refuses `RUNS`, `MODES` or `CONC` set in its environment (exit 2): a full run has fixed numbers.
- Every refusal prints its reason. An interrupted run exits 130 (Ctrl-C), 143 (TERM) or 129 (HUP, a closed terminal) at once, also during the measure step, and also when that step's process group was stopped: it ends that step, stops the machine if it started it and leaves a machine that was Running at the start Running, keeps its output as `interrupted` and leaves the destination unchanged. A step already running inside a machine the run did not start goes on there until it ends. The machine sampler and the measure step also end themselves within about a second when `run.sh` is gone, which covers a KILL that no trap sees.
- A run that did not end (KILL, or a host that stopped) leaves `.staging/` and, if it started the machine, the machine Running: no trap ran to stop it. The run records in `.staging/.started-vm` that it started the machine. The next call refuses (exit 6) and says that an earlier run did not end, whether that run started the machine, whether the machine is Running now, and the command that stops it (`limactl stop mf-browser-determinism`).
- From a terminal with `stty tostop` set, the run is not stopped by its own output: the measure step runs in a process group of its own, which is not the terminal's foreground group, and ignores TTOU, so its writes to the terminal go through.
- It holds `caffeinate -i` while it runs.
- It creates the VM if it is missing and provisions it with `vm/provision.sh`, which downloads once. Later runs use no network.
- It copies the scripts in with `vm/sync.sh`, which first clears the VM's copies, keeping the fetched `site/vendor/`.
- Before provisioning, it masks Ubuntu's automatic package units in the guest (`apt-daily.timer`, `apt-daily-upgrade.timer`, `unattended-upgrades.service`) and waits out a package job that is still running, with the shared helper `../lib/guest-quiet.sh`. A guest that cannot be quieted is neither provisioned nor measured, and the run is rejected as `guest-not-quiet`. Just before the measurement (in a repeat, before the first run's recordings are copied in) it takes the guest's package state: the dpkg status hash, apt's and dpkg's logs, unattended-upgrades' logs, apt's periodic stamps, and the runs of the two apt services, from their state and their journal lines. Right after the measure step it compares them. A state that changed or could not be read rejects the run, a quick one too, as `guest-changed`, with the reasons printed; `host-power.txt` ends with the verdict line.
- It runs `vm/measure.sh`, copies the output out, and stops a VM that it had to start.

**Repeat.** `--repeat` runs the full measurement again from the same sources and replays the first run's recordings from `results/har/`; it records no live series of its own. Before anything long, and before it deletes anything in the VM, `vm/measure.sh` checks that every recording named in `recordings.json` exists and every file (a `.DS_Store` aside) has the SHA-256 recorded in the first run's `har-hash.json`, and refuses otherwise. Right after its tryout, before the controls, `run.js tryout` compares the cells it leaves out with the first run's `tryout.json` and stops the run if they differ (`tryout-stopped`). At the end it runs `harness/compare.js` against the first run's `summary.json`, `har-hash.json` and `tryout.json`. Its output goes to `results/repeat/`: `comparison.md` states that the recordings are the first run's only from the same check against `har-hash.json`, lists the cells left out in both runs (or, when they differ, each run's and those left out in only one), and then gives, for each cell (page, mode, recording) and signal, whether the three measures (identical to run 0, largest group, distinct outcomes) are the same as in the first run, and both values where they differ. Recordings that fail the check, different left-out cells, or cells or run counts that do not match make `compare.js` exit 1 and the repeat is rejected; a difference in the measures is a finding. Next to `comparison.md` are the repeat's own `table.md`, `summary.json`, `checks.txt`, `versions.txt`, `controls.json`, host records and `source.txt`. Its raw files (`runs.jsonl`, `har/`, `examples/`, `measure.log`) are git-ignored. A new full run replaces `results/` and with it the repeat of the run before.

**Acceptance.** Output is collected in `.staging/`. An accepted run first writes `.accepting` naming the destination, moves the destination to `.replaced/`, moves `.staging/` in, deletes `.replaced/`, and deletes `.accepting`. A run that is not accepted, or that is interrupted before its verdict, leaves the destination unchanged; its output goes to `.rejected/<time>-<reason>/` (git-ignored), and `run.sh` exits 3. Before it deletes anything or starts the machine, `run.sh` looks for what an interrupted run left: with `.accepting` present it finishes that acceptance and exits 6; a `.replaced/` or `.staging/` without it makes it refuse with what to do (exit 6). If a step of the acceptance fails, `run.sh` stops with everything in place and exits 6; the next call finishes it. Accepted results are never deleted before their replacement is in place.

**Leak check.** The output is committed, so before the verdict `run.sh` searches it for these patterns: 1 the host user (`id -un`), 2 the host (`scutil --get LocalHostName`), 3 `/Users/`, 4 `/home/`, 5 the host's time zone (`readlink /etc/localtime` after `zoneinfo/`), its city alone, and the city with spaces for underscores. Patterns 1, 2 and 5 ignore case. A zone that names no place (under `Etc/`, or without a `/`, such as `UTC`) adds no pattern 5. Every file of the output is searched as text and byte by byte (`grep` in the C locale, so a byte that is not valid UTF-8 hides no match after it on its line; the patterns are ASCII, and ignoring case means ASCII case), a file that holds a NUL byte among them, except PNG images (known by their signature, not their name): they are the screenshots, and their compressed pixels could spell a short pattern by chance. No step writes a compressed file (`.gz` or another archive), so nothing needs decompressing; the HAR recordings hold two response bodies in base64, the site's own `bg.png` and `inter-400.woff2`, which are searched as the text they are stored as, not decoded. A run whose output holds a pattern is rejected as `leak`, a quick run too, and one whose patterns could not be read (no user, host or zone) as `leak-check-failed`. The run's messages name the file and the pattern's number, never the text matched.

## What this does not cover

- One machine, a Lima `vz` guest with software rendering, and one Chromium version on arm64 Linux. Identical pixels across machines, GPUs or other builds are not tested.
- Five pages. `<img>` elements and their load events, iframes, WebSockets, workers, `fetch` timeouts and a recording made on another day are not tested.
- One series of 40 live visits per page, made in one `run.sh` call on one day; the long cells replay up to 8 of its distinct orders per page, and the tryout tries the rest only a few times in modes 4v, 4 and 5. A class that did not occur in the series is not measured (`recordings.md` names it).
- A page that makes a request only after virtual time has passed, such as a timer callback that fetches, is not among the pages. `app` makes a request (`learn.json`) only after its scripts have run, and stalls under virtual time with a recording that answered it before later scripts (see "Virtual time and the recorded order"). Whether a timer that fetches behaves the same is not tested.
- Two full runs, on one day, on a host that was in use during both and on battery for part of each (see "Run conditions"). How the timing-dependent figures move on an idle host, under heavier load or on another host is not measured; the repeat shows only that they move between two runs on this one.
- The three left-out cells were judged after a bounded wait of 5000 ms of real time. Whether a longer wait lets them pass is not tested.
- The masking and the guest's package readings are proven only against stand-ins; they run for real only in the VM. A change to the guest made by something other than apt and dpkg (a snap refresh, for example) is not seen by the check.
- A cause is stated only where a saved result or a cited source shows it.
