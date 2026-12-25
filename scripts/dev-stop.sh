#!/usr/bin/env bash
# Stop all local Forgeway development servers started by ./scripts/dev-start.sh.
#
# Usage:
#   ./scripts/dev-stop.sh
set -euo pipefail

SCRIPT_DIR="$(cd -P "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$(cd -P "$SCRIPT_DIR/.." && pwd -P)"
DEV_DIR="$REPO_ROOT/.forgeway/dev"

STOPPED=0

stop_pid_file() {
  local label="$1"
  local pid_file="$2"
  local expected_pattern="$3"

  [ -f "$pid_file" ] || return 0
  local pid
  pid="$(cat "$pid_file" 2>/dev/null || true)"
  rm -f "$pid_file"

  [[ "$pid" =~ ^[0-9]+$ ]] || return 0
  if ! kill -0 "$pid" 2>/dev/null; then
    return 0
  fi

  local cmd
  cmd="$(ps -p "$pid" -o command= 2>/dev/null || true)"
  if [[ "$cmd" != *"$expected_pattern"* ]]; then
    return 0
  fi

  kill -TERM "$pid" 2>/dev/null || true
  local tries=0
  while [ "$tries" -lt 25 ]; do
    if ! kill -0 "$pid" 2>/dev/null; then
      break
    fi
    sleep 0.1
    tries=$((tries + 1))
  done

  if kill -0 "$pid" 2>/dev/null; then
    kill -KILL "$pid" 2>/dev/null || true
  fi

  echo "Stopped $label (PID $pid)"
  STOPPED=$((STOPPED + 1))
}

stop_pid_file "Vite HMR frontend" "$DEV_DIR/vite.pid" "vite"
stop_pid_file "Forgeway UI backend" "$DEV_DIR/backend.pid" "forgeway"
stop_pid_file "Forgeway AWS emulator" "$DEV_DIR/emulator.pid" "forgeway"

rm -f "$DEV_DIR/state.env"

if [ "$STOPPED" -eq 0 ]; then
  echo "No Forgeway dev server processes were running."
fi
