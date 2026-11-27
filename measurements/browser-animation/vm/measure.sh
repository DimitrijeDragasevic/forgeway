#!/usr/bin/env bash
# Runs INSIDE the VM. Usage: measure.sh quick|full SOURCES_HASH
# SOURCES_HASH is the sources hash run.sh records in source.txt. It goes into summary.json with the Node, Playwright and
# browser versions, so that harness/compare.js can refuse two series of different sources or builds.
# Writes ~/ba/res/<tag>/: tests.txt (the slice's offline Node tests, run here first), versions.txt, summary.json,
# table.md, checks.txt, runs.jsonl and examples/. Raw per-run files stay in ~/ba/out/<tag>/. run.sh keeps this
# script's output as measure.log.
# Exit status: 0 when every step ran and every check passed, 1 when a test, a step or a check failed, 2 on a usage
# error (a full run with RUNS set, as a full run has a fixed number; no sources hash) or outside the VM. run.sh copies
# res/<tag> out in every case.
set -euo pipefail
TAG=${1:?quick|full}
if [ "$TAG" = full ] && [ -n "${RUNS:-}" ]; then echo "measure.sh: a full run takes no RUNS (it is set to $RUNS); unset it" >&2; exit 2; fi
SOURCES_HASH=${2:-}
[[ "$SOURCES_HASH" =~ ^[0-9a-f]{64}$ ]] || { echo "measure.sh: the second argument must be the sources hash run.sh records (64 hex digits)" >&2; exit 2; }
export PATH=/usr/local/bin:$PATH PLAYWRIGHT_BROWSERS_PATH=$HOME/pw-browsers
# Everything below stops processes and deletes output: only inside the VM.
[ "$(uname -s)" = Linux ] || { echo "measure.sh runs inside the VM (uname: $(uname -s))" >&2; exit 2; }
cd "$HOME/ba"
case "$TAG" in
  quick) RUNS=${RUNS:-$(node -p "require('./harness/lib').QUICK_RUNS")} ;;
  full)  RUNS=$(node -p "require('./harness/lib').FULL_RUNS") ;;
  *) echo "usage: measure.sh quick|full SOURCES_HASH" >&2; exit 2 ;;
esac
pkill -9 -f "node harness/" || true   # a run abandoned earlier must not keep writing into this output
pkill -9 -f chrome-headless-shell || true
RUN=$HOME/ba/out/$TAG; RES=$HOME/ba/res/$TAG
rm -rf "$RUN" "$RES"; mkdir -p "$RUN" "$RES"
trap 'bash vm/server.sh stop' EXIT

# the checks and the driver are proven on stand-ins before they judge a real series
bash test/offline.sh --node 2>&1 | tee "$RES/tests.txt"

# the build summary.json records. The browser's version is not read here: each run records the version of the browser
# it launched (lib.js runOne), and analyze.js takes it from the records. The binary is the one every run launches.
SHELL_BIN=$(node -p "require('./harness/lib').shellPath()")
NODE_V=$(node -v); PW_V=$(node -p "require('playwright/package.json').version")

bash vm/server.sh start
{
  echo "date: $(date -u +%FT%TZ)"
  echo "uname: $(uname -srm)"; echo "os: $(. /etc/os-release; echo "$PRETTY_NAME")"
  echo "cpus: $(nproc)  memory_mb: $(free -m | awk '/Mem:/{print $2}')  system time zone: UTC offset $(date +%z) (the zone's name is not recorded; every browser context sets UTC)"
  echo "node: $NODE_V"
  echo "playwright: $PW_V"
  echo "browser: ~/${SHELL_BIN#"$HOME"/} (its version, as each run's browser reports it, is in summary.json under build)"
  echo "sources hash: $SOURCES_HASH"
  echo "runs per cell: $RUNS  concurrency: 1"
  node -p "const L=require('./harness/lib');'constants: fixed epoch '+new Date(L.FIXED_EPOCH_MS).toISOString()+', frame '+L.FRAME_MS+' ms, navigation '+L.NAV_VT_MS+' virtual ms with no frame, '+L.SETTLE_FRAMES+' frames then the capture frame, flags '+L.LAUNCH_ARGS.join(' ')"
  node -p "const L=require('./harness/lib');L.VARIANT_KEYS.map(k=>'variant '+k+': '+L.VARIANTS[k].adds).join('\n')"
} > "$RES/versions.txt"

node harness/run.js --runs "$RUNS" --out "$RUN"
node harness/analyze.js --in "$RUN" --out "$RES" --runs "$RUNS" --tag "$TAG" \
  --sources "$SOURCES_HASH" --node "$NODE_V" --playwright "$PW_V"
