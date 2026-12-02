#!/usr/bin/env bash
# Fetch and verify pinned OpenTofu and Terraform binaries into an out-of-tree cache,
# then emit shell export statements for MAKEFAST_TEST_TOFU and MAKEFAST_TEST_TERRAFORM on stdout.
set -euo pipefail

TOFU_VERSION="1.13.11"
TERRAFORM_VERSION="1.17.2"

# Pinned archive SHA-256 digests from each release's published SHA256SUMS across all 4 platforms.
pinned_tofu_sha() {
  case "$1" in
    darwin_amd64) printf '52cb9745f7d2c0c60429afa2f775c5462345baed6888168c1df42b8ac32d873e\n' ;;
    darwin_arm64) printf '4566b9368d342ea4761705f2b617a05af78fac37970aa9e7b572bd5027c50449\n' ;;
    linux_amd64)  printf '3bbd03884e96daa05e11c94ae3d785ba4506d945993c636868eb9b847e3298ba\n' ;;
    linux_arm64)  printf '9ac9aba534832edfa9d667a818841374ec04c3355dd22d746fc3ca66a50f4c6a\n' ;;
    *) return 1 ;;
  esac
}

pinned_terraform_sha() {
  case "$1" in
    darwin_amd64) printf '66b472dcc36cf770d83757ed4d002c476174842c05c68637b40a7e99519cf3e1\n' ;;
    darwin_arm64) printf 'da0c7ef278a911347862758e7573a5907365e66485c2637cf5c217c5e227992e\n' ;;
    linux_amd64)  printf 'e6f16b2f0b137ee5729caa8c4e79a3bae4ee261acd198a1fcfa8584a6296605b\n' ;;
    linux_arm64)  printf '858e08c181a76b6b223e8c767a8e983922eebe2d062db949a2de66ce040c368c\n' ;;
    *) return 1 ;;
  esac
}

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
DEFAULT_CACHE_DIR="${RUNNER_TEMP:-/tmp}/makefast-engines-$(id -u)"
RAW_CACHE_DIR="${MAKEFAST_ENGINE_CACHE-${MAKEFAST_ENGINE_DIR-$DEFAULT_CACHE_DIR}}"

verify_versions_file() {
  local versions_file="$REPO_ROOT/crates/mf-cloud/tests/fixtures/plans/versions.txt"
  if [ ! -f "$versions_file" ]; then
    return 0
  fi

  local pinned_tofu=""
  local pinned_terraform=""
  local tofu_count=0
  local terraform_count=0
  local line
  while IFS= read -r line || [ -n "$line" ]; do
    line="${line%$'\r'}"
    case "$line" in
      "tofu: OpenTofu v"*)
        pinned_tofu="${line#tofu: OpenTofu v}"
        pinned_tofu="${pinned_tofu%"${pinned_tofu##*[![:space:]]}"}"
        tofu_count=$((tofu_count + 1))
        ;;
      "terraform: Terraform v"*)
        pinned_terraform="${line#terraform: Terraform v}"
        pinned_terraform="${pinned_terraform%"${pinned_terraform##*[![:space:]]}"}"
        terraform_count=$((terraform_count + 1))
        ;;
    esac
  done < "$versions_file"

  if [ "$tofu_count" -ne 1 ] || [ -z "$pinned_tofu" ]; then
    printf 'fetch-engines: expected single "tofu: OpenTofu v<ver>" entry in %s\n' "$versions_file" >&2
    exit 1
  fi
  if [ "$terraform_count" -ne 1 ] || [ -z "$pinned_terraform" ]; then
    printf 'fetch-engines: expected single "terraform: Terraform v<ver>" entry in %s\n' "$versions_file" >&2
    exit 1
  fi
  if [ "$TOFU_VERSION" != "$pinned_tofu" ]; then
    printf 'fetch-engines: TOFU_VERSION (%s) disagrees with %s (%s)\n' \
      "$TOFU_VERSION" "$versions_file" "$pinned_tofu" >&2
    exit 1
  fi
  if [ "$TERRAFORM_VERSION" != "$pinned_terraform" ]; then
    printf 'fetch-engines: TERRAFORM_VERSION (%s) disagrees with %s (%s)\n' \
      "$TERRAFORM_VERSION" "$versions_file" "$pinned_terraform" >&2
    exit 1
  fi
}

