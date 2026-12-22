#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LOCK_DIR="$ROOT/.cargo-lock"

cleanup() {
  if [ -f "$LOCK_DIR/pid" ] && [ "$(cat "$LOCK_DIR/pid" 2>/dev/null || true)" = "$$" ]; then
    rm -rf "$LOCK_DIR" 2>/dev/null || true
  fi
}

while ! mkdir "$LOCK_DIR" 2>/dev/null; do
  holder_pid="$(cat "$LOCK_DIR/pid" 2>/dev/null || true)"
  if [ -n "$holder_pid" ]; then
    if ! kill -0 "$holder_pid" 2>/dev/null; then
      rm -rf "$LOCK_DIR" 2>/dev/null || true
      continue
    fi
  else
    if ! pgrep -f "cargo (test|clippy|check|build)" >/dev/null 2>&1; then
      rm -rf "$LOCK_DIR" 2>/dev/null || true
      continue
    fi
  fi
  sleep 1
done

echo "$$" > "$LOCK_DIR/pid"
trap cleanup EXIT INT TERM

cd "$ROOT"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
cargo "$@"
