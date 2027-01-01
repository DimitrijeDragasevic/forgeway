#!/usr/bin/env sh
# Install a prebuilt Forgeway release binary (and optional portable MCP plugin) with SHA-256 verification.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/DimitrijeDragasevic/forgeway/main/scripts/install.sh | sh
#   curl -fsSL https://raw.githubusercontent.com/DimitrijeDragasevic/forgeway/main/scripts/install.sh | sh -s -- --with-plugin
#
# Alternatives (no Rust toolchain required):
#   npx forgeway --version
#   brew install DimitrijeDragasevic/forgeway/forgeway
#
# Options:
#   --with-plugin               Also download, verify, and install forgeway-plugin.tar.gz
#   -h, --help                  Show usage information
#
# Environment variables:
#   FORGEWAY_VERSION            Release tag (e.g. "v1.1.0" or "1.1.0") or "latest" (default: latest)
#   FORGEWAY_INSTALL_DIR        Destination directory (default: "$HOME/.local/bin")
#   FORGEWAY_INSTALL_PLUGIN     When set to "1", also install forgeway-plugin.tar.gz
#   FORGEWAY_PLUGIN_DIR         Plugin destination (default: "$HOME/.gemini/config/plugins/forgeway")
#   FORGEWAY_REPO               GitHub "owner/repo" (default: DimitrijeDragasevic/forgeway)
#   FORGEWAY_DOWNLOAD_BASE_URL  Override download base URL (for mirrors or offline testing)
#   FORGEWAY_PRINT_TARGET       When set to "1", print the detected target triple and exit 0
#   GH_TOKEN                    Optional GitHub token (retried without auth if rejected on public URLs)

set -eu

die() {
  printf 'forgeway install: %s\n' "$1" >&2
  exit 1
}

REPO="${FORGEWAY_REPO:-DimitrijeDragasevic/forgeway}"
VERSION="${FORGEWAY_VERSION:-latest}"
HOME_DIR="${HOME:-}"
INSTALL_DIR="${FORGEWAY_INSTALL_DIR:-}"
if [ -z "$INSTALL_DIR" ] && [ -n "$HOME_DIR" ]; then
  INSTALL_DIR="${HOME_DIR}/.local/bin"
fi
INSTALL_PLUGIN="${FORGEWAY_INSTALL_PLUGIN:-0}"
PLUGIN_DIR="${FORGEWAY_PLUGIN_DIR:-}"
if [ -z "$PLUGIN_DIR" ] && [ -n "$HOME_DIR" ]; then
  PLUGIN_DIR="${HOME_DIR}/.gemini/config/plugins/forgeway"
fi

while [ "$#" -gt 0 ]; do
  case "$1" in
    --with-plugin)
      INSTALL_PLUGIN=1
      shift
      ;;
    -h|--help)
      printf 'Usage: install.sh [--with-plugin]\n'
      exit 0
      ;;
    *)
      printf 'forgeway install: unknown argument "%s"\n' "$1" >&2
      exit 2
      ;;
  esac
done

case "$VERSION" in
  latest|v*) ;;
  [0-9]*) VERSION="v${VERSION}" ;;
esac

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"

  case "$os" in
    Linux)
      if command -v ldd >/dev/null 2>&1 && ldd --version 2>&1 | grep -qi musl; then
        printf 'forgeway install: musl Linux (e.g. Alpine) is not supported by prebuilt glibc binaries; use a glibc Linux image (Debian/Ubuntu/Fedora), macOS, or the official Forgeway container image\n' >&2
        exit 1
      fi
      os_part="unknown-linux-gnu"
      ;;
    Darwin) os_part="apple-darwin" ;;
    *)
      printf 'forgeway install: unsupported OS "%s" (supported: glibc Linux, macOS; use WSL2 on Windows)\n' "$os" >&2
      exit 1
      ;;
  esac

  case "$arch" in
    x86_64|amd64)  arch_part="x86_64" ;;
    aarch64|arm64) arch_part="aarch64" ;;
    *)
      printf 'forgeway install: unsupported CPU architecture "%s" (supported: x86_64, aarch64/arm64)\n' "$arch" >&2
      exit 1
      ;;
  esac

  printf '%s-%s\n' "$arch_part" "$os_part"
}

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print tolower($1)}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print tolower($1)}'
  else
    printf 'forgeway install: neither sha256sum nor shasum found; cannot verify download integrity\n' >&2
    exit 1
  fi
}

