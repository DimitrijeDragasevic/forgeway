#!/usr/bin/env bash
# Forgeway Exhaustive Multi-User Journey Matrix, Fuzzing & FizzBuzz Ship-Readiness Runner.
#
# Modes:
#   --quick   Core Real-Install Matrix (J01..J10) + Fuzzing/FizzBuzz (FUZZ01..FUZZ04)
#   --matrix  Exhaustive Combinatorial Matrix (adds 100+ sub-tests per journey across CLI/Platform,
#             all 25 MCP tools, all fw-ui & fw-control HTTP/CSRF/auth routes, 4-viewport real Chrome
#             CDP, UI Vitest Exhaustive Matrix, and 1,000+ FizzBuzz/grammar/stateful fuzz sub-tests)
#   --full    Everything in --matrix PLUS Split-Plane E2E/MBT, Live Chrome Console E2E, and all UI tests
#
# Usage:
#   bash harness/run-journeys.sh [--quick | --matrix | --full] [--baseline <prev.json>] [--out-dir <dir>]

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MODE="matrix"
BASELINE_JSON=""
OUT_DIR=""

while [ $# -gt 0 ]; do
  case "$1" in
    --quick) MODE="quick"; shift ;;
    --matrix) MODE="matrix"; shift ;;
    --full) MODE="full"; shift ;;
    --baseline)
      [ "$#" -ge 2 ] || { echo "Option --baseline requires a value" >&2; exit 2; }
      BASELINE_JSON="$2"; shift 2 ;;
    --out-dir)
      [ "$#" -ge 2 ] || { echo "Option --out-dir requires a value" >&2; exit 2; }
      OUT_DIR="$2"; shift 2 ;;
    -h|--help)
      sed -n '2,12p' "$0"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

WORK_TMP="$(mktemp -d "${TMPDIR:-/tmp}/fw-journey-matrix.XXXXXX")"
cleanup() {
  rm -rf "$WORK_TMP" 2>/dev/null || true
}
trap cleanup EXIT

METRICS_NDJSON="$WORK_TMP/cells.ndjson"
: > "$METRICS_NDJSON"
export FORGEWAY_JOURNEY_METRICS_FILE="$METRICS_NDJSON"

TEST_TARGETS=(
  --test user_journey_matrix_e2e
  --test journey_fuzz_and_fizzbuzz_tests
)
if [ "$MODE" = "matrix" ] || [ "$MODE" = "full" ]; then
  TEST_TARGETS+=(
    --test journey_matrix_cli_platform_100
    --test journey_matrix_mcp_api_100
    --test journey_matrix_chrome_100
    --test journey_matrix_fizzbuzz_fuzz_100
  )
fi

echo "==> [1/5] Building forgeway binary and journey matrix suites (mode=$MODE)..."
START_EPOCH="$(date +%s)"
bash "$ROOT/scripts/cargo-safe.sh" test --no-run -p fw-cli "${TEST_TARGETS[@]}"

HARDWARE_JSON="{}"
if [ -x "$ROOT/target/debug/forgeway" ]; then
  HARDWARE_JSON="$("$ROOT/target/debug/forgeway" --no-prompt --json profile hardware 2>/dev/null || echo '{}')"
fi

PASS=1
echo "==> [2/5] Running Core Multi-User Real-Install Matrix (J01..J10) & Fuzz/FizzBuzz (FUZZ01..FUZZ04)..."
if ! bash "$ROOT/scripts/cargo-safe.sh" test -p fw-cli \
  --test user_journey_matrix_e2e \
  --test journey_fuzz_and_fizzbuzz_tests -- --nocapture; then
  PASS=0
fi

if [ "$MODE" = "matrix" ] || [ "$MODE" = "full" ]; then
  echo "==> [3/5] Running Exhaustive Combinatorial Matrix (CLI/Platform, 25 MCP Tools, HTTP/CSRF, 4-Viewport Chrome, 1000+ Fuzz/FizzBuzz)..."
  if ! bash "$ROOT/scripts/cargo-safe.sh" test -p fw-cli \
    --test journey_matrix_cli_platform_100 \
    --test journey_matrix_mcp_api_100 \
    --test journey_matrix_chrome_100 \
    --test journey_matrix_fizzbuzz_fuzz_100 -- --nocapture; then
    PASS=0
  fi

  echo "==> [4/5] Running Exhaustive Web Console UI Interaction Matrix (Vitest)..."
  if [ -d "$ROOT/ui" ] && command -v npx >/dev/null 2>&1; then
    if [ "$MODE" = "full" ]; then
      if ! (cd "$ROOT/ui" && npm test -- --run); then
        PASS=0
      fi
    else
      if ! (cd "$ROOT/ui" && npx vitest run src/__tests__/ExhaustiveUserJourneysMatrix.test.tsx); then
        PASS=0
      fi
    fi
  fi
fi

if [ "$MODE" = "full" ]; then
  echo "==> [4b/5] Running full ship-gate extensions (Split-Plane E2E/MBT & Live Chrome Console E2E)..."
  if ! bash "$ROOT/scripts/cargo-safe.sh" test -p fw-cli \
    --test split_plane_compare_and_oracle_e2e \
    --test split_plane_compare_mbt_tests \
    --test live_console_browser_e2e; then
    PASS=0
  fi
