#!/usr/bin/env bash
# Runs INSIDE the VM. Usage: measure.sh quick|full
# Writes ~/bd/res/<tag>/: replay-order-test.txt, har/, controls.json, versions.txt, summary.json, table.md, checks.txt, runs.jsonl and
# examples/. Raw per-run files stay in ~/bd/out/<tag>/. run.sh keeps this script's output as measure.log.
# Exit status: 0 when every step ran and every check passed, 1 when a check failed or a step failed.
# run.sh copies res/<tag> out in every case.
set -euo pipefail
TAG=${1:?quick|full}
export PATH=/usr/local/bin:$PATH PLAYWRIGHT_BROWSERS_PATH=$HOME/pw-browsers
cd "$HOME/bd"
# GAP_RUNS: runs per gap and build in the controls' release-gap series; STALL_RUNS: runs of the total-order row
case "$TAG" in
  quick) RUNS=${RUNS:-5}; GAP_RUNS=20; STALL_RUNS=3 ;;
  full)  RUNS=${RUNS:-$(node -p "require('./harness/lib').FULL_RUNS")}; GAP_RUNS=200; STALL_RUNS=10 ;;
  *) echo "usage: measure.sh quick|full" >&2; exit 2 ;;
esac
MODES=${MODES:-$(node -p "require('./harness/lib').MODE_KEYS.join(',')")}
CONC=${CONC:-2}
pkill -9 -f "node harness/" || true   # a run abandoned earlier must not keep writing into this output
pkill -9 -f "node test/" || true
pkill -9 chrome || true
RUN=$HOME/bd/out/$TAG; RES=$HOME/bd/res/$TAG
rm -rf "$RUN" "$RES"; mkdir -p "$RUN" "$RES/har"
trap 'bash vm/server.sh stop' EXIT

# the replay's own test: a real page consumes the answers in the order they are released (test/replay-order.js)
node test/replay-order.js --runs 20 | tee "$RES/replay-order-test.txt"
bash vm/server.sh start
node harness/record-har.js --out "$RES/har"

{
  echo "date: $(date -u +%FT%TZ)"
  echo "uname: $(uname -srm)"; echo "os: $(. /etc/os-release; echo "$PRETTY_NAME")"
  echo "cpus: $(nproc)  memory_mb: $(free -m | awk '/Mem:/{print $2}')  system timezone: $(cat /etc/timezone 2>/dev/null || date +%Z) (every browser context sets UTC)"
  echo "node: $(node -v)"
  echo "playwright: $(node -p "require('playwright/package.json').version")"
  echo "pngjs: $(node -p "require('pngjs/package.json').version")"
  echo "font: @fontsource/inter $(node -p "require('@fontsource/inter/package.json').version") (latin 400 woff2)"
  echo "real application: TodoMVC, examples/vanillajs and learn.json from npm package $(cat site/vendor/todomvc/VERSION)"
  echo "runs per page per mode: $RUNS  modes: $MODES  concurrency: $CONC"
  echo "controls series: $GAP_RUNS runs per release gap and build, $STALL_RUNS runs of the total-order row"
  node -p "const L=require('./harness/lib');'constants: fixed epoch '+new Date(L.FIXED_EPOCH_MS).toISOString()+', frame '+L.FRAME_MS+' ms, step '+L.STEP_MS+' ms, navigation '+L.NAV_VT_MS+' virtual ms, ready '+L.READY_VT_MS+' virtual ms, ordered-replay wait '+L.ORDER_WAIT_MS+' ms, ordered-replay release gap '+L.RELEASE_GAP_MS+' ms of host time after each fulfil, renderer-made types: '+[...L.RENDERER_TYPES].join(' ')"
  node -p "const L=require('./harness/lib');L.MODE_KEYS.map(k=>[k,L.MODES[k]]).map(([k,m])=>'mode '+k+' (base '+(m.base||'none')+', flags: '+(L.modeArgs(m).join(' ')||'none')+'): '+m.adds).join('\n')"
} > "$RES/versions.txt"

HAR_DIR="$RES/har" node harness/controls.js --out "$RES/controls.json" --gap-runs "$GAP_RUNS" --stall-runs "$STALL_RUNS"
node -e "const c=require('$RES/controls.json');for(const [k,v] of Object.entries(c.builds))console.log('browser '+k+': '+v);
  for(const g of c.gapSeries)console.log('release gap series, '+g.build+' build, gap '+g.gapMs+' ms, '+g.runs+' runs of slow: consumed in release order '+g.consumedInReleaseOrder+', distinct console orders '+g.distinctConsoleOrders+', largest group '+g.largestGroup+', failed '+g.failed)" >> "$RES/versions.txt"

node harness/run.js --modes "$MODES" --runs "$RUNS" --conc "$CONC" --out "$RUN" --har "$RES/har"
node harness/analyze.js --in "$RUN" --out "$RES" --runs "$RUNS" --tag "$TAG"
