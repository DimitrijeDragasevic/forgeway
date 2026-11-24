# Browser determinism

**Question.** Does a browser produce the same result on every run of the same page, and which controls are needed to make it do so?

**Status.** The method and the code are in place. There is no accepted full run yet, so `results/` does not exist and this README has no results table. The table, the controls table and any statement about what a control does arrive with the accepted full run.

## What is run

Everything runs in the Lima VM `mf-browser-determinism` (Ubuntu 24.04 arm64, `vz`, 4 CPUs, 4 GB, no mounts). `site/server.js` serves the pages, the font, the application and the API inside the VM, and no run touches the outside network. The versions of Node, Playwright, both Chromium builds, pngjs, the font and the application are pinned in `vm/provision.sh` and recorded by each run in `versions.txt`. The host is recorded in `host-info.txt`. `host-power.txt` records the run's start and end time, the power source and the state of every Lima machine (`limactl list`) at the start and at the end, and the host's `Sleep` entries in between.

Every browser context, in every mode and in the recording, uses viewport 800x600, scale factor 1, time zone `UTC` and locale `en-US` (`harness/lib.js`, `CONTEXT`). Each run is a fresh browser process and a fresh context. Runs are interleaved (run 0 of every page and mode, then run 1, and so on), two at a time, so that machine load reaches every combination alike.

**Pages** (`site/`):

| page | what it does | signals it is built to vary in with no controls |
|---|---|---|
| `static` | web font (Inter 400), gradients, shadows, SVG | none |
| `timers` | `setInterval` counter showing `new Date()`, a `setTimeout` chain that logs, a `requestAnimationFrame` animation, a CSS animation | screenshot, serialised page |
| `random` | `Math.random`, `Date.now`, `new Date`, `performance.now`, `crypto.randomUUID`, `crypto.getRandomValues`, a formatted time with its zone, a canvas drawn from `Math.random` | screenshot, serialised page, console |
| `slow` | 8 requests sent together. The server answers each after a random delay of up to 120 ms, with a random nonce. On each arrival the page appends an item and sends a follow-up request at once, so the page, request and console order follow arrival order. The page itself draws no random numbers and sets no timers | serialised page, request order, console |
| `app` | the real application: TodoMVC `examples/vanillajs` from the npm package `todomvc`, with the package's `learn.json`, which the example requests to draw its sidebar. The flow adds three todos, toggles the second, double-clicks the third and renames it, then filters Active and then All. The application's ids come from `new Date().getTime()` | serialised page |

The last column is `PAGES.varies` in `harness/lib.js`. The analysis checks it (see "Checks").

## Modes

Each mode is its base plus one stated change. The short label is only a column key in `table.md`. Flags are the only Chromium command-line flags the harness adds; every mode also has Playwright's default launch flags. The definitions are in `harness/lib.js`, `MODES`.

| key | mode, in words | base | what it adds to its base | flags added |
|---|---|---|---|---|
| 1 | full Chromium build, no controls | — | Chromium, full build in new headless mode, launched with Playwright's default launch flags | none |
| 2 | full build, Playwright's HAR replay | 1 | every request answered by Playwright's `routeFromHAR` | none |
| 2o | full build, ordered replay | 1 | every request answered by the ordered replay | none |
| 2ot | full build, ordered replay in one total order | 2o | renderer-made requests (image, font, media) are kept in the one recorded order too (see Replay) | none |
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

At the start of each `run.sh` call, `harness/record-har.js` records one real visit per page, with no controls and the same flow, into `har/<page>.har`. Every replay run of that call uses that one recording per page. A full score in a replay mode therefore rests on one recording per page.