fi

END_EPOCH="$(date +%s)"
TOTAL_SECS="$((END_EPOCH - START_EPOCH))"

echo "==> [5/5] Generating Ship-Readiness Matrix Report..."
REPORT_JSON_PATH="$WORK_TMP/matrix-report.json"
REPORT_MD_PATH="$WORK_TMP/matrix-report.md"
if [ -n "$OUT_DIR" ]; then
  mkdir -p "$OUT_DIR"
  REPORT_JSON_PATH="$OUT_DIR/matrix-report.json"
  REPORT_MD_PATH="$OUT_DIR/matrix-report.md"
fi

python3 - "$METRICS_NDJSON" "$HARDWARE_JSON" "$BASELINE_JSON" "$MODE" "$TOTAL_SECS" "$PASS" "$REPORT_JSON_PATH" "$REPORT_MD_PATH" <<'PY'
import json
import os
import sys
from datetime import datetime, timezone

ndjson_path, hw_raw, baseline_path, mode, total_secs, pass_flag, out_json, out_md = sys.argv[1:]
cells = []
if os.path.exists(ndjson_path):
    with open(ndjson_path, "r", encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if line:
                cells.append(json.loads(line))

try:
    hardware = json.loads(hw_raw) if hw_raw.strip() else {}
except Exception:
    hardware = {}

baseline = None
if baseline_path and os.path.exists(baseline_path):
    with open(baseline_path, "r", encoding="utf-8") as f:
        baseline = json.load(f)

passed_count = sum(1 for c in cells if c.get("passed"))
total_count = len(cells)
total_sub_tests = sum(int(c.get("sub_tests", 1)) for c in cells)
overall_passed = (pass_flag == "1") and (total_count > 0) and (passed_count == total_count)

report = {
    "generated_at_utc": datetime.now(timezone.utc).isoformat(),
    "mode": mode,
    "overall_passed": overall_passed,
    "total_wall_seconds": int(total_secs),
    "cells_passed": passed_count,
    "cells_total": total_count,
    "total_sub_tests_executed": total_sub_tests,
    "hardware": hardware,
    "cells": cells,
}

if baseline:
    base_by_id = {c["cell_id"]: c for c in baseline.get("cells", [])}
    deltas = []
    for c in cells:
        b = base_by_id.get(c["cell_id"])
        if b:
            deltas.append({
                "cell_id": c["cell_id"],
                "baseline_ms": b.get("duration_ms", 0),
                "current_ms": c.get("duration_ms", 0),
                "delta_ms": c.get("duration_ms", 0) - b.get("duration_ms", 0),
            })
    report["baseline_comparison"] = {
        "baseline_wall_seconds": baseline.get("total_wall_seconds"),
        "wall_delta_seconds": int(total_secs) - int(baseline.get("total_wall_seconds", total_secs)),
        "cell_deltas": deltas,
    }

with open(out_json, "w", encoding="utf-8") as f:
    json.dump(report, f, indent=2)

lines = [
    "# Forgeway Exhaustive Multi-User Journey Matrix Report",
    "",
    f"- **Verdict:** {'SHIP READY (100% PASS)' if overall_passed else 'BLOCKED (FAILURES DETECTED)'}",
    f"- **Mode:** `{mode}` · **Journey Cells Passed:** `{passed_count}/{total_count}` · **Total Sub-Tests Executed:** `{total_sub_tests:,}` · **Total Wall Time:** `{total_secs}s`",
]
if hardware:
    lines.append(
        f"- **Hardware:** `{hardware.get('cpu_model', 'unknown')}` "
        f"({hardware.get('physical_cores', '?')} cores, {hardware.get('total_ram_gib', '?')} GiB RAM, "
        f"tier=`{hardware.get('machine_tier', 'unknown')}`)"
    )
if baseline:
    bc = report["baseline_comparison"]
    lines.append(
        f"- **Baseline Delta:** `{bc['wall_delta_seconds']:+d}s` vs baseline `{bc['baseline_wall_seconds']}s`"
    )

lines += [
    "",
    "| Cell | Persona | Stack | Surface | Sub-Tests | Obs | Eval | Opt | Time (ms) | Status |",
    "| :--- | :--- | :--- | :--- | ---: | :---: | :---: | :---: | ---: | :---: |",
]
for c in cells:
    ok = "PASS" if c.get("passed") else "FAIL"
    obs = "OK" if c.get("obs_verified") else "NO"
    ev = "OK" if c.get("eval_verified") else "NO"
    opt = "OK" if c.get("opt_verified") else "NO"
    st = int(c.get("sub_tests", 1))
    lines.append(
        f"| `{c['cell_id']}` | {c['persona']} | {c['stack']} | {c['surface']} | {st:,} | {obs} | {ev} | {opt} | {c['duration_ms']} | **{ok}** |"
    )

md = "\n".join(lines) + "\n"
with open(out_md, "w", encoding="utf-8") as f:
    f.write(md)

print("")
print(md)
PY

if [ "$PASS" != "1" ]; then
  echo "ERROR: One or more Journey Matrix or Fuzzing checks failed." >&2
  exit 1
fi
