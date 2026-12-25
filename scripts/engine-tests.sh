#!/usr/bin/env bash
# Runs the plan tests against real OpenTofu and Terraform (see docs/plan.md, "Testing against
# real engines"). Delegates engine download and SHA-256 verification to scripts/fetch-engines.sh
# (cached outside the repository) and fails if either engine is missing rather than skipping.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
eval "$(bash "$ROOT/scripts/fetch-engines.sh")"
[ -n "${FORGEWAY_TEST_TOFU:-}" ] && [ -x "$FORGEWAY_TEST_TOFU" ]
[ -n "${FORGEWAY_TEST_TERRAFORM:-}" ] && [ -x "$FORGEWAY_TEST_TERRAFORM" ]
export FORGEWAY_REQUIRE_ENGINES=1

cd "$ROOT"
cargo test -p fw-cloud --test engine_plan_reader_tests "$@"
cargo test -p fw-cli --test plan_command_tests "$@"
