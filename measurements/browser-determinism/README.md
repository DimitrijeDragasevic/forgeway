# Browser determinism

**Question.** Does a browser produce the same result on every run of the same page, and which controls are needed to make it do so?

**Status: method and code are ready; there is no accepted full run yet, so `results/` does not exist and this README has no results table.** `run.sh --quick` passes. The full run has to be made with the final code, on mains power, without host sleep; earlier full runs were discarded for the reasons under "Run history". The section "Provisional observations" is from those discarded runs and from quick runs; none of it is backed by committed files.

## What is run

Everything runs in the Lima VM `mf-browser-determinism` (Ubuntu 24.04 arm64, `vz`, 4 CPUs, 4 GB). Pages, fonts and the application are served by `site/server.js` inside the VM; no run touches the outside network. A run records versions (`versions.txt`: Node 22.11.0, Playwright 1.65.1, Chromium 159.0.8154.6 for both the full build and `chrome-headless-shell`, pngjs 7.0.0), the host (`host-info.txt`: model, macOS, Lima) and the host power source and sleep entries (`host-power.txt`).

**Pages** (`site/`):

| page | what it does |
|---|---|
| `static` | web font (Inter 400 from `@fontsource/inter` 5.3.0), gradients, shadows, SVG |
| `timers` | `setInterval` counter with `new Date()`, a `setTimeout` chain logging to the console, a `requestAnimationFrame` animation, a CSS animation |
| `random` | `Math.random`, `Date.now`, `new Date`, `performance.now`, `crypto.randomUUID`, `crypto.getRandomValues`, a canvas drawn from `Math.random` |
| `slow` | 8 requests whose answers come back after a server-side random delay (up to 120 ms) and carry a server random nonce; on each arrival the item is appended and, after a client-side random `setTimeout` (up to 50 ms), a follow-up request is sent, so DOM order, request order and console order follow arrival order |
| `app` | the real application: TodoMVC, `examples/vanillajs` from npm package `todomvc@0.1.1` (MIT), unmodified. Flow: add three todos, toggle the second, double-click the third and rename it, filter Active, filter All. Its ids come from `new Date().getTime()` |

**Modes.** Modes 1 to 4 are the plan's four. The other rows separate what the build alone does from what each control adds, so each control is attributed (`harness/lib.js`, `MODES`).

| mode | build | controls |
|---|---|---|
| 1 | Chromium (full, new headless) | none |
| 2 | Chromium | 1 + every request answered from a HAR (`routeFromHAR`, unknown URLs aborted) |
| 3 | Chromium | 2 + Playwright `page.clock` (`install` at a fixed instant, `pauseAt`, time advanced only by `runFor`) + an init script replacing `Math.random`, `crypto.getRandomValues`, `crypto.randomUUID` with one seeded generator |
| 4 | `chrome-headless-shell` | 2 + `Emulation.setVirtualTimePolicy` (fixed start epoch, advanced in 16 ms budgets) + `HeadlessExperimental.beginFrame` every 16 ms, screenshots taken by `beginFrame` + flags `--deterministic-mode --enable-begin-frame-control --run-all-compositor-stages-before-draw` + `--js-flags=--random-seed=42` |
| 1s, 2s, 3s | `chrome-headless-shell` | the same as 1, 2, 3 |
| 4n | `chrome-headless-shell` | 2s + `--run-all-compositor-stages-before-draw` + `--js-flags=--random-seed=42`, real time, normal screenshots |
| 5 | `chrome-headless-shell` | 4 + the seeded generator of mode 3 for `Math.random` and `crypto` (clock left to virtual time) |

**Replay recordings.** `run.sh` records one HAR per page at the start of each run (`results/har/<page>.har`, a real visit with no controls). Every replay mode (2, 3, 4, 2s, 3s, 4n, 5) and all 100 runs of a page in that `run.sh` call use that one recording. A "100 identical" in a replay mode therefore rests on one recording per page; the recording is not re-made between runs.

**Page time.** After load, after each step of the app flow (50 ms) and for a fixed settle time per page (`timers` 1000 ms; `slow` until its completion flag plus 100 ms; others 300 ms), time passes by real waiting (1, 2, 1s, 2s, 4n), `clock.runFor` (3, 3s) or virtual-time frames (4, 5). In modes 4 and 5, after navigation frames are granted one at a time until `load` fires. Each run is a fresh browser process and context, viewport 800x600, scale factor 1. Runs are interleaved (run 0 of every page and mode, then run 1, ...), two at a time, so machine load hits every combination alike. Playwright's `click` is called with `force: true` in all modes, because with frame control on its "stable" check waits for frames that never come.

