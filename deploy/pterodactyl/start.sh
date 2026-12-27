#!/usr/bin/env bash
# Start RustDepot from the directory containing this script and the binary.
#
# Usage:
#   BOT_TOKEN=... OWNER_ID=... ./start.sh
#
# AUTO_UPDATE=0 disables all network update logic. With AUTO_UPDATE=1,
# APP_VERSION=latest tracks the latest stable tag and APP_VERSION=vX.Y.Z pins
# that exact tag. Updates run only here, at start time, never in the background.
# The egg embeds this same logic with /home/container as the working directory.
#
# Deliberately no "set -e": an update failure must not prevent the existing
# binary from starting. Every update error is handled explicitly instead.

set -uo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)" || exit 1
cd -- "$SCRIPT_DIR" || {
    printf 'ERROR: cannot enter the RustDepot application directory.\n' >&2
    exit 1
}

GITHUB_REPOSITORY="${GITHUB_REPOSITORY:-daniil-pereverzev/RustDepot}"
AUTO_UPDATE="${AUTO_UPDATE:-1}"
APP_VERSION="${APP_VERSION:-latest}"
DATA_DIR="${DATA_DIR:-./data}"
STATE_FILE=".rustdepot-version"
TEMP_DIR=""

log() {
    printf '[rustdepot] %s\n' "$*"
}

warn() {
    # Warnings intentionally go to stdout so they are visible in panel consoles.
    printf '[rustdepot] WARNING: %s\n' "$*"
}

cleanup() {
    if [ -n "${TEMP_DIR}" ] && [ -d "${TEMP_DIR}" ]; then
        rm -rf -- "${TEMP_DIR}"
    fi
    TEMP_DIR=""
}
trap cleanup EXIT

