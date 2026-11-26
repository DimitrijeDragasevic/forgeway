#!/usr/bin/env bash
# Runs INSIDE the VM. Idempotent. Installs pinned Node, Playwright and chrome-headless-shell (the build that has
# HeadlessExperimental.beginFrame). After this, no run needs the network.
set -euo pipefail
NODE_VERSION=22.11.0
PW_VERSION=1.65.1
export PATH=/usr/local/bin:$PATH
export PLAYWRIGHT_BROWSERS_PATH=$HOME/pw-browsers
ROOT=$HOME/ba

if ! command -v node >/dev/null || [ "$(node -v)" != "v$NODE_VERSION" ]; then
  sudo apt-get update -qq
  sudo apt-get install -y -qq curl xz-utils ca-certificates fontconfig >/dev/null
  cd /tmp
  curl -fsSLO "https://nodejs.org/dist/v$NODE_VERSION/node-v$NODE_VERSION-linux-arm64.tar.xz"
  sudo tar -C /usr/local --strip-components=1 -xJf "node-v$NODE_VERSION-linux-arm64.tar.xz"
fi
mkdir -p "$ROOT" && cd "$ROOT"
[ -f package.json ] || npm init -y >/dev/null
if [ ! -d node_modules/playwright ] || [ "$(node -p "require('playwright/package.json').version")" != "$PW_VERSION" ]; then
  npm i --save-exact playwright@$PW_VERSION >/dev/null 2>&1
fi
shells=$(find "$PLAYWRIGHT_BROWSERS_PATH" -maxdepth 1 -name 'chromium_headless_shell*' 2>/dev/null) || shells=
if [ -z "$shells" ]; then
  sudo env PATH="$PATH" npx playwright install-deps chromium >/dev/null 2>&1
  npx playwright install chromium-headless-shell >/dev/null 2>&1
fi
echo provisioned