detect_os() {
  local raw
  raw="$(uname -s | tr '[:upper:]' '[:lower:]')"
  case "$raw" in
    darwin|linux)
      printf '%s\n' "$raw"
      ;;
    *)
      printf 'fetch-engines: unsupported operating system: %s\n' "$raw" >&2
      return 1
      ;;
  esac
}

detect_arch() {
  local raw
  raw="$(uname -m)"
  case "$raw" in
    arm64|aarch64)
      printf 'arm64\n'
      ;;
    amd64|x86_64)
      printf 'amd64\n'
      ;;
    *)
      printf 'fetch-engines: unsupported architecture: %s\n' "$raw" >&2
      return 1
      ;;
  esac
}

sha256_file() {
  local file="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$file" | awk '{ print tolower($1) }'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$file" | awk '{ print tolower($1) }'
  else
    printf 'fetch-engines: neither sha256sum nor shasum is installed\n' >&2
    return 1
  fi
}

verify_sha256() {
  local archive_path="$1"
  local archive_name="$2"
  local sums_file="$3"
  local pinned_sha="$4"

  local expected
  expected="$(
    awk -v target="$archive_name" '
      $2 == target || $2 == ("*" target) { print tolower($1) }
    ' "$sums_file"
  )"

  if [ -z "$expected" ]; then
    printf 'fetch-engines: %s not found in %s\n' "$archive_name" "$sums_file" >&2
    return 1
  fi

  local line_count
  line_count="$(printf '%s\n' "$expected" | wc -l | tr -d ' ')"
  if [ "$line_count" -ne 1 ] || [[ ! "$expected" =~ ^[0-9a-f]{64}$ ]]; then
    printf 'fetch-engines: invalid SHA-256 entry for %s in %s\n' "$archive_name" "$sums_file" >&2
    return 1
  fi

  if [ -n "$pinned_sha" ] && [ "$expected" != "$pinned_sha" ]; then
    printf 'fetch-engines: SHA256SUMS mismatch for %s: expected %s, got %s\n' \
      "$archive_name" "$pinned_sha" "$expected" >&2
    return 1
  fi

  local actual
  actual="$(sha256_file "$archive_path")"
  if [ "$actual" != "$expected" ]; then
    printf 'fetch-engines: SHA-256 mismatch for %s: expected %s, got %s\n' \
      "$archive_name" "$expected" "$actual" >&2
    return 1
  fi
}

version_matches() {
  local bin="$1"
  local expected_prefix="$2"

  if [ -L "$bin" ] || [ ! -f "$bin" ] || [ ! -O "$bin" ] || [ ! -x "$bin" ]; then
    return 1
  fi

  local out
  if ! out="$(CHECKPOINT_DISABLE=1 "$bin" version 2>/dev/null)"; then
    return 1
  fi

  local first_line="${out%%$'\n'*}"
  first_line="${first_line%$'\r'}"

  case "$first_line" in
    "${expected_prefix}"|"${expected_prefix} "*)
      return 0
      ;;
    *)
      return 1
      ;;
  esac
}

