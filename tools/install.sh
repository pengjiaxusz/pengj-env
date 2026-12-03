#!/usr/bin/env sh
# tools/install.sh
#
# pengj-env One-Liner Quick Installer & Updater for Linux (ADR-0007)
#
# Usage:
#   curl -fsSL https://github.com/pengjiaxusz/pengj-env/releases/latest/download/install.sh | sh
#   PENGJ_ENV_VERSION=v0.2.0 curl -fsSL https://github.com/pengjiaxusz/pengj-env/releases/latest/download/install.sh | sh

set -eu

REPO="pengjiaxusz/pengj-env"
INSTALL_DIR="${PENGJ_ENV_INSTALL_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/pengj-env/bin}"
VERSION="${PENGJ_ENV_VERSION:-}"

if [ -n "$VERSION" ]; then
    case "$VERSION" in
        v*) TAG="$VERSION" ;;
        *)  TAG="v${VERSION}" ;;
    esac
    BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"
else
    BASE_URL="https://github.com/${REPO}/releases/latest/download"
fi

OS="$(uname -s)"
ARCH="$(uname -m)"

if [ "$OS" != "Linux" ]; then
    echo "Error: install.sh supports Linux only (detected: $OS)." >&2
    exit 1
fi

case "$ARCH" in
    x86_64|amd64)
        ASSET_NAME="pengj-env-linux-x86_64.tar.gz"
        ;;
    aarch64|arm64)
        ASSET_NAME="pengj-env-linux-arm64.tar.gz"
        ;;
    *)
        echo "Error: unsupported Linux architecture '$ARCH' (supported: x86_64, aarch64)." >&2
        exit 1
        ;;
esac

download_file() {
    url="$1"
    dest="$2"
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL --connect-timeout 15 --max-time 120 -o "$dest" "$url"
    elif command -v wget >/dev/null 2>&1; then
        wget -q -T 30 -O "$dest" "$url"
    else
        echo "Error: neither 'curl' nor 'wget' is available." >&2
        return 1
    fi
}

compute_sha256() {
    file="$1"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$file" | awk '{print tolower($1)}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$file" | awk '{print tolower($1)}'
    else
        echo "Error: neither 'sha256sum' nor 'shasum' is available for integrity verification." >&2
        return 1
    fi
}

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/pengj-env-install.XXXXXX")"
cleanup() {
    rm -rf "$TMP_DIR"
}
trap cleanup EXIT INT TERM

SUMS_FILE="${TMP_DIR}/SHA256SUMS.txt"
ARCHIVE_FILE="${TMP_DIR}/${ASSET_NAME}"

echo "--> Downloading checksum manifest (${BASE_URL}/SHA256SUMS.txt)..."
download_file "${BASE_URL}/SHA256SUMS.txt" "$SUMS_FILE"

EXPECTED_HASH="$(awk -v target="$ASSET_NAME" '
    $0 !~ /^[[:space:]]*#/ && NF >= 2 {
        name = $2
        sub(/^\*/, "", name)
        if (name == target) {
            print tolower($1)
            exit
        }
    }
' "$SUMS_FILE")"

if [ -z "$EXPECTED_HASH" ]; then
    echo "Error: SHA256SUMS.txt does not contain an entry for '${ASSET_NAME}'." >&2
    exit 1
fi

echo "--> Downloading ${ASSET_NAME}..."
download_file "${BASE_URL}/${ASSET_NAME}" "$ARCHIVE_FILE"

ACTUAL_HASH="$(compute_sha256 "$ARCHIVE_FILE")"
if [ "$ACTUAL_HASH" != "$EXPECTED_HASH" ]; then
    echo "Error: SHA-256 verification failed for ${ASSET_NAME}." >&2
    echo "  expected: ${EXPECTED_HASH}" >&2
    echo "  actual:   ${ACTUAL_HASH}" >&2
    exit 1
fi
echo "--> SHA-256 verified: ${ACTUAL_HASH}"

EXTRACT_DIR="${TMP_DIR}/extracted"
mkdir -p "$EXTRACT_DIR" "$INSTALL_DIR"
tar -xzf "$ARCHIVE_FILE" -C "$EXTRACT_DIR"

install_binary() {
    bin_name="$1"
    if [ -f "${EXTRACT_DIR}/pengj-env/${bin_name}" ]; then
        src="${EXTRACT_DIR}/pengj-env/${bin_name}"
    elif [ -f "${EXTRACT_DIR}/${bin_name}" ]; then
        src="${EXTRACT_DIR}/${bin_name}"
    else
        echo "Error: extracted archive missing required binary '${bin_name}'." >&2
        exit 1
    fi
    staged="${INSTALL_DIR}/.${bin_name}.new.$$"
    cp "$src" "$staged"
    chmod 0755 "$staged"
    mv -f "$staged" "${INSTALL_DIR}/${bin_name}"
}

install_binary "pengj-env"
install_binary "pengj-env-gui"

echo ""
echo "Installed pengj-env and pengj-env-gui to: ${INSTALL_DIR}"
"${INSTALL_DIR}/pengj-env" --version || true

case ":${PATH}:" in
    *":${INSTALL_DIR}:"*) ;;
    *)
        echo ""
        echo "Add the following line to your shell profile (~/.bashrc, ~/.zshrc, etc.):"
        echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
        ;;
esac
