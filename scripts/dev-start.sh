#!/usr/bin/env bash
# Start the local Makefast development servers (Rust backend API + Vite React HMR).
#
# Usage:
#   ./scripts/dev-start.sh [options]
#
# Options:
#   --root <DIR>          Target project directory (default: repository root)
#   --port <PORT>         Vite HMR frontend port (default: 5173)
#   --backend-port <PORT> Makefast backend API/UI port (default: 8789)
#   --backend-only        Start only `makefast ui` without Vite HMR
#   --with-emulator       Also start the 9-service local AWS emulator (port 4566)
#   --emulator-port <P>   Port for local AWS emulator (default: 4566)
#   --build               Force a fresh `cargo build` before starting
#   -h, --help            Show this help message
set -euo pipefail

SCRIPT_DIR="$(cd -P "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$(cd -P "$SCRIPT_DIR/.." && pwd -P)"

TARGET_ROOT="$REPO_ROOT"
VITE_PORT="${MAKEFAST_VITE_PORT:-5173}"
BACKEND_PORT="${MAKEFAST_BACKEND_PORT:-8789}"
EMULATOR_PORT="${MAKEFAST_EMULATOR_PORT:-4566}"
BACKEND_ONLY=0
WITH_EMULATOR=0
FORCE_BUILD=0

usage() {
  sed -n '2,16p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --root)
      [ "$#" -ge 2 ] || { echo "dev-start.sh: --root requires a directory" >&2; exit 2; }
      TARGET_ROOT="$2"
      shift 2
      ;;
    --port)
      [ "$#" -ge 2 ] || { echo "dev-start.sh: --port requires a port number" >&2; exit 2; }
      VITE_PORT="$2"
      shift 2
      ;;
    --backend-port)
      [ "$#" -ge 2 ] || { echo "dev-start.sh: --backend-port requires a port number" >&2; exit 2; }
      BACKEND_PORT="$2"
      shift 2
      ;;
    --emulator-port)
      [ "$#" -ge 2 ] || { echo "dev-start.sh: --emulator-port requires a port number" >&2; exit 2; }
      EMULATOR_PORT="$2"
      shift 2
      ;;
    --backend-only)
      BACKEND_ONLY=1
      shift
      ;;
    --with-emulator)
      WITH_EMULATOR=1
      shift
      ;;
    --build)
      FORCE_BUILD=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "dev-start.sh: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

mkdir -p "$TARGET_ROOT"
TARGET_ROOT="$(cd -P "$TARGET_ROOT" && pwd -P)"
DEV_DIR="$REPO_ROOT/.makefast/dev"
mkdir -p "$DEV_DIR"

is_matching_pid_alive() {
  local pid_file="$1"
  local pattern="$2"
  [ -f "$pid_file" ] || return 1
  local pid
  pid="$(cat "$pid_file" 2>/dev/null || true)"
  [[ "$pid" =~ ^[0-9]+$ ]] || return 1
  kill -0 "$pid" 2>/dev/null || return 1
  local cmd
  cmd="$(ps -p "$pid" -o command= 2>/dev/null || true)"
  [[ "$cmd" == *"$pattern"* ]]
}

if is_matching_pid_alive "$DEV_DIR/backend.pid" "makefast" || \
   is_matching_pid_alive "$DEV_DIR/vite.pid" "vite"; then
  echo "Makefast dev server is already running."
  if [ -f "$DEV_DIR/state.env" ]; then
    # shellcheck disable=SC1090
    source "$DEV_DIR/state.env"
    if [ "${SAVED_BACKEND_ONLY:-0}" -eq 0 ]; then
      echo "  Frontend (Vite HMR) : http://127.0.0.1:${SAVED_VITE_PORT:-5173}"
    fi
    echo "  Backend Console/API : http://127.0.0.1:${SAVED_BACKEND_PORT:-8789}"
    if [ "${SAVED_WITH_EMULATOR:-0}" -eq 1 ]; then
      echo "  Local AWS Emulator  : http://127.0.0.1:${SAVED_EMULATOR_PORT:-4566}"
    fi
  fi
  echo "Run ./scripts/dev-stop.sh first if you want to restart it."
  exit 0
fi

# Resolve or build the makefast binary (prefer whichever of debug/release is newer).
MAKEFAST_BIN=""
if [ "$FORCE_BUILD" -eq 0 ] && [ -x "$REPO_ROOT/target/release/makefast" ] && [ -x "$REPO_ROOT/target/debug/makefast" ]; then
  if [ "$REPO_ROOT/target/debug/makefast" -nt "$REPO_ROOT/target/release/makefast" ]; then
    MAKEFAST_BIN="$REPO_ROOT/target/debug/makefast"
  else
    MAKEFAST_BIN="$REPO_ROOT/target/release/makefast"
  fi
elif [ "$FORCE_BUILD" -eq 0 ] && [ -x "$REPO_ROOT/target/release/makefast" ]; then
  MAKEFAST_BIN="$REPO_ROOT/target/release/makefast"
elif [ "$FORCE_BUILD" -eq 0 ] && [ -x "$REPO_ROOT/target/debug/makefast" ]; then
  MAKEFAST_BIN="$REPO_ROOT/target/debug/makefast"
