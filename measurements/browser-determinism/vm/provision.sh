#!/usr/bin/env bash
# Runs INSIDE the VM. Idempotent. Installs pinned Node, Playwright + both Chromium builds,
# and fetches the pinned third-party assets (web font, TodoMVC) once. After this, no run needs the network.
set -euo pipefail
NODE_VERSION=22.11.0
PW_VERSION=1.65.1
PNGJS_VERSION=7.0.0
FONT_PKG=@fontsource/inter@5.3.0
TODOMVC_PKG=todomvc@0.1.1
export PATH=/usr/local/bin:$PATH
export PLAYWRIGHT_BROWSERS_PATH=$HOME/pw-browsers
ROOT=$HOME/bd

if ! command -v node >/dev/null || [ "$(node -v)" != "v$NODE_VERSION" ]; then
  sudo apt-get update -qq
  sudo apt-get install -y -qq curl xz-utils ca-certificates fontconfig diffutils >/dev/null
  cd /tmp
  curl -fsSLO "https://nodejs.org/dist/v$NODE_VERSION/node-v$NODE_VERSION-linux-arm64.tar.xz"
  sudo tar -C /usr/local --strip-components=1 -xJf "node-v$NODE_VERSION-linux-arm64.tar.xz"
fi
mkdir -p "$ROOT" && cd "$ROOT"
[ -f package.json ] || npm init -y >/dev/null
if [ ! -d node_modules/playwright ] || [ "$(node -p "require('playwright/package.json').version")" != "$PW_VERSION" ] || [ ! -d node_modules/pngjs ] || [ ! -d node_modules/@fontsource/inter ]; then
  npm i --save-exact playwright@$PW_VERSION pngjs@$PNGJS_VERSION $FONT_PKG >/dev/null 2>&1
fi
if ! grep -q headless_shell <<<"$(ls "$PLAYWRIGHT_BROWSERS_PATH" 2>/dev/null)" || ! grep -q '^chromium-' <<<"$(ls "$PLAYWRIGHT_BROWSERS_PATH")"; then
  sudo env PATH="$PATH" npx playwright install-deps chromium >/dev/null 2>&1
  npx playwright install chromium chromium-headless-shell >/dev/null 2>&1
fi
mkdir -p site/vendor
cp node_modules/@fontsource/inter/files/inter-latin-400-normal.woff2 site/vendor/inter-400.woff2
# TodoMVC's vanillajs example as published, plus the package's learn.json, which the example's base.js requests
# from the page's own folder (/app/learn.json) to draw its sidebar.
if [ ! -f site/vendor/todomvc/learn.json ] || [ "$(cat site/vendor/todomvc/VERSION 2>/dev/null)" != "$TODOMVC_PKG" ]; then
  rm -rf site/vendor/todomvc /tmp/tm && mkdir -p /tmp/tm site/vendor/todomvc
  (cd /tmp/tm && npm pack $TODOMVC_PKG >/dev/null && tar xzf todomvc-*.tgz package/examples/vanillajs package/learn.json)
  cp -r /tmp/tm/package/examples/vanillajs/index.html /tmp/tm/package/examples/vanillajs/js \
    /tmp/tm/package/examples/vanillajs/bower_components /tmp/tm/package/learn.json site/vendor/todomvc/
  echo "$TODOMVC_PKG" > site/vendor/todomvc/VERSION
fi
echo provisioned
