#!/usr/bin/env bash
# Runs INSIDE the VM. Usage: measure.sh quick|full
# Output goes to ~/bd/res/<tag>/ (summary, examples, runs.jsonl, har/, controls.json, versions.txt).
set -euo pipefail
TAG=${1:?quick|full}
case "$TAG" in
  quick) RUNS=${RUNS:-5} ;;
  full)  RUNS=${RUNS:-100} ;;
  *) echo "usage: measure.sh quick|full" >&2; exit 2 ;;
esac
MODES=${MODES:-1,2,3,4,1s,2s,3s,4n,5}
CONC=${CONC:-2}
export PATH=/usr/local/bin:$PATH PLAYWRIGHT_BROWSERS_PATH=$HOME/pw-browsers
cd "$HOME/bd"
pkill -9 -f "node harness/run.js" || true   # a run abandoned earlier must not keep writing into our output
pkill -9 chrome || true
RUN=$HOME/bd/out/$TAG; RES=$HOME/bd/res/$TAG
rm -rf "$RUN" "$RES"; mkdir -p "$RUN" "$RES/har"

bash vm/server.sh start
node harness/record-har.js --out "$RES/har"

{
  echo "date: $(date -u +%FT%TZ)"
  echo "uname: $(uname -srm)"; echo "os: $(. /etc/os-release; echo "$PRETTY_NAME")"
  echo "cpus: $(nproc)  memory_mb: $(free -m | awk '/Mem:/{print $2}')  timezone: $(cat /etc/timezone 2>/dev/null || date +%Z)"
  echo "node: $(node -v)"
  echo "playwright: $(node -p "require('playwright/package.json').version")"
  echo "pngjs: $(node -p "require('pngjs/package.json').version")"
  echo "font: @fontsource/inter $(node -p "require('@fontsource/inter/package.json').version") (latin 400 woff2)"
  echo "real application: TodoMVC, examples/vanillajs from npm package $(cat site/vendor/todomvc/VERSION)"
  echo "runs per page per mode: $RUNS  modes: $MODES  concurrency: $CONC"
} > "$RES/versions.txt"

HAR_DIR="$RES/har" node harness/controls.js --out "$RES/controls.json" | tee "$RES/controls.log"
node -e "const c=require('$RES/controls.json');for(const [k,v] of Object.entries(c.builds))console.log('browser '+k+': '+v)" >> "$RES/versions.txt"

node harness/run.js --modes "$MODES" --runs "$RUNS" --conc "$CONC" --out "$RUN" --har "$RES/har"
node harness/analyze.js --in "$RUN" --out "$RES"
