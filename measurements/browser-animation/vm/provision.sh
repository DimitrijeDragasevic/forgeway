#!/usr/bin/env bash
# Runs INSIDE the VM. Idempotent. Installs pinned Node, Playwright and chrome-headless-shell (the build that has
# HeadlessExperimental.beginFrame). After this, no run needs the network.
set -euo pipefail
NODE_VERSION=22.11.0
PW_VERSION=1.65.1
export PATH=/usr/local/bin:$PATH
export PLAYWRIGHT_BROWSERS_PATH=$HOME/pw-browsers
ROOT=$HOME/ba
# The installers' output stays in the VM: apt's (debconf, needrestart) names the VM user, which is the host user, and
# run.sh keeps this script's output in measure.log. A failed step prints the log's tail, and its run is rejected.
LOG=$HOME/provision.log
step() { "$@" >>"$LOG" 2>&1 || { echo "provision: failed: $*; the end of ~/provision.log:" >&2; tail -n 40 "$LOG" >&2; exit 1; }; }

if ! command -v node >/dev/null || [ "$(node -v)" != "v$NODE_VERSION" ]; then
  step sudo apt-get update -qq
  step sudo apt-get install -y -qq curl xz-utils ca-certificates fontconfig
  cd /tmp
  step curl -fsSLO "https://nodejs.org/dist/v$NODE_VERSION/node-v$NODE_VERSION-linux-arm64.tar.xz"
  step sudo tar -C /usr/local --strip-components=1 -xJf "node-v$NODE_VERSION-linux-arm64.tar.xz"
fi
mkdir -p "$ROOT" && cd "$ROOT"
[ -f package.json ] || step npm init -y
if [ ! -d node_modules/playwright ] || [ "$(node -p "require('playwright/package.json').version")" != "$PW_VERSION" ]; then
  step npm i --save-exact playwright@$PW_VERSION
fi
shells=$(find "$PLAYWRIGHT_BROWSERS_PATH" -maxdepth 1 -name 'chromium_headless_shell*' 2>/dev/null) || shells=
if [ -z "$shells" ]; then
  step sudo env PATH="$PATH" npx playwright install-deps chromium
  step npx playwright install chromium-headless-shell
fi
echo provisioned