**What is compared**, byte for byte, nothing masked, per signal: screenshot (SHA-256 of the PNG file), serialised page (SHA-256 of `page.content()`), request order (SHA-256 of the ordered `METHOD url` list from Playwright's `request` events, failures included) and console (SHA-256 of ordered `type: text` lines, page errors included). "All four" means identical on all four at once.

**Three measures per page, mode and signal** (`harness/table.js`, `results/table.md`, from the per-run hashes in `results/runs.jsonl`): runs identical to the first run; size of the largest group of identical runs; number of distinct outcomes. The share identical to the first alone is misleading when the first run is the odd one out (the largest group does not depend on which run came first). A separate column gives a tolerant screenshot comparison (at most 0.1 percent of pixels differ from the first, `harness/analyze.js`); it never replaces the exact one. Screenshot hashes are compared only within a mode: a mode 4 and 5 screenshot is a `beginFrame` capture, the others are `Page.captureScreenshot`.

**Checks that fail the run** (`harness/analyze.js`, `harness/run.js`, `run.sh`):
- `random`, `timers` and `slow` must each produce at least one run in mode 1 that differs from the first, otherwise "identical" would mean nothing;
- a run whose page did not load (wrong title, empty body, no load event) is an error run, never an outcome; so two error pages cannot count as identical (tested against a wrong URL: both runs errored);
- a page and mode with no successful run, or with more than max(1, 5 percent) failed runs, fails the run;
- if `pmset -g log` shows a host Sleep entry between start and end, `run.sh` exits 3 and the output is discarded. A sleeping host pauses the VM, which changes timing-dependent results.

Output is staged in `.staging/` and moved into `results/` only after the host-sleep check accepts the run.

## How to run

```
measurements/browser-determinism/run.sh --quick   # 5 runs per page per mode, about 2 minutes, output in .quick-results/ (untracked)
measurements/browser-determinism/run.sh           # 100 runs per page per mode, about 20 minutes, output in results/
RESULTS_DIR=results-repeat measurements/browser-determinism/run.sh   # a repeat of the full run in its own folder
```

`run.sh` creates the VM if missing, provisions it (`vm/provision.sh`: pinned Node, Playwright, both browsers, font and TodoMVC, downloaded once; later runs use no network), copies scripts in and results out with `limactl` (no mounts), and stops again a VM it had to start. Run it under `caffeinate -i` and on mains power for long runs. `harness/regroup.js DIR` recomputes the three measures and `table.md` of a results folder from its `runs.jsonl`.

## Which control works in which build

Observed in the quick runs of Playwright 1.65.1 and Chromium 159.0.8154.6 on arm64 Linux; the exact output is `controls.log` and `controls.json` of every run (so it will be in `results/` after the full run).

| control | chromium (full, new headless) | chrome-headless-shell |
|---|---|---|
| `page.clock` install, pauseAt, runFor | works | works |
| `routeFromHAR` | works | works |
| `Emulation.setVirtualTimePolicy` (pause, budget, `virtualTimeBudgetExpired`) | works | works |
| `HeadlessExperimental.beginFrame` | fails: `'HeadlessExperimental.beginFrame' wasn't found`, with and without the flags | without `--enable-begin-frame-control`: fails, `Command is only supported if BeginFrameControl is enabled.`; with it: works |
| `page.screenshot()` with `--enable-begin-frame-control` | works (flag has no effect) | fails: does not return (10 s timeout) |
| `page.screenshot()` with `--deterministic-mode` alone | works | fails: does not return (10 s timeout) |
| `--js-flags=--random-seed=42` fixes `Math.random` | works | works |
| ... also fixes `crypto.getRandomValues` | no | no |
| launch with `--deterministic-mode` | works | works |

Frame control exists only in the headless-shell build, which is why mode 4 is the only mode with it. The `--deterministic-mode` row suggests that flag turns on begin-frame control (hypothesis: only its effect on screenshots was observed, not what else it does).

## Provisional observations (not backed by committed results)

From discarded full runs and quick runs; shares are "identical to the first run" of 100 and some swung between runs, which the three measures above were added to resolve. Read them as leads.

- With no controls (modes 1, 1s) `timers`, `random` and `slow` were identical to the first run in 1 of 100 runs; `static` was identical in all, apart from a 404 console line that appeared in a few runs (hypothesis: Chromium's favicon request is a race with the capture; the server has no favicon).
- Recorded replay (2) fixed nothing visible on `timers` and `random`. On `slow` it left the arrival order of answers varying, which suggests the browser's scheduling decides it (not isolated). On `app` it left the page differing every run through the `Date`-based ids.
- Playwright clock plus seeded random (3): `random` and `slow` mostly agreed. Remaining differences seen: a one-digit `performance.now` difference on `random`; the CSS animation box on `timers` (hypothesis: CSS animations run on the compositor timeline, which the Playwright clock does not control); attribute state and a console line on `app`.
- Virtual time with frame control (4): `timers` and `app` agreed in nearly all runs. `random` differed through `crypto` (the V8 seed does not fix it), which mode 5 removed. `slow` still varied (hypothesis: arrival order of answers is outside all four controls).
- Failures seen: load never delivered in virtual-time modes (fixed by granting frames until `load`); `Page.captureScreenshot` "Unable to capture screenshot" once in a few thousand runs.
- Run-to-run: `slow` in modes 3s, 4n and 5 gave very different first-run shares in two full runs. Recomputed with the largest group on one of them, the swings were mostly the first-run artefact (for example `slow` mode 5: identical to first 1, largest group 78 of 100). Whether the largest group itself swings between runs is not established; that needs the repeat.

## Run history (why `results/` is empty)

1. A first full run overlapped host sleep (VM paused) and was discarded unanalysed. A second, started after a wrong "host held awake" statement, was also paused and discarded.
2. A full run completed, but its analysis ran out of memory (fixed in `harness/analyze.js`); I then deleted its output folder.
3. A full run with the page-load check completed with the old load wait; it was replaced after 7 failed runs in `app` mode 5 showed a load-wait flaw (fixed in `harness/run.js`).
4. A full run and a repeat were started with the final code and stopped after seconds because the host was about to sleep on battery power. The repeat of the full run has therefore not been done.

## What this does not cover

- One machine (Apple M4 Max, Lima `vz` guest, software rendering), two runs at a time while other slices also use the machine; the final numbers are to be re-run alone.
- Chromium 159.0.8154.6 on arm64 Linux only. Identical pixels across machines, GPUs or other builds were not tested.
- Five pages. Images, iframes, WebSockets, workers, `fetch` timeouts or a recording that does not match the page's requests were not tested.
- Causes are hypotheses unless a saved result isolates them; the saved examples of differences (`results/examples/`) come with the full run.
- The mode 4 frame loop produces a frame per 16 ms of virtual time, not Chromium's own cadence.