else
  echo "Building makefast CLI..."
  bash "$REPO_ROOT/scripts/cargo-safe.sh" build -p mf-cli
  MAKEFAST_BIN="$REPO_ROOT/target/debug/makefast"
fi

if [ "$BACKEND_ONLY" -eq 0 ] && [ ! -d "$REPO_ROOT/ui/node_modules" ]; then
  echo "Installing UI dependencies..."
  (cd "$REPO_ROOT/ui" && npm install)
fi

wait_for_url() {
  local url="$1"
  local pid="$2"
  local log_file="$3"
  local label="$4"
  local tries=0
  while [ "$tries" -lt 40 ]; do
    if ! kill -0 "$pid" 2>/dev/null; then
      echo "dev-start.sh: $label exited prematurely. Log ($log_file):" >&2
      tail -n 25 "$log_file" >&2 || true
      return 1
    fi
    if command -v curl >/dev/null 2>&1; then
      if curl -fsS -o /dev/null "$url" 2>/dev/null; then
        return 0
      fi
    elif grep -q "listening on\|Local:" "$log_file" 2>/dev/null; then
      return 0
    fi
    sleep 0.2
    tries=$((tries + 1))
  done
  echo "dev-start.sh: timed out waiting for $label at $url. Log ($log_file):" >&2
  tail -n 25 "$log_file" >&2 || true
  return 1
}

cleanup_on_failure() {
  bash "$REPO_ROOT/scripts/dev-stop.sh" >/dev/null 2>&1 || true
}

# 1. Optional local AWS 9-service emulator
if [ "$WITH_EMULATOR" -eq 1 ]; then
  : > "$DEV_DIR/emulator.log"
  nohup "$MAKEFAST_BIN" --root "$TARGET_ROOT" aws-emulator --bind "127.0.0.1:${EMULATOR_PORT}" \
    >"$DEV_DIR/emulator.log" 2>&1 </dev/null &
  EMU_PID=$!
  echo "$EMU_PID" > "$DEV_DIR/emulator.pid"
  if ! wait_for_url "http://127.0.0.1:${EMULATOR_PORT}/healthz" "$EMU_PID" "$DEV_DIR/emulator.log" "AWS Emulator"; then
    cleanup_on_failure
    exit 1
  fi
fi

# 2. Makefast backend API & embedded console
: > "$DEV_DIR/backend.log"
nohup "$MAKEFAST_BIN" --root "$TARGET_ROOT" ui --bind "127.0.0.1:${BACKEND_PORT}" --insecure-no-auth \
  >"$DEV_DIR/backend.log" 2>&1 </dev/null &
BACKEND_PID=$!
echo "$BACKEND_PID" > "$DEV_DIR/backend.pid"

if ! wait_for_url "http://127.0.0.1:${BACKEND_PORT}/api/snapshot" "$BACKEND_PID" "$DEV_DIR/backend.log" "Makefast backend"; then
  cleanup_on_failure
  exit 1
fi

# 3. Vite React HMR dev server (unless --backend-only)
if [ "$BACKEND_ONLY" -eq 0 ]; then
  : > "$DEV_DIR/vite.log"
  VITE_BIN="$REPO_ROOT/ui/node_modules/.bin/vite"
  (
    cd "$REPO_ROOT/ui"
    MAKEFAST_BACKEND_URL="http://127.0.0.1:${BACKEND_PORT}" \
    MAKEFAST_VITE_PORT="${VITE_PORT}" \
    nohup "$VITE_BIN" --host 127.0.0.1 --port "${VITE_PORT}" --strictPort \
      >"$DEV_DIR/vite.log" 2>&1 </dev/null &
    echo $! > "$DEV_DIR/vite.pid"
  )
  VITE_PID="$(cat "$DEV_DIR/vite.pid")"
  if ! wait_for_url "http://127.0.0.1:${VITE_PORT}/" "$VITE_PID" "$DEV_DIR/vite.log" "Vite dev server"; then
    cleanup_on_failure
    exit 1
  fi
fi

cat > "$DEV_DIR/state.env" <<EOF
SAVED_TARGET_ROOT="$TARGET_ROOT"
SAVED_BACKEND_PORT="$BACKEND_PORT"
SAVED_VITE_PORT="$VITE_PORT"
SAVED_EMULATOR_PORT="$EMULATOR_PORT"
SAVED_BACKEND_ONLY="$BACKEND_ONLY"
SAVED_WITH_EMULATOR="$WITH_EMULATOR"
EOF

echo "Makefast local dev stack started:"
echo "  Project Root        : $TARGET_ROOT"
if [ "$BACKEND_ONLY" -eq 0 ]; then
  echo "  Frontend (Vite HMR) : http://127.0.0.1:${VITE_PORT}  (PID $(cat "$DEV_DIR/vite.pid"))"
fi
echo "  Backend Console/API : http://127.0.0.1:${BACKEND_PORT}  (PID $BACKEND_PID)"
if [ "$WITH_EMULATOR" -eq 1 ]; then
  echo "  Local AWS Emulator  : http://127.0.0.1:${EMULATOR_PORT}  (PID $(cat "$DEV_DIR/emulator.pid"))"
fi
echo "  Logs                : $DEV_DIR/"
echo "  Stop Command        : ./scripts/dev-stop.sh"
