#!/usr/bin/env bash
# The harness job of the local CI run (.github/workflows/harness.yml): runs the lib.sh self-tests,
# builds the release binary, and runs stages 1..proven against it. Stages from 2 on need a VM,
# so --vm is passed once proven reaches 2. run.sh fetches the pinned engines itself.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$ROOT"

proven="$(tr -d '[:space:]' < harness/proven)"
case "$proven" in
  '' | *[!0-9]*)
    echo "harness/proven must be a non-negative integer, got: $proven" >&2
    exit 1
    ;;
esac

bash harness/lib-test.sh
if [ "$proven" -eq 0 ]; then
  exit 0
fi

cargo build --release -p fw-cli
if [ "$proven" -ge 2 ]; then
  bash harness/run.sh "$proven" --binary target/release/forgeway --vm
else
  bash harness/run.sh "$proven" --binary target/release/forgeway
fi