- **Playwright's HAR replay** (modes 2, 3h, 5h): `page.routeFromHAR` with `notFound: 'abort'`. It answers at once and ignores the recorded durations.
- **Ordered replay** (modes 2o, 2ot, 3, 2os, 3s, 4v, 4f, 4, 5): `orderedReplay` in `harness/lib.js`.
  - **Recorded order** is the order in which the recording received the answers: entries sorted by recorded end time (start plus duration). The same definition applies in every mode that uses the ordered replay.
  - Recorded order is kept separately for two kinds of answer. **Renderer-made** answers are those whose recorded resource type (Playwright's `_resourceType` in the HAR) is `image`, `font` or `media` (`RENDERER_TYPES`); Chromium sends these requests during style and layout. Every other answer is **page-made**: the document, stylesheets, scripts, `fetch` and XHR.
  - Each request is matched to the first unused recorded entry with the same method and URL.
  - A page-made answer is released once two things hold: its recorded duration has passed since the page sent the request, and every page-made entry earlier in recorded order has been released. If the page sends requests in a different order from the recording, the answers still go out in recorded order, and an answer waits for the requests recorded before it.
  - A renderer-made answer is released once its recorded duration has passed and every earlier-recorded renderer-made answer whose request has been sent has been released. It never waits for a request that has not been sent, and it neither waits for page-made answers nor holds them. Two renderer-made answers pending at the same time are thus released in recorded order, whatever their delays.
  - Mode 2ot keeps every answer, renderer-made ones included, in the one recorded order. Set beside mode 2o, it shows what the separation costs in run-to-run sameness on a build where both can run.
  - **Waits are bounded.** If a page-made answer is waiting and the next page-made request in recorded order (in mode 2ot, the next request of any kind) has not been sent within 5000 ms of real time (`ORDER_WAIT_MS`), the run fails with the reason recorded and the waiting requests are aborted.
  - A request that is not in the recording is aborted and fails the run. A recorded entry that the page never requests is not a failure.
- In every replay mode, a run fails if any request fails or the replay reports a failure. A broken replay is therefore a failed run, never a matching outcome.
- Chromium's own favicon request may bypass Playwright's request events and routes. A controls row counts, under `routeFromHAR`, the favicon requests that reach the server, appear in the `request` event, and reach `page.route`. The server answers `/favicon.ico` with an empty 204.

**Finding: one total recorded order cannot be replayed under frame control with virtual time.** A recording made with real-time frames can hold an order that cannot occur when frames are issued by the harness and virtual time pauses on pending fetches. A request made during style and layout needs a frame. The harness issues a frame only after a virtual-time budget ends, and under `pauseIfNetworkFetchesPending` the budget cannot end while a fetch is pending. If a page-made answer recorded after such a request is held for it, nothing moves: the held answer waits for the request, the request waits for a frame, and the frame waits for the held answer.

Evidence: the quick run of 2026-11-24, 14:02 to 14:05 (5 runs per page per mode, one total order for every answer), was rejected by its checks. On the `app` page, modes 4 and 5 failed 5 of 5 runs each, every run with `replay: GET http://127.0.0.1:8765/app/bower_components/todomvc-common/bg.png, next in recorded order, was not requested within 5000 ms while 4 answer(s) waited for it`. `bg.png` is the CSS background of `base.css`. The recording received it before `template.js`, `store.js`, `base.js` and `helpers.js`, which are the four answers that waited. On the same recording, mode 4v (virtual time, compositor in real time) and mode 5h (HAR replay, no order) passed 5 of 5. Every other page and mode passed. The separation of page-made and renderer-made answers above follows from this finding.

## Page time and clocks

| modes | clock the page reads | how page time passes | recorded replay delay (page-made and renderer-made answers alike) |
|---|---|---|---|
| 1, 2, 2o, 2ot, 1s, 2os | real | real waiting | passes in real time while the page's clock runs |
| 3h, 3, 3s | Playwright's `page.clock`, set up by one `pauseAt(T)` before the page opens | the harness advances the fake clock with `runFor` in 10 ms slices, each followed by 10 ms of real waiting | passes in real time while the fake clock stands still, unless the harness is advancing it |
| 4f | real | real waiting, with a frame issued every 16 ms of real time | passes in real time |
| 4v, 4, 5, 5h | Chromium virtual time, starting at T | budgets of 16 virtual ms under the policy `pauseIfNetworkFetchesPending` | virtual time **pauses** while any request is pending, so the delay passes in real time and no virtual time passes for it; the page sees answers in recorded order |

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

**Three measures per page, mode and signal** (`harness/table.js`, `results/table.md`), each taken over all runs:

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

The reason is stored in `runs.jsonl` and in the page and mode's `errors.txt`.

`harness/analyze.js` fails the measurement when:

- a page and mode does not have exactly runs 0 to N-1;
- a signal listed in `PAGES.varies` takes a single value in mode 1 or mode 1s;
- a page and mode has more than max(1, 5%) failed runs.

Each check and its result is written to `checks.txt`.

`run.sh` accepts a run only when every step and every check passed, the output was copied out of the VM, and `pmset -g log` shows no host `Sleep` entry between start and end. A sleeping host pauses the VM, which changes timing-dependent results.

## Outputs

An accepted run puts these files in `results/` (or `.quick-results/`):

- `table.md`: the results table and the mode legend.
- `summary.json`: per page and mode, the three measures, every group with its runs, the tolerant comparison and the failures.
- `runs.jsonl`: one line per run.
- `checks.txt`.
- `controls.json`: the controls table, with the Playwright and browser versions.
- `versions.txt`: the versions, the constants and the mode list with flags.
- `measure.log`.
- `host-info.txt` and `host-power.txt`.
- `har/`.
- `examples/<page>-<mode>/`: for each signal that took more than one value, the files of the representatives (lowest run) of the three largest groups, named with group size and run. Each representative after the first comes with a diff (text) or a pixel mask (screenshot) against the largest group's representative. `groups.json` lists every group, and `errors.txt` lists the failed runs.

The raw files of every run stay in the VM until the next run.

## Controls table

`harness/controls.js` tries each control in each build and records the observed value or the exact error, with a 10-second limit on calls that may not return. The rows are:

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

The table in this README is filled from `controls.json` of the accepted full run.

## How to run

```
measurements/browser-determinism/run.sh --quick   # 5 runs per page per mode, output in .quick-results/ (git-ignored)
measurements/browser-determinism/run.sh           # 100 runs per page per mode, output in results/
RESULTS_DIR=results-repeat measurements/browser-determinism/run.sh   # a repeat of the full run, output in results-repeat/ (git-ignored)
```

`run.sh` does the following:

- It refuses to start on battery power at or below 50%, and a full run refuses to start on battery power at all (exit 4).
- A full run refuses to start while another `mf-*` Lima machine is running (exit 5), so it is made alone. A quick run may overlap other machines; `host-power.txt` shows whether it did.
- It holds `caffeinate -i` while it runs.
- It creates the VM if it is missing and provisions it with `vm/provision.sh`, which downloads once. Later runs use no network.
- It copies the scripts in with `vm/sync.sh`, which first clears the VM's copies, keeping the fetched `site/vendor/`.
- It runs `vm/measure.sh`, copies the output out, and stops a VM that it had to start.

`RESULTS_DIR` accepts only `results` or `results-repeat`. An accepted run replaces the destination: the old copy is moved aside, the new one moved in, and only then is the old one deleted. If an earlier replacement stopped halfway, `run.sh` refuses to start until `.replaced/` has been restored. A run that is not accepted leaves the destination unchanged. Its output goes to `.rejected/<time>-<reason>/` (git-ignored), and `run.sh` exits 3.

## What this does not cover

- One machine, a Lima `vz` guest with software rendering, and one Chromium version on arm64 Linux. Identical pixels across machines, GPUs or other builds are not tested.
- Five pages. `<img>` elements and their load events, iframes, WebSockets, workers, `fetch` timeouts and a recording made on another day are not tested.
- One recording per page per `run.sh` call. Whether two recordings replay to the same outcome is not tested.
- A cause is stated only where a saved result or a cited source shows it.
