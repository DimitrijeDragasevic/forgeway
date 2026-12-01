#!/usr/bin/env bash
# Runs the plan tests against real OpenTofu and Terraform (see docs/plan.md, "Testing against
# real engines"). Downloads each pinned engine for this machine once, checks it against the
# SHA-256 pinned below, and fails if either engine is missing rather than skipping tests.
#
# Engines are kept in $MAKEFAST_ENGINE_DIR, default target/engines. Extra arguments go to
# both `cargo test` runs.
set -euo pipefail

TOFU_VERSION="1.13.11"
TERRAFORM_VERSION="1.17.2"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIR="${MAKEFAST_ENGINE_DIR:-$ROOT/target/engines}"

case "$(uname -s)" in
  Darwin) os=darwin ;;
  Linux) os=linux ;;
  *) echo "engine-tests: unsupported OS $(uname -s)" >&2; exit 1 ;;
esac
case "$(uname -m)" in
  x86_64 | amd64) arch=amd64 ;;
  arm64 | aarch64) arch=arm64 ;;
  *) echo "engine-tests: unsupported CPU $(uname -m)" >&2; exit 1 ;;
esac
platform="${os}_${arch}"

# From each release's published SHA256SUMS.
case "$platform" in
  darwin_amd64)
    tofu_sha=52cb9745f7d2c0c60429afa2f775c5462345baed6888168c1df42b8ac32d873e
    terraform_sha=66b472dcc36cf770d83757ed4d002c476174842c05c68637b40a7e99519cf3e1 ;;
  darwin_arm64)
    tofu_sha=4566b9368d342ea4761705f2b617a05af78fac37970aa9e7b572bd5027c50449
    terraform_sha=da0c7ef278a911347862758e7573a5907365e66485c2637cf5c217c5e227992e ;;
  linux_amd64)
    tofu_sha=3bbd03884e96daa05e11c94ae3d785ba4506d945993c636868eb9b847e3298ba
    terraform_sha=e6f16b2f0b137ee5729caa8c4e79a3bae4ee261acd198a1fcfa8584a6296605b ;;
  linux_arm64)
    tofu_sha=9ac9aba534832edfa9d667a818841374ec04c3355dd22d746fc3ca66a50f4c6a
    terraform_sha=858e08c181a76b6b223e8c767a8e983922eebe2d062db949a2de66ce040c368c ;;
esac

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1"; else shasum -a 256 "$1"; fi |
    cut -d' ' -f1
}

# fetch <name> <url> <sha256>: leaves the verified binary at $DIR/<name>/<name>.
fetch() {
  local name="$1" url="$2" want="$3"
  local zip="$DIR/${name}_${platform}.zip"
  if [ ! -f "$zip" ] || [ "$(sha256 "$zip")" != "$want" ]; then
    echo "engine-tests: downloading $url" >&2
    curl -fsSL -o "$zip.part" "$url"
    mv "$zip.part" "$zip"
  fi
  local got
  got="$(sha256 "$zip")"
  if [ "$got" != "$want" ]; then
    rm -f "$zip"
    echo "engine-tests: $zip has SHA-256 $got, expected $want" >&2
    exit 1
  fi
  rm -rf "${DIR:?}/$name"
  unzip -q -o "$zip" "$name" -d "$DIR/$name"
}

mkdir -p "$DIR"
fetch tofu \
  "https://github.com/opentofu/opentofu/releases/download/v${TOFU_VERSION}/tofu_${TOFU_VERSION}_${platform}.zip" \
  "$tofu_sha"
fetch terraform \
  "https://releases.hashicorp.com/terraform/${TERRAFORM_VERSION}/terraform_${TERRAFORM_VERSION}_${platform}.zip" \
  "$terraform_sha"

export MAKEFAST_TEST_TOFU="$DIR/tofu/tofu"
export MAKEFAST_TEST_TERRAFORM="$DIR/terraform/terraform"
export MAKEFAST_REQUIRE_ENGINES=1

cd "$ROOT"
cargo test -p mf-cloud --test engine_plan_reader_tests "$@"
cargo test -p mf-cli --test plan_command_tests "$@"