verify_sha256() {
  asset_name="$1"
  file_path="$2"
  sums_file="$3"

  expected_sha="$(tr -d '\r' < "$sums_file" | awk -v asset="$asset_name" '$2 == asset || $2 == ("*" asset) {print tolower($1); exit}')"
  if [ -z "$expected_sha" ]; then
    printf 'forgeway install: checksum entry for %s missing from SHA256SUMS\n' "$asset_name" >&2
    exit 1
  fi
  case "$expected_sha" in
    *[!0-9a-f]*)
      printf 'forgeway install: malformed SHA-256 entry for %s in SHA256SUMS\n' "$asset_name" >&2
      exit 1
      ;;
  esac
  if [ "${#expected_sha}" -ne 64 ]; then
    printf 'forgeway install: invalid SHA-256 length for %s in SHA256SUMS\n' "$asset_name" >&2
    exit 1
  fi

  actual_sha="$(sha256_file "$file_path")"
  if [ "$actual_sha" != "$expected_sha" ]; then
    printf 'forgeway install: SHA-256 mismatch for %s (expected %s, got %s)\n' "$asset_name" "$expected_sha" "$actual_sha" >&2
    exit 1
  fi
}

validate_gh_token() {
  tok="$1"
  cr="$(printf '\r')"
  case "$tok" in
    *"$cr"*|*'
'*|*\"*|*\\*)
      die 'GH_TOKEN contains unsafe newline, carriage return, quote, or backslash characters'
      ;;
  esac
}

download_file() {
  url="$1"
  dest="$2"
  if command -v curl >/dev/null 2>&1; then
    case "$url" in
      https://github.com/*|https://api.github.com/*)
        if [ -n "${GH_TOKEN:-}" ]; then
          validate_gh_token "$GH_TOKEN"
          curl_cfg="$(umask 077 && mktemp "${TMP_DIR}/curl-auth.XXXXXX")"
          chmod 0600 "$curl_cfg"
          printf 'header = "Authorization: Bearer %s"\n' "$GH_TOKEN" > "$curl_cfg"
          if curl -fsSL -K "$curl_cfg" "$url" -o "$dest" 2>/dev/null; then
            rm -f "$curl_cfg"
            return 0
          fi
          rm -f "$curl_cfg"
        fi
        curl -fsSL "$url" -o "$dest"
        ;;
      *)
        curl -fsSL "$url" -o "$dest"
        ;;
    esac
  elif command -v wget >/dev/null 2>&1; then
    # Use BusyBox/Alpine-compatible `-q -O` without custom auth headers across redirects.
    wget -q -O "$dest" "$url"
  else
    printf 'forgeway install: curl or wget is required\n' >&2
    exit 1
  fi
}

TARGET="$(detect_target)"
if [ "${FORGEWAY_PRINT_TARGET:-0}" = "1" ]; then
  printf '%s\n' "$TARGET"
  exit 0
fi

if [ -z "$INSTALL_DIR" ]; then
  die 'HOME is unset and FORGEWAY_INSTALL_DIR was not provided; set FORGEWAY_INSTALL_DIR or HOME'
fi
while [ "${INSTALL_DIR%/}" != "$INSTALL_DIR" ] && [ "$INSTALL_DIR" != "/" ]; do
  INSTALL_DIR="${INSTALL_DIR%/}"
done
case "$INSTALL_DIR" in
  /|.|..)
    die "FORGEWAY_INSTALL_DIR must not be '${INSTALL_DIR}'"
    ;;
esac
if [ "$INSTALL_PLUGIN" = "1" ]; then
  if [ -z "$PLUGIN_DIR" ]; then
    die 'HOME is unset and FORGEWAY_PLUGIN_DIR was not provided; set FORGEWAY_PLUGIN_DIR or HOME'
  fi
  while [ "${PLUGIN_DIR%/}" != "$PLUGIN_DIR" ] && [ "$PLUGIN_DIR" != "/" ]; do
    PLUGIN_DIR="${PLUGIN_DIR%/}"
  done
  case "$PLUGIN_DIR" in
    /|.|..|*/.|*/..)
      die "FORGEWAY_PLUGIN_DIR must not be '${PLUGIN_DIR}'"
      ;;
  esac
