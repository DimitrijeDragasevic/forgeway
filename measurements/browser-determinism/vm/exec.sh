#!/usr/bin/env bash
# Runs INSIDE the VM: executes a command with the pinned Node and the Playwright browsers on the path.
export PATH=/usr/local/bin:$PATH
export PLAYWRIGHT_BROWSERS_PATH=$HOME/pw-browsers
cd "$HOME/bd" || exit 1
exec "$@"
