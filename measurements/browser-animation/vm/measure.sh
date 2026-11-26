#!/usr/bin/env bash
# Runs INSIDE the VM. Usage: measure.sh quick|full
# Writes ~/ba/res/<tag>/: tests.txt (the slice's offline Node tests, run here first), versions.txt, summary.json,
# table.md, checks.txt, runs.jsonl and examples/. Raw per-run files stay in ~/ba/out/<tag>/. run.sh keeps this
# script's output as measure.log.
# Exit status: 0 when every step ran and every check passed, 1 when a test, a step or a check failed, 2 on a usage
# error (a full run with RUNS set: a full run has a fixed number) or outside the VM. run.sh copies res/<tag> out in
# every case.
set -euo pipefail
TAG=${1:?quick|full}
if [ "$TAG" = full ] && [ -n "${RUNS:-}" ]; then echo "measure.sh: a full run takes no RUNS (it is set to $RUNS); unset it" >&2; exit 2; fi
export PATH=/usr/local/bin:$PATH PLAYWRIGHT_BROWSERS_PATH=$HOME/pw-browsers
# Everything below stops processes and deletes output: only inside the VM.
[ "$(uname -s)" = Linux ] || { echo "measure.sh runs inside the VM (uname: $(uname -s))" >&2; exit 2; }
cd "$HOME/ba"
case "$TAG" in
  quick) RUNS=${RUNS:-$(node -p "require('./harness/lib').QUICK_RUNS")} ;;
  full)  RUNS=$(node -p "require('./harness/lib').FULL_RUNS") ;;
  *) echo "usage: measure.sh quick|full" >&2; exit 2 ;;
esac
pkill -9 -f "node harness/" || true   # a run abandoned earlier must not keep writing into this output
pkill -9 -f chrome-headless-shell || true
RUN=$HOME/ba/out/$TAG; RES=$HOME/ba/res/$TAG
rm -rf "$RUN" "$RES"; mkdir -p "$RUN" "$RES"
trap 'bash vm/server.sh stop' EXIT

# the checks and the driver are proven on stand-ins before they judge a real series
bash test/offline.sh --node 2>&1 | tee "$RES/tests.txt"

bash vm/server.sh start
SHELL_BIN=$(find "$PLAYWRIGHT_BROWSERS_PATH" -path '*chrome-headless-shell-linux-arm64/chrome-headless-shell' -type f | head -1)
{
  echo "date: $(date -u +%FT%TZ)"
  echo "uname: $(uname -srm)"; echo "os: $(. /etc/os-release; echo "$PRETTY_NAME")"
  echo "cpus: $(nproc)  memory_mb: $(free -m | awk '/Mem:/{print $2}')  system timezone: $(cat /etc/timezone 2>/dev/null || date +%Z) (every browser context sets UTC)"
  echo "node: $(node -v)"
  echo "playwright: $(node -p "require('playwright/package.json').version")"
  echo "browser: $("$SHELL_BIN" --version 2>/dev/null || echo "chrome-headless-shell, version not read") ($SHELL_BIN)"
  echo "runs per cell: $RUNS  concurrency: 1"
  node -p "const L=require('./harness/lib');'constants: fixed epoch '+new Date(L.FIXED_EPOCH_MS).toISOString()+', frame '+L.FRAME_MS+' ms, navigation '+L.NAV_VT_MS+' virtual ms with no frame, '+L.SETTLE_FRAMES+' frames then the capture frame, flags '+L.LAUNCH_ARGS.join(' ')"
  node -p "const L=require('./harness/lib');L.VARIANT_KEYS.map(k=>'variant '+k+': '+L.VARIANTS[k].adds).join('\n')"
} > "$RES/versions.txt"

node harness/run.js --runs "$RUNS" --out "$RUN"
node harness/analyze.js --in "$RUN" --out "$RES" --runs "$RUNS" --tag "$TAG"
