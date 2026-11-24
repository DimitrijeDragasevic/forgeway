#!/usr/bin/env bash
# Runs INSIDE the VM. Usage: measure.sh quick|full [RECORDINGS_DIR]
# Writes ~/bd/res/<tag>/: replay-queue-test.txt, replay-order-test.txt, har/ (the recordings: recordings.json,
# recordings.md, <page>/rK.har), har-hash.json (the SHA-256 of each file of har/ and one over them all), controls.json,
# versions.txt, tryout.json, controls.json, controls-checks.txt, summary.json, table.md, checks.txt, runs.jsonl and
# examples/; and tryout-stopped.txt, with the reason, when the tryout stopped the run. Raw per-run files stay in
# ~/bd/out/<tag>/. run.sh keeps this script's output as measure.log.
# With RECORDINGS_DIR (the har/ directory of an earlier run, next to that run's har-hash.json and tryout.json; run.sh
# --repeat): before anything else runs, every recording that its recordings.json names must exist and every file must
# have the SHA-256 of that run's har-hash.json (recordings.js --verify), or the script exits 2. Then that run's
# recordings are copied into har/ and replayed, no live series is recorded, and the tryout stops the run if the cells
# it leaves out are not that run's.
# The tryout (run.js tryout) runs right after the recordings, before the controls: it needs only the recordings and
# the server, so a run it stops ends before the long control series.
# Exit status: 0 when every step ran and every check passed, 1 when a check failed or a step failed, 2 on a usage error
# (a full run with RUNS, MODES or CONC set: a full run has fixed numbers), on recordings that are not the earlier run's,
# or outside the VM. run.sh copies res/<tag> out in every case.
set -euo pipefail
TAG=${1:?quick|full}
FROM=${2:-}
if [ "$TAG" = full ]; then
  for v in RUNS MODES CONC; do [ -z "${!v:-}" ] || { echo "measure.sh: a full run takes no $v (it is set to ${!v}); unset it" >&2; exit 2; }; done
fi
export PATH=/usr/local/bin:$PATH PLAYWRIGHT_BROWSERS_PATH=$HOME/pw-browsers
cd "$HOME/bd"
# VISITS: live visits recorded per page (record-har.js); TRY_RUNS: tryout runs per replay cell (run.js); GAP_RUNS: runs
# per gap, build and recording in the controls' release-gap series; STALL_RUNS: runs of each made-up-order app row;
# VT_VISITS: visits of the row on recordings made under virtual time
case "$TAG" in
  quick) RUNS=${RUNS:-5}; VISITS=5; TRY_RUNS=2; GAP_RUNS=20; STALL_RUNS=3; VT_VISITS=3 ;;
  full)  RUNS=$(node -p "require('./harness/lib').FULL_RUNS"); VISITS=40; TRY_RUNS=3; GAP_RUNS=200; STALL_RUNS=10; VT_VISITS=5 ;;
  *) echo "usage: measure.sh quick|full [RECORDINGS_DIR]" >&2; exit 2 ;;
esac
if [ -n "$FROM" ]; then
  [ -f "$FROM/recordings.json" ] || { echo "measure.sh: $FROM/recordings.json not found" >&2; exit 2; }
  FIRST=$(dirname "$FROM")
  node harness/recordings.js --verify "$FROM" --record "$FIRST/har-hash.json" || { echo "measure.sh: the recordings in $FROM are not the ones the earlier run recorded; nothing was run" >&2; exit 2; }
fi
# Everything below stops processes and deletes output: only inside the VM.
[ "$(uname -s)" = Linux ] || { echo "measure.sh runs inside the VM (uname: $(uname -s))" >&2; exit 2; }
MODES=${MODES:-$(node -p "require('./harness/lib').MODE_KEYS.join(',')")}
CONC=${CONC:-2}
pkill -9 -f "node harness/" || true   # a run abandoned earlier must not keep writing into this output
pkill -9 -f "node test/" || true
pkill -9 chrome || true
RUN=$HOME/bd/out/$TAG; RES=$HOME/bd/res/$TAG
rm -rf "$RUN" "$RES"; mkdir -p "$RUN" "$RES/har"
trap 'bash vm/server.sh stop' EXIT

