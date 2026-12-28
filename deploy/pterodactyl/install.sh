#!/usr/bin/env bash
# Install a ready-to-run RustDepot release without compiling anything.
#
# Usage:
#   ./install.sh
#   INSTALL_DIR=/opt/rustdepot APP_VERSION=v0.1.0 ./install.sh
#
# Optional environment:
#   INSTALL_DIR         Destination for rustdepot, start.sh, and version state (default: current directory).
#   GITHUB_REPOSITORY   GitHub owner/repository (default: daniil-pereverzev/RustDepot).
#   APP_VERSION         "latest" or an exact release tag such as v0.1.0 (default: latest).
#   DATA_DIR            Runtime data directory (default: ./data). Never used as an install workspace.
#   PANEL_SPOOL         Optional panel install-container spool (normally unset; the egg sets /mnt/server).
#   BOT_TOKEN/OWNER_ID  Required by the bot at runtime, not by this installer.

set -euo pipefail

INSTALL_DIR="${INSTALL_DIR:-$PWD}"
GITHUB_REPOSITORY="${GITHUB_REPOSITORY:-daniil-pereverzev/RustDepot}"
APP_VERSION="${APP_VERSION:-latest}"
DATA_DIR="${DATA_DIR:-./data}"
PANEL_SPOOL="${PANEL_SPOOL:-}"
START_SCRIPT_SOURCE="${START_SCRIPT_SOURCE:-$(dirname -- "${BASH_SOURCE[0]}")/start.sh}"

# Install only missing utilities. Panel installation containers run as root;
# standalone users need root only when packages actually have to be installed.
need_packages=0
for command_name in curl tar gzip sha256sum realpath mktemp mv chmod cp uname; do
    if ! command -v "$command_name" >/dev/null 2>&1; then
        need_packages=1
    fi
done
if [ ! -r /etc/ssl/certs/ca-certificates.crt ]; then
    need_packages=1
fi
if [ "$need_packages" -eq 1 ]; then
    if [ "$(id -u)" -ne 0 ]; then
        printf 'ERROR: missing utilities require root to run apt-get.\n' >&2
        exit 1
    fi
    if ! command -v apt-get >/dev/null 2>&1; then
        printf 'ERROR: utilities are missing and apt-get is unavailable.\n' >&2
        exit 1
    fi
    export DEBIAN_FRONTEND=noninteractive
    apt-get update
    apt-get install -y --no-install-recommends curl ca-certificates tar gzip coreutils
fi

if [[ ! "$GITHUB_REPOSITORY" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]]; then
    printf 'ERROR: invalid GITHUB_REPOSITORY: %s\n' "$GITHUB_REPOSITORY" >&2
    exit 1
fi
if [ "$APP_VERSION" != "latest" ] && [[ ! "$APP_VERSION" =~ ^v[0-9A-Za-z._-]+$ ]]; then
    printf 'ERROR: APP_VERSION must be "latest" or a tag such as v0.1.0.\n' >&2
    exit 1
fi