update_release() {
    local desired="$APP_VERSION"
    local response tag_regex installed machine target archive base_url
    local command_name app_dir_abs data_dir_abs

    for command_name in curl tar gzip sha256sum realpath mktemp mv chmod rm uname; do
        if ! command -v "$command_name" >/dev/null 2>&1; then
            warn "required command '$command_name' is unavailable; skipping update."
            return 1
        fi
    done

    if [[ ! "$GITHUB_REPOSITORY" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]]; then
        warn "invalid GITHUB_REPOSITORY; skipping update."
        return 1
    fi

    app_dir_abs="$(pwd -P)"
    if [[ "$DATA_DIR" = /* ]]; then
        data_dir_abs="$(realpath -m -- "$DATA_DIR")"
    else
        data_dir_abs="$(realpath -m -- "${app_dir_abs}/${DATA_DIR}")"
    fi
    if [ "$data_dir_abs" = "/" ]; then
        warn "DATA_DIR is the filesystem root; skipping update to protect data."
        return 1
    fi
    case "$app_dir_abs" in
        "${data_dir_abs}"|"${data_dir_abs}"/*)
            warn "the application directory is inside DATA_DIR; skipping update to protect data."
            return 1
            ;;
    esac

    if [ "$desired" = "latest" ]; then
        if ! response="$(curl --fail --silent --show-error --location --connect-timeout 10 --max-time 30 -H 'Accept: application/vnd.github+json' "https://api.github.com/repos/${GITHUB_REPOSITORY}/releases/latest")"; then
            warn "GitHub latest-release query failed; skipping update."
            return 1
        fi
        tag_regex='"tag_name"[[:space:]]*:[[:space:]]*"([^"]+)"'
        if [[ "$response" =~ $tag_regex ]]; then
            desired="${BASH_REMATCH[1]}"
        else
            warn "GitHub response did not contain tag_name; skipping update."
            return 1
        fi
    fi
    if [[ ! "$desired" =~ ^v[0-9A-Za-z._-]+$ ]]; then
        warn "invalid APP_VERSION or release tag; skipping update."
        return 1
    fi

    installed=""
    if [ -f "$STATE_FILE" ]; then
        IFS= read -r installed < "$STATE_FILE" || true
    fi
    if [ -x ./rustdepot ] && [ "$installed" = "$desired" ]; then
        log "version ${desired} is already installed."
        return 0
    fi

    machine="$(uname -m)" || {
        warn "could not detect architecture; skipping update."
        return 1
    }
    case "$machine" in
        x86_64)
            target="x86_64-unknown-linux-gnu"
            ;;
        aarch64|arm64)
            target="aarch64-unknown-linux-gnu"
            ;;
        *)
            warn "unsupported architecture '$machine'; skipping update."
            return 1
            ;;
    esac

    archive="rustdepot-${target}.tar.gz"
    base_url="https://github.com/${GITHUB_REPOSITORY}/releases/download/${desired}/"
    if ! TEMP_DIR="$(mktemp -d ./.rustdepot-update.XXXXXX)"; then
        TEMP_DIR=""
        warn "could not create a same-filesystem temporary directory; skipping update."
        return 1
    fi

    log "downloading RustDepot ${desired} for ${target}."
    if ! curl --fail --silent --show-error --location --connect-timeout 10 --max-time 120 \
        --output "${TEMP_DIR}/${archive}" "${base_url}${archive}"; then
        warn "release download failed; keeping the previous binary."
        return 1
    fi
    if ! curl --fail --silent --show-error --location --connect-timeout 10 --max-time 60 \
        --output "${TEMP_DIR}/${archive}.sha256" "${base_url}${archive}.sha256"; then
        warn "checksum download failed; keeping the previous binary."
        return 1
    fi
    if ! (cd -- "$TEMP_DIR" && sha256sum -c "${archive}.sha256"); then
        warn "checksum verification failed; keeping the previous binary."
        return 1
    fi
    if ! tar -xzf "${TEMP_DIR}/${archive}" -C "$TEMP_DIR" rustdepot; then
        warn "archive extraction failed; keeping the previous binary."
        return 1
    fi
    if [ ! -f "${TEMP_DIR}/rustdepot" ]; then
        warn "archive did not contain the rustdepot binary; keeping the previous binary."
        return 1
    fi
    if ! chmod +x "${TEMP_DIR}/rustdepot"; then
        warn "could not mark the new binary executable; keeping the previous binary."
        return 1
    fi

    # TEMP_DIR is under the application directory, so this rename is atomic
    # on the same filesystem and leaves the old binary untouched on failure.
    if ! mv -f "${TEMP_DIR}/rustdepot" ./rustdepot; then
        warn "atomic binary replacement failed; keeping the previous binary."
        return 1
    fi
    if ! printf '%s\n' "$desired" > "${TEMP_DIR}/.rustdepot-version"; then
        warn "binary was replaced but the version state could not be written."
        return 1
    fi
    if ! mv -f "${TEMP_DIR}/.rustdepot-version" "./${STATE_FILE}"; then
        warn "binary was replaced but the version state could not be updated."
        return 1
    fi

    log "updated to ${desired}."
    return 0
}

update() {
    local status
    update_release
    status=$?
    cleanup
    return "$status"
}

if [ "$AUTO_UPDATE" = "1" ]; then
    if ! update; then
        warn "update did not complete; starting the existing binary if available."
    fi
elif [ "$AUTO_UPDATE" != "0" ]; then
    warn "AUTO_UPDATE must be 0 or 1; skipping update."
fi

if [ ! -f ./rustdepot ]; then
    printf 'ERROR: ./rustdepot is missing. Run install.sh or reinstall the server before starting.\n' >&2
    exit 1
fi
if [ ! -x ./rustdepot ]; then
    printf 'ERROR: ./rustdepot is not executable. Run install.sh or chmod +x ./rustdepot.\n' >&2
    exit 1
fi

printf 'RUSTDEPOT_READY\n'

exec ./rustdepot