fi

if ! command -v tar >/dev/null 2>&1; then
  printf 'forgeway install: tar is required to extract release archives\n' >&2
  exit 1
fi

ASSET="forgeway-${TARGET}.tar.gz"
if [ -n "${FORGEWAY_DOWNLOAD_BASE_URL:-}" ]; then
  BASE_URL="${FORGEWAY_DOWNLOAD_BASE_URL%/}"
elif [ "$VERSION" = "latest" ]; then
  BASE_URL="https://github.com/${REPO}/releases/latest/download"
else
  BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/forgeway-install.XXXXXX")"
TMP_TARGET=""
TMP_PLUGIN_STAGE=""
BACKUP_CONTAINER=""
BACKUP_PLUGIN=""
cleanup() {
  if [ -n "$BACKUP_PLUGIN" ] && { [ -e "$BACKUP_PLUGIN" ] || [ -L "$BACKUP_PLUGIN" ]; }; then
    if [ -n "$PLUGIN_DIR" ] && [ ! -e "$PLUGIN_DIR" ] && [ ! -L "$PLUGIN_DIR" ]; then
      mv "$BACKUP_PLUGIN" "$PLUGIN_DIR" 2>/dev/null || true
    fi
    BACKUP_PLUGIN=""
  fi
  if [ -n "$BACKUP_CONTAINER" ] && [ -e "$BACKUP_CONTAINER" ]; then
    rm -rf "$BACKUP_CONTAINER"
    BACKUP_CONTAINER=""
  fi
  if [ -n "$TMP_TARGET" ] && [ -e "$TMP_TARGET" ]; then
    rm -f "$TMP_TARGET"
    TMP_TARGET=""
  fi
  if [ -n "$TMP_PLUGIN_STAGE" ] && [ -e "$TMP_PLUGIN_STAGE" ]; then
    rm -rf "$TMP_PLUGIN_STAGE"
    TMP_PLUGIN_STAGE=""
  fi
  if [ -n "$TMP_DIR" ] && [ -e "$TMP_DIR" ]; then
    rm -rf "$TMP_DIR"
  fi
}
trap cleanup EXIT
trap 'cleanup; exit 130' INT
trap 'cleanup; exit 143' TERM

ARCHIVE_PATH="${TMP_DIR}/${ASSET}"
SUMS_PATH="${TMP_DIR}/SHA256SUMS"

printf 'Downloading %s from %s...\n' "$ASSET" "$BASE_URL" >&2
download_file "${BASE_URL}/${ASSET}" "$ARCHIVE_PATH"
download_file "${BASE_URL}/SHA256SUMS" "$SUMS_PATH"

verify_sha256 "$ASSET" "$ARCHIVE_PATH" "$SUMS_PATH"

tar -xzf "$ARCHIVE_PATH" -C "$TMP_DIR"

BIN_SRC=""
if [ -f "${TMP_DIR}/forgeway" ] && [ ! -L "${TMP_DIR}/forgeway" ]; then
  BIN_SRC="${TMP_DIR}/forgeway"
else
  BIN_SRC="$(find "$TMP_DIR" -maxdepth 2 -type f -name forgeway | head -n 1 || true)"
fi

if [ -z "$BIN_SRC" ] || [ ! -f "$BIN_SRC" ] || [ -L "$BIN_SRC" ]; then
  printf 'forgeway install: extracted archive did not contain a regular forgeway binary\n' >&2
  exit 1
fi

mkdir -p "$INSTALL_DIR"
# Atomic same-directory swap avoids ETXTBSY on Linux and code-signature invalidation on macOS.
TMP_TARGET="$(mktemp "${INSTALL_DIR}/.forgeway.tmp.XXXXXX")"
cp "$BIN_SRC" "$TMP_TARGET"
chmod 0755 "$TMP_TARGET"
mv -f "$TMP_TARGET" "${INSTALL_DIR}/forgeway"
TMP_TARGET=""