check_outside_repo() {
  local candidate="$1"
  case "$candidate" in
    "$REPO_ROOT"|"$REPO_ROOT"/*)
      printf 'fetch-engines: cache directory must be outside repository (%s)\n' "$candidate" >&2
      exit 1
      ;;
  esac
}

symlink_owner_ok() {
  local link_path="$1"
  local cur_uid
  cur_uid="$(id -u)"
  local link_uid=""
  if [ "$(uname -s)" = "Darwin" ]; then
    link_uid="$(stat -f '%u' "$link_path" 2>/dev/null || true)"
  else
    link_uid="$(stat -c '%u' "$link_path" 2>/dev/null || true)"
  fi
  [ "$link_uid" = "$cur_uid" ] || [ "$link_uid" = "0" ]
}

resolve_cache_dir() {
  local raw="$1"
  if [ -z "$raw" ]; then
    printf 'fetch-engines: MAKEFAST_ENGINE_CACHE must not be empty\n' >&2
    exit 1
  fi

  local abs
  case "$raw" in
    /*) abs="$raw" ;;
    *) abs="$(pwd -P)/$raw" ;;
  esac
  if [ "$abs" != "/" ]; then
    abs="${abs%/}"
  fi

  local check_comp="$abs"
  while [ -n "$check_comp" ] && [ "$check_comp" != "/" ]; do
    if [ -L "$check_comp" ] && ! symlink_owner_ok "$check_comp"; then
      printf 'fetch-engines: cache path contains symlink not owned by current user (%s)\n' "$check_comp" >&2
      exit 1
    fi
    local next_comp="${check_comp%/*}"
    if [ "$next_comp" = "$check_comp" ]; then
      break
    fi
    check_comp="$next_comp"
  done

  local head="$abs"
  local tail=""
  while [ ! -d "$head" ]; do
    local base="${head##*/}"
    local parent="${head%/*}"
    if [ -z "$parent" ]; then
      parent="/"
    fi
    if [ "$base" = ".." ]; then
      printf 'fetch-engines: parent traversal in non-existent cache path is not supported (%s)\n' "$raw" >&2
      exit 1
    fi
    if [ -n "$base" ] && [ "$base" != "." ]; then
      if [ -n "$tail" ]; then
        tail="$base/$tail"
      else
        tail="$base"
      fi
    fi
    if [ "$parent" = "$head" ]; then
      break
    fi
    head="$parent"
  done

  local canon_head
  canon_head="$(cd -P "$head" && pwd -P)"
  local precheck="$canon_head"
  if [ -n "$tail" ]; then
    precheck="${canon_head%/}/$tail"
  fi
  check_outside_repo "$precheck"

  if [ -L "$precheck" ] && ! symlink_owner_ok "$precheck"; then
    printf 'fetch-engines: cache path symlink is not owned by current user (%s)\n' "$precheck" >&2
    exit 1
  fi
  if [ -e "$precheck" ] && [ ! -d "$precheck" ]; then
    printf 'fetch-engines: cache path exists and is not a directory (%s)\n' "$precheck" >&2
    exit 1
  fi

  (umask 077 && mkdir -p "$precheck")
  local final_dir
  final_dir="$(cd -P "$precheck" && pwd -P)"
  check_outside_repo "$final_dir"
  if [ ! -d "$final_dir" ] || [ ! -O "$final_dir" ]; then
    printf 'fetch-engines: cache directory must be owned by current user (%s)\n' "$final_dir" >&2
    exit 1
  fi
  chmod 0700 "$final_dir"
  printf '%s\n' "$final_dir"
}

verify_versions_file

CACHE_DIR="$(resolve_cache_dir "$RAW_CACHE_DIR")"
if [ ! -d "$CACHE_DIR" ] || [ ! -O "$CACHE_DIR" ]; then
  printf 'fetch-engines: cache directory must be owned by current user (%s)\n' "$CACHE_DIR" >&2
  exit 1
fi
chmod 0700 "$CACHE_DIR"

OS="$(detect_os)"
ARCH="$(detect_arch)"
OS_ARCH="${OS}_${ARCH}"

TOFU_DIR="$CACHE_DIR/tofu-${TOFU_VERSION}-${OS}-${ARCH}"
TOFU_BIN="$TOFU_DIR/tofu"
TERRAFORM_DIR="$CACHE_DIR/terraform-${TERRAFORM_VERSION}-${OS}-${ARCH}"
TERRAFORM_BIN="$TERRAFORM_DIR/terraform"

STAGE_DIRS_LIST=""
cleanup() {
  if [ -n "$STAGE_DIRS_LIST" ]; then
    local d
    while IFS= read -r d; do
      if [ -n "$d" ] && [ -d "$d" ]; then
        rm -rf "$d" 2>/dev/null || true
      fi
    done <<EOF
$STAGE_DIRS_LIST
EOF
  fi
}
trap cleanup EXIT INT TERM