# the replay's own tests: the release queue (test/replay-queue.js), and a real page consumes the answers in the order
# they are released (test/replay-order.js)
node test/replay-queue.js | tee "$RES/replay-queue-test.txt"
node test/replay-order.js --runs 20 | tee "$RES/replay-order-test.txt"
bash vm/server.sh start
if [ -n "$FROM" ]; then cp -R "$FROM/." "$RES/har/"; echo "recordings: copied from $FROM"
else node harness/record-har.js --out "$RES/har" --visits "$VISITS" --work "$RUN/visits"; fi
node harness/recordings.js --hash "$RES/har" > "$RES/har-hash.json"

{
  echo "date: $(date -u +%FT%TZ)"
  echo "uname: $(uname -srm)"; echo "os: $(. /etc/os-release; echo "$PRETTY_NAME")"
  echo "cpus: $(nproc)  memory_mb: $(free -m | awk '/Mem:/{print $2}')  system timezone: $(cat /etc/timezone 2>/dev/null || date +%Z) (every browser context sets UTC)"
  echo "node: $(node -v)"
  echo "playwright: $(node -p "require('playwright/package.json').version")"
  echo "pngjs: $(node -p "require('pngjs/package.json').version")"
  echo "font: @fontsource/inter $(node -p "require('@fontsource/inter/package.json').version") (latin 400 woff2)"
  echo "real application: TodoMVC, examples/vanillajs and learn.json from npm package $(cat site/vendor/todomvc/VERSION)"
  echo "runs per cell: $RUNS  modes: $MODES  concurrency: $CONC  tryout runs per replay cell: $TRY_RUNS"
  echo "recordings: $(node -p "require('$RES/har/recordings.json').visits") live visits per page$([ -z "$FROM" ] || echo ", copied from the first run")"
  echo "controls series: $GAP_RUNS runs per release gap, build and recording; $STALL_RUNS runs of each made-up-order app row; $VT_VISITS visits recorded under virtual time"
  node -p "const L=require('./harness/lib');'constants: fixed epoch '+new Date(L.FIXED_EPOCH_MS).toISOString()+', frame '+L.FRAME_MS+' ms, step '+L.STEP_MS+' ms, navigation '+L.NAV_VT_MS+' virtual ms, ready '+L.READY_VT_MS+' virtual ms, ordered-replay wait '+L.ORDER_WAIT_MS+' ms, ordered-replay release gap '+L.RELEASE_GAP_MS+' ms of host time after each fulfil, renderer-made types: '+[...L.RENDERER_TYPES].join(' ')"
  node -p "const L=require('./harness/lib');L.MODE_KEYS.map(k=>[k,L.MODES[k]]).map(([k,m])=>'mode '+k+' (base '+(m.base||'none')+', flags: '+(L.modeArgs(m).join(' ')||'none')+'): '+m.adds).join('\n')"
} > "$RES/versions.txt"

node harness/run.js tryout --modes "$MODES" --conc "$CONC" --out "$RUN" --har "$RES/har" --tryout-runs "$TRY_RUNS" --tryout-out "$RES/tryout.json" \
  --stop-out "$RES/tryout-stopped.txt" ${FROM:+--first-tryout "$FIRST/tryout.json"}

HAR_DIR="$RES/har" node harness/controls.js --out "$RES/controls.json" --gap-runs "$GAP_RUNS" --stall-runs "$STALL_RUNS" --vt-visits "$VT_VISITS"
node -e "const c=require('$RES/controls.json');for(const [k,v] of Object.entries(c.builds))console.log('browser '+k+': '+v);
  for(const g of c.gapSeries)console.log('release gap series, '+g.build+' build, '+g.recording+' recording, gap '+g.gapMs+' ms, '+g.runs+' runs of slow: consumed in release order '+g.consumedInReleaseOrder+', distinct console orders '+g.distinctConsoleOrders+', largest group '+g.largestGroup+', failed '+g.failed)" >> "$RES/versions.txt"
# the controls the runs depend on are judged now, before the runs (analyze.js judges them again)
node harness/controls-check.js --controls "$RES/controls.json" --out "$RES/controls-checks.txt"

node harness/run.js long --modes "$MODES" --runs "$RUNS" --conc "$CONC" --out "$RUN" --har "$RES/har" --tryout "$RES/tryout.json"
node harness/analyze.js --in "$RUN" --out "$RES" --runs "$RUNS" --tag "$TAG"
