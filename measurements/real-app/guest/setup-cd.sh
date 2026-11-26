#!/bin/bash
# Setup for stages C and D, run as root after setup.sh while the route out is open.
#   setup-cd.sh KEY
# Builds slice 3's boundary and clock and random control from the sources run.sh copied
# to /opt/mf-cd/record-replay, and installs the Playwright version slice 4's harness
# (copied to /opt/mf-cd/harness) was measured with, beside it, with its browsers. KEY
# (from run.sh: a hash of this file and of slice 3's sources) names the marker, so a
# change to either redoes the setup. Starts nothing.
set -euo pipefail
KEY=${1:?usage: setup-cd.sh KEY}
[[ $KEY =~ ^[0-9a-f]+$ ]] || { echo "[setup-cd] the key is hexadecimal" >&2; exit 2; }
MARK=/var/lib/mf/setup-cd-$KEY
[ -e "$MARK" ] && exit 0
[ -e /var/lib/mf/setup-v2 ] || { echo "[setup-cd] setup.sh has not run" >&2; exit 1; }

# Slice 4's harness was measured with this Playwright (its vm/provision.sh).
PLAYWRIGHT_VERSION=1.65.1
CD=/opt/mf-cd

export DEBIAN_FRONTEND=noninteractive
printf '#!/bin/sh\nexit 101\n' > /usr/sbin/policy-rc.d; chmod 755 /usr/sbin/policy-rc.d
trap 'rm -f /usr/sbin/policy-rc.d' EXIT
apt-get update -qq
apt-get install -y -qq --no-install-recommends golang-go gcc libc6-dev python3-psycopg2 >/dev/null

# The boundary (Go, standard library only, built to link no C code) and the preload library.
export GOCACHE=/var/cache/mf-go/build GOPATH=/var/cache/mf-go/path GOFLAGS=-mod=mod
(cd "$CD/record-replay/src/go" && go build -tags netgo,osusergo -trimpath -o "$CD/boundary.new" ./cmd/boundary)
mv "$CD/boundary.new" "$CD/boundary"
gcc -O2 -Wall -fPIC -shared -U_FORTIFY_SOURCE -o "$CD/libctl.so.new" "$CD/record-replay/src/ctl/preload.c" -ldl -lpthread
mv "$CD/libctl.so.new" "$CD/libctl.so"
chmod 755 "$CD/boundary" "$CD/libctl.so"

# Playwright beside the harness, so that its require('playwright') finds this version;
# installed beside its place and moved there whole.
if [ "$(node -p "require('$CD/node_modules/playwright/package.json').version" 2>/dev/null)" != "$PLAYWRIGHT_VERSION" ]; then
  rm -rf "$CD/pw.new"
  mkdir "$CD/pw.new"
  (cd "$CD/pw.new" && echo '{"private":true}' > package.json \
    && npm install --no-fund --no-audit --ignore-scripts "playwright@$PLAYWRIGHT_VERSION" >/dev/null)
  rm -rf "$CD/node_modules" "$CD/package.json" "$CD/package-lock.json"
  mv "$CD/pw.new/node_modules" "$CD/node_modules"
  mv "$CD/pw.new/package.json" "$CD/pw.new/package-lock.json" "$CD/"
  rm -rf "$CD/pw.new"
fi
mkdir -p "$CD/browsers"
PLAYWRIGHT_BROWSERS_PATH=$CD/browsers "$CD/node_modules/.bin/playwright" install --with-deps chromium chromium-headless-shell >/dev/null
chmod -R a+rX "$CD"

rm -f /var/lib/mf/setup-cd-*
touch "$MARK"