printf 'Installed forgeway to %s/forgeway\n' "$INSTALL_DIR" >&2

if [ "$INSTALL_PLUGIN" = "1" ]; then
  PLUGIN_ASSET="forgeway-plugin.tar.gz"
  PLUGIN_ARCHIVE="${TMP_DIR}/${PLUGIN_ASSET}"
  PLUGIN_EXTRACT="${TMP_DIR}/plugin-extract"
  mkdir -p "$PLUGIN_EXTRACT"

  printf 'Downloading %s from %s...\n' "$PLUGIN_ASSET" "$BASE_URL" >&2
  download_file "${BASE_URL}/${PLUGIN_ASSET}" "$PLUGIN_ARCHIVE"
  verify_sha256 "$PLUGIN_ASSET" "$PLUGIN_ARCHIVE" "$SUMS_PATH"

  tar -xzf "$PLUGIN_ARCHIVE" -C "$PLUGIN_EXTRACT"

  PLUGIN_SRC=""
  if [ -d "${PLUGIN_EXTRACT}/plugin" ] && [ -f "${PLUGIN_EXTRACT}/plugin/plugin.json" ]; then
    PLUGIN_SRC="${PLUGIN_EXTRACT}/plugin"
  elif [ -f "${PLUGIN_EXTRACT}/plugin.json" ]; then
    PLUGIN_SRC="${PLUGIN_EXTRACT}"
  fi

  if [ -z "$PLUGIN_SRC" ] || [ ! -f "${PLUGIN_SRC}/bin/forgeway-mcp" ]; then
    printf 'forgeway install: extracted %s did not contain a valid Forgeway plugin bundle\n' "$PLUGIN_ASSET" >&2
    exit 1
  fi

  PLUGIN_PARENT="$(dirname "$PLUGIN_DIR")"
  mkdir -p "$PLUGIN_PARENT"
  TMP_PLUGIN_STAGE="$(mktemp -d "${PLUGIN_PARENT}/.forgeway-plugin.tmp.XXXXXX")"
  cp -R "${PLUGIN_SRC}/." "$TMP_PLUGIN_STAGE"
  chmod 0755 "$TMP_PLUGIN_STAGE" "${TMP_PLUGIN_STAGE}/bin/forgeway-mcp"

  BACKUP_CONTAINER=""
  BACKUP_PLUGIN=""
  if [ -e "$PLUGIN_DIR" ] || [ -L "$PLUGIN_DIR" ]; then
    BACKUP_CONTAINER="$(mktemp -d "${PLUGIN_PARENT}/.forgeway-plugin.bak.XXXXXX")"
    BACKUP_PLUGIN="${BACKUP_CONTAINER}/old"
    mv "$PLUGIN_DIR" "$BACKUP_PLUGIN"
  fi
  if mv "$TMP_PLUGIN_STAGE" "$PLUGIN_DIR"; then
    TMP_PLUGIN_STAGE=""
    BACKUP_PLUGIN=""
    if [ -n "$BACKUP_CONTAINER" ]; then
      rm -rf "$BACKUP_CONTAINER"
      BACKUP_CONTAINER=""
    fi
  else
    if [ -n "$BACKUP_PLUGIN" ] && { [ -e "$BACKUP_PLUGIN" ] || [ -L "$BACKUP_PLUGIN" ]; }; then
      mv "$BACKUP_PLUGIN" "$PLUGIN_DIR" || true
      BACKUP_PLUGIN=""
    fi
    if [ -n "$BACKUP_CONTAINER" ]; then
      rm -rf "$BACKUP_CONTAINER"
      BACKUP_CONTAINER=""
    fi
    exit 1
  fi

  printf 'Installed Forgeway portable plugin to %s\n' "$PLUGIN_DIR" >&2
fi

case ":${PATH:-}:" in
  *":${INSTALL_DIR}:"*) ;;
  *)
    # shellcheck disable=SC2016
    printf 'Add %s to your PATH:\n  export PATH="%s:$PATH"\n' "$INSTALL_DIR" "$INSTALL_DIR" >&2
    ;;
esac