ensure_engine() {
  local label="$1"
  local bin_name="$2"
  local version="$3"
  local expected_prefix="$4"
  local target_dir="$5"
  local archive_name="$6"
  local archive_url="$7"
  local sums_url="$8"
  local pinned_sha="$9"

  local target_bin="$target_dir/$bin_name"
  if [ -O "$target_bin" ] && version_matches "$target_bin" "$expected_prefix"; then
    return 0
  fi

  if ! command -v curl >/dev/null 2>&1; then
    printf 'fetch-engines: curl is required to download %s\n' "$label" >&2
    return 1
  fi
  if ! command -v unzip >/dev/null 2>&1; then
    printf 'fetch-engines: unzip is required to extract %s\n' "$label" >&2
    return 1
  fi

  local stage_dir
  stage_dir="$(umask 077 && mktemp -d "$CACHE_DIR/.stage-${bin_name}-${version}-${OS}-${ARCH}.XXXXXX")"
  STAGE_DIRS_LIST="${STAGE_DIRS_LIST}${stage_dir}"$'\n'

  printf 'fetch-engines: downloading %s %s (%s/%s)\n' "$label" "$version" "$OS" "$ARCH" >&2
  curl -fsSL -o "$stage_dir/$archive_name" "$archive_url"
  curl -fsSL -o "$stage_dir/SHA256SUMS" "$sums_url"

  verify_sha256 \
    "$stage_dir/$archive_name" \
    "$archive_name" \
    "$stage_dir/SHA256SUMS" \
    "$pinned_sha"

  (umask 077 && mkdir -p "$stage_dir/extract")
  unzip -q "$stage_dir/$archive_name" "$bin_name" -d "$stage_dir/extract"
  chmod 0755 "$stage_dir/extract/$bin_name"

  if ! version_matches "$stage_dir/extract/$bin_name" "$expected_prefix"; then
    printf 'fetch-engines: extracted %s binary did not report expected version (%s)\n' \
      "$bin_name" "$expected_prefix" >&2
    return 1
  fi

  if [ -O "$target_bin" ] && version_matches "$target_bin" "$expected_prefix"; then
    return 0
  fi

  if [ -e "$target_dir" ] || [ -L "$target_dir" ]; then
    mv "$target_dir" "$stage_dir/replaced" 2>/dev/null || rm -rf "$target_dir"
  fi
  if ! mv "$stage_dir/extract" "$target_dir" 2>/dev/null; then
    if [ ! -O "$target_bin" ] || ! version_matches "$target_bin" "$expected_prefix"; then
      printf 'fetch-engines: failed to move %s into %s\n' "$label" "$target_dir" >&2
      return 1
    fi
  fi
}

TOFU_PINNED_SHA="$(pinned_tofu_sha "$OS_ARCH")"
TERRAFORM_PINNED_SHA="$(pinned_terraform_sha "$OS_ARCH")"

ensure_engine \
  "OpenTofu" \
  "tofu" \
  "$TOFU_VERSION" \
  "OpenTofu v${TOFU_VERSION}" \
  "$TOFU_DIR" \
  "tofu_${TOFU_VERSION}_${OS_ARCH}.zip" \
  "https://github.com/opentofu/opentofu/releases/download/v${TOFU_VERSION}/tofu_${TOFU_VERSION}_${OS}_${ARCH}.zip" \
  "https://github.com/opentofu/opentofu/releases/download/v${TOFU_VERSION}/tofu_${TOFU_VERSION}_SHA256SUMS" \
  "$TOFU_PINNED_SHA"

ensure_engine \
  "Terraform" \
  "terraform" \
  "$TERRAFORM_VERSION" \
  "Terraform v${TERRAFORM_VERSION}" \
  "$TERRAFORM_DIR" \
  "terraform_${TERRAFORM_VERSION}_${OS_ARCH}.zip" \
  "https://releases.hashicorp.com/terraform/${TERRAFORM_VERSION}/terraform_${TERRAFORM_VERSION}_${OS}_${ARCH}.zip" \
  "https://releases.hashicorp.com/terraform/${TERRAFORM_VERSION}/terraform_${TERRAFORM_VERSION}_SHA256SUMS" \
  "$TERRAFORM_PINNED_SHA"

printf "export MAKEFAST_TEST_TOFU='%s'\n" "$(printf '%s' "$TOFU_BIN" | sed "s/'/'\\\\''/g")"
printf "export MAKEFAST_TEST_TERRAFORM='%s'\n" "$(printf '%s' "$TERRAFORM_BIN" | sed "s/'/'\\\\''/g")"
