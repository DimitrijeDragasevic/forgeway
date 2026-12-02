#!/usr/bin/env bash
# Runs the plan tests against real OpenTofu and Terraform (see docs/plan.md, "Testing against
# real engines"). Delegates engine download and SHA-256 verification to scripts/fetch-engines.sh
# (cached outside the repository) and fails if either engine is missing rather than skipping.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
eval "$(bash "$ROOT/scripts/fetch-engines.sh")"
[ -n "${MAKEFAST_TEST_TOFU:-}" ] && [ -x "$MAKEFAST_TEST_TOFU" ]
[ -n "${MAKEFAST_TEST_TERRAFORM:-}" ] && [ -x "$MAKEFAST_TEST_TERRAFORM" ]
export MAKEFAST_REQUIRE_ENGINES=1

cd "$ROOT"
cargo test -p mf-cloud --test engine_plan_reader_tests "$@"
cargo test -p mf-cli --test plan_command_tests "$@"