mkdir -p -- "$INSTALL_DIR"
INSTALL_DIR="$(cd -- "$INSTALL_DIR" && pwd -P)"
if [[ "$DATA_DIR" = /* ]]; then
    DATA_DIR_ABS="$(realpath -m -- "$DATA_DIR")"
else
    DATA_DIR_ABS="$(realpath -m -- "${INSTALL_DIR}/${DATA_DIR}")"
fi
if [ "$DATA_DIR_ABS" = "/" ] || [ "$INSTALL_DIR" = "$DATA_DIR_ABS" ]; then
    printf 'ERROR: INSTALL_DIR must not be DATA_DIR or a directory inside it.\n' >&2
    exit 1
fi
case "$INSTALL_DIR" in
    "${DATA_DIR_ABS}"/*)
        printf 'ERROR: INSTALL_DIR must not be DATA_DIR or a directory inside it.\n' >&2
        exit 1
        ;;
esac

case "$(uname -m)" in
    x86_64)
        TARGET="x86_64-unknown-linux-gnu"
        ;;
    aarch64|arm64)
        TARGET="aarch64-unknown-linux-gnu"
        ;;
    *)
        printf 'ERROR: unsupported architecture: %s\n' "$(uname -m)" >&2
        exit 1
        ;;
esac

RELEASES_URL="https://github.com/${GITHUB_REPOSITORY}/releases"
if [ "$APP_VERSION" = "latest" ]; then
    DOWNLOAD_BASE_URL="${RELEASES_URL}/latest/download/"
    if ! API_RESPONSE="$(curl --fail --silent --show-error --location --connect-timeout 10 --max-time 30 -H 'Accept: application/vnd.github+json' "https://api.github.com/repos/${GITHUB_REPOSITORY}/releases/latest")"; then
        printf 'ERROR: could not resolve the latest stable release.\n' >&2
        exit 1
    fi
    TAG_REGEX='"tag_name"[[:space:]]*:[[:space:]]*"([^"]+)"'
    if [[ "$API_RESPONSE" =~ $TAG_REGEX ]]; then
        INSTALLED_VERSION="${BASH_REMATCH[1]}"
    else
        printf 'ERROR: GitHub response did not contain a release tag_name.\n' >&2
        exit 1
    fi
else
    DOWNLOAD_BASE_URL="${RELEASES_URL}/download/${APP_VERSION}/"
    INSTALLED_VERSION="$APP_VERSION"
fi
if [[ ! "$INSTALLED_VERSION" =~ ^v[0-9A-Za-z._-]+$ ]]; then
    printf 'ERROR: GitHub returned an invalid release tag.\n' >&2
    exit 1
fi

ARCHIVE="rustdepot-${TARGET}.tar.gz"
TMP_DIR="$(mktemp -d "${INSTALL_DIR}/.rustdepot-install.XXXXXX")"
PANEL_TMP_DIR=""
cleanup() {
    rm -rf -- "$TMP_DIR"
    if [ -n "$PANEL_TMP_DIR" ]; then
        rm -rf -- "$PANEL_TMP_DIR"
    fi
}
trap cleanup EXIT

printf 'Downloading RustDepot %s for %s...\n' "$INSTALLED_VERSION" "$TARGET"
curl --fail --silent --show-error --location --retry 3 --connect-timeout 10 --max-time 180 \
    --output "${TMP_DIR}/${ARCHIVE}" "${DOWNLOAD_BASE_URL}${ARCHIVE}"
curl --fail --silent --show-error --location --retry 3 --connect-timeout 10 --max-time 60 \
    --output "${TMP_DIR}/${ARCHIVE}.sha256" "${DOWNLOAD_BASE_URL}${ARCHIVE}.sha256"

if ! (cd -- "$TMP_DIR" && sha256sum -c "${ARCHIVE}.sha256"); then
    printf 'ERROR: checksum verification failed for %s; installation aborted.\n' "$ARCHIVE" >&2
    exit 1
fi

tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "$TMP_DIR" rustdepot
chmod +x "${TMP_DIR}/rustdepot"
mv -f "${TMP_DIR}/rustdepot" "${INSTALL_DIR}/rustdepot"
printf '%s\n' "$INSTALLED_VERSION" > "${TMP_DIR}/.rustdepot-version"
mv -f "${TMP_DIR}/.rustdepot-version" "${INSTALL_DIR}/.rustdepot-version"
if [ ! -f "$START_SCRIPT_SOURCE" ]; then
    printf 'ERROR: start.sh is missing at %s.\n' "$START_SCRIPT_SOURCE" >&2
    exit 1
fi
cp -f -- "$START_SCRIPT_SOURCE" "${TMP_DIR}/start.sh"
if [ ! -s "${TMP_DIR}/start.sh" ]; then
    printf 'ERROR: start.sh is empty at %s.\n' "$START_SCRIPT_SOURCE" >&2
    exit 1
fi
chmod 0755 "${TMP_DIR}/start.sh"
mv -f "${TMP_DIR}/start.sh" "${INSTALL_DIR}/start.sh"

# Pterodactyl install containers persist /mnt/server, while the runtime uses
# /home/container. When requested, copy only these three files to that spool.
# Refuse any spool location that is DATA_DIR or inside DATA_DIR.
if [ -n "$PANEL_SPOOL" ] && [ -d "$PANEL_SPOOL" ]; then
    PANEL_SPOOL_ABS="$(realpath -m -- "$PANEL_SPOOL")"
    if [ "$PANEL_SPOOL_ABS" != "$INSTALL_DIR" ]; then
        if [ "$PANEL_SPOOL_ABS" = "$DATA_DIR_ABS" ]; then
            printf 'ERROR: PANEL_SPOOL must not be DATA_DIR or a directory inside it.\n' >&2
            exit 1
        fi
        case "$PANEL_SPOOL_ABS" in
            "${DATA_DIR_ABS}"/*)
                printf 'ERROR: PANEL_SPOOL must not be DATA_DIR or a directory inside it.\n' >&2
                exit 1
                ;;
        esac
        PANEL_TMP_DIR="$(mktemp -d "${PANEL_SPOOL_ABS}/.rustdepot-panel.XXXXXX")"
        cp -f -- "${INSTALL_DIR}/rustdepot" "${PANEL_TMP_DIR}/rustdepot"
        cp -f -- "${INSTALL_DIR}/.rustdepot-version" "${PANEL_TMP_DIR}/.rustdepot-version"
        cp -f -- "${INSTALL_DIR}/start.sh" "${PANEL_TMP_DIR}/start.sh"
        chmod 0755 "${PANEL_TMP_DIR}/rustdepot" "${PANEL_TMP_DIR}/start.sh"
        mv -f -- "${PANEL_TMP_DIR}/rustdepot" "${PANEL_SPOOL_ABS}/rustdepot"
        mv -f -- "${PANEL_TMP_DIR}/.rustdepot-version" "${PANEL_SPOOL_ABS}/.rustdepot-version"
        mv -f -- "${PANEL_TMP_DIR}/start.sh" "${PANEL_SPOOL_ABS}/start.sh"
        rm -rf -- "$PANEL_TMP_DIR"
        PANEL_TMP_DIR=""
        printf 'Copied the binary, version state, and start.sh to panel spool %s.\n' "$PANEL_SPOOL_ABS"
    fi
fi

printf 'Installed RustDepot %s at %s/rustdepot.\n' "$INSTALLED_VERSION" "$INSTALL_DIR"
printf 'DATA_DIR=%s was not modified.\n' "$DATA_DIR_ABS"
