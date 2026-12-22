#!/usr/bin/env sh
# Install a prebuilt Makefast release binary with SHA-256 verification.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/DimitrijeDragasevic/makefast/main/scripts/install.sh | sh
#
# Environment variables:
#   MAKEFAST_VERSION            Release tag (e.g. "v1.0.0") or "latest" (default: latest)
#   MAKEFAST_INSTALL_DIR        Destination directory (default: "$HOME/.local/bin")
#   MAKEFAST_REPO               GitHub "owner/repo" (default: DimitrijeDragasevic/makefast)
#   MAKEFAST_DOWNLOAD_BASE_URL  Override download base URL (for mirrors or offline testing)
#   MAKEFAST_PRINT_TARGET       When set to "1", print the detected target triple and exit 0

set -eu

REPO="${MAKEFAST_REPO:-DimitrijeDragasevic/makefast}"
VERSION="${MAKEFAST_VERSION:-latest}"
INSTALL_DIR="${MAKEFAST_INSTALL_DIR:-$HOME/.local/bin}"

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"

  case "$os" in
    Linux)  os_part="unknown-linux-gnu" ;;
    Darwin) os_part="apple-darwin" ;;
    *)
      printf 'makefast install: unsupported OS "%s" (supported: Linux, macOS; use WSL2 on Windows)\n' "$os" >&2
      exit 1
      ;;
  esac

  case "$arch" in
    x86_64|amd64)  arch_part="x86_64" ;;
    aarch64|arm64) arch_part="aarch64" ;;
    *)
      printf 'makefast install: unsupported CPU architecture "%s" (supported: x86_64, aarch64/arm64)\n' "$arch" >&2
      exit 1
      ;;
  esac

  printf '%s-%s\n' "$arch_part" "$os_part"
}

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    printf 'makefast install: neither sha256sum nor shasum found; cannot verify download integrity\n' >&2
    exit 1
  fi
}

download_file() {
  url="$1"
  dest="$2"
  if command -v curl >/dev/null 2>&1; then
    if [ -n "${GH_TOKEN:-}" ]; then
      curl -fsSL -H "Authorization: Bearer ${GH_TOKEN}" "$url" -o "$dest"
    else
      curl -fsSL "$url" -o "$dest"
    fi
  elif command -v wget >/dev/null 2>&1; then
    wget -qO "$dest" "$url"
  else
    printf 'makefast install: curl or wget is required\n' >&2
    exit 1
  fi
}

TARGET="$(detect_target)"
if [ "${MAKEFAST_PRINT_TARGET:-0}" = "1" ]; then
  printf '%s\n' "$TARGET"
  exit 0
fi

ASSET="makefast-${TARGET}.tar.gz"
if [ -n "${MAKEFAST_DOWNLOAD_BASE_URL:-}" ]; then
  BASE_URL="${MAKEFAST_DOWNLOAD_BASE_URL%/}"
elif [ "$VERSION" = "latest" ]; then
  BASE_URL="https://github.com/${REPO}/releases/latest/download"
else
  BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"
fi

TMP_DIR="$(mktemp -d)"
cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT INT TERM

ARCHIVE_PATH="${TMP_DIR}/${ASSET}"
SUMS_PATH="${TMP_DIR}/SHA256SUMS"

printf 'Downloading %s from %s...\n' "$ASSET" "$BASE_URL" >&2
download_file "${BASE_URL}/${ASSET}" "$ARCHIVE_PATH"
download_file "${BASE_URL}/SHA256SUMS" "$SUMS_PATH"

EXPECTED_SHA="$(awk -v asset="$ASSET" '$2 == asset || $2 == ("*" asset) {print $1; exit}' "$SUMS_PATH")"
if [ -z "$EXPECTED_SHA" ]; then
  printf 'makefast install: checksum entry for %s missing from SHA256SUMS\n' "$ASSET" >&2
  exit 1
fi

ACTUAL_SHA="$(sha256_file "$ARCHIVE_PATH")"
if [ "$ACTUAL_SHA" != "$EXPECTED_SHA" ]; then
  printf 'makefast install: SHA-256 mismatch for %s (expected %s, got %s)\n' "$ASSET" "$EXPECTED_SHA" "$ACTUAL_SHA" >&2
  exit 1
fi

tar -xzf "$ARCHIVE_PATH" -C "$TMP_DIR"

BIN_SRC=""
if [ -f "${TMP_DIR}/makefast" ]; then
  BIN_SRC="${TMP_DIR}/makefast"
else
  BIN_SRC="$(find "$TMP_DIR" -maxdepth 2 -type f -name makefast | head -n 1 || true)"
fi

if [ -z "$BIN_SRC" ] || [ ! -f "$BIN_SRC" ]; then
  printf 'makefast install: extracted archive did not contain a makefast binary\n' >&2
  exit 1
fi

mkdir -p "$INSTALL_DIR"
cp "$BIN_SRC" "${INSTALL_DIR}/makefast"
chmod 0755 "${INSTALL_DIR}/makefast"

printf 'Installed makefast to %s/makefast\n' "$INSTALL_DIR" >&2
case ":${PATH:-}:" in
  *":${INSTALL_DIR}:"*) ;;
  *)
    printf 'Add %s to your PATH:\n  export PATH="%s:$PATH"\n' "$INSTALL_DIR" "$INSTALL_DIR" >&2
    ;;
esac
