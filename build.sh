#!/usr/bin/env bash

# Build script for mate
# Use:
# <empty>: build the release binary
# setup: install build and runtime dependencies
# test: run the unit tests
# install: build and deploy system-wide (DESTDIR=dir stages into dir without sudo)
# restart: stop the running mate, start it again; extra arguments are passed to it
# run: install and restart
# uninstall: stop the running mate and remove everything install placed (honours DESTDIR)
# MATE_BUILD_JOBS=N: parallel compile jobs (default: all cores)

set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")"

BIN=mate
JOBS="${MATE_BUILD_JOBS:-$(nproc)}"
DESTDIR="${DESTDIR:-}"
DATA=/usr/share/mate
ASSETS=(
    keqing.vrm
)

as_root() { if [[ -z "$DESTDIR" ]]; then sudo "$@"; else "$@"; fi; }

cmd_default() { cargo build --release -j "$JOBS"; }
cmd_setup() { sudo pacman -Syu --needed rust pkgconf wayland wayland-protocols libxkbcommon vulkan-icd-loader mesa; }
cmd_test() { cargo test --release -j "$JOBS"; }

cmd_install() {
    cmd_default
    as_root install -Dm755 "target/release/$BIN" "$DESTDIR/usr/bin/$BIN"
    as_root install -Dm644 "asset/$BIN.desktop" "$DESTDIR/usr/share/applications/$BIN.desktop"
    local asset
    for asset in "${ASSETS[@]}"; do
        as_root install -Dm644 "asset/$asset" "$DESTDIR$DATA/$asset"
    done
    # Mate Engine's clips baked onto the model by tools/bake_clips; mate runs without them.
    if compgen -G "asset/clips/*.json" >/dev/null; then
        # Clear clips a rename left behind, which would load twice.
        as_root rm -rf "$DESTDIR$DATA/clips"
        as_root install -Dm644 -t "$DESTDIR$DATA/clips" asset/clips/*.json
    fi
}

cmd_restart() {
    pkill -x "$BIN" 2>/dev/null || true
    # The old one holds the instance lock until it exits.
    while pgrep -x "$BIN" >/dev/null; do sleep 0.1; done
    "$BIN" "$@"
}
cmd_run() { cmd_install; cmd_restart "$@"; }

cmd_uninstall() {
    [[ -n "$DESTDIR" ]] || pkill -x "$BIN" 2>/dev/null || true
    as_root rm -rf "$DESTDIR/usr/bin/$BIN" "$DESTDIR/usr/share/applications/$BIN.desktop" "$DESTDIR$DATA"
}

main() {
    local cmd="${1:-default}"
    case "$cmd" in
    default | setup | test | install | restart | run | uninstall) shift || true; "cmd_$cmd" "$@" ;;
    *) echo "unknown command: $cmd" >&2; exit 2 ;;
    esac
}

main "$@"
