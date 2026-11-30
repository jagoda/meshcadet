#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
#
# firmware/scripts/verify-board-image.sh <board-name> <elf>
#
# Image-identity gate for a NON-default board build: turn the built ELF into an
# app image and fail unless its `esp_app_desc_t.version` is the slug that board
# must carry.
#
# esptool availability is the one exception to "fail": if no bootstrapped
# ESP-IDF python env can be found, this gate WARNS and exits 0 instead of
# turning the caller's already-successful build red — the ELF is linked, and
# what is unavailable is this gate's own elf2image step. Discovery follows
# symlinks for that reason; see the `find -L` note below.
#
# WHY THIS EXISTS: `firmware/sdkconfig.defaults` makes `esp_app_desc.version` a
# STATIC per-board slug (`CONFIG_APP_PROJECT_VER_FROM_CONFIG`, see
# `xtask/src/app_desc.rs`). It is the only pre-flash way to tell a T-Deck image
# from a Heltec one — both boards are ESP32-S3 parts with the same USB VID/PID —
# so it has to be right, and "right" is per board. The default (T-Deck) build's
# descriptor is checked in CI and in `firmware/release-container/build.sh`; the
# Heltec board build and the Heltec probe build had no such check, which is how
# the first Heltec board image shipped booting `App version: tdeck-plus` (its
# sdkconfig overlay flipped the PSRAM mode but never restated the slug, and
# sdkconfig defaults inherit).
#
# The expected slug comes from `xtask`'s board matrix
# (`xtask/src/board_slug.rs::BOARD_BUILDS`), addressed by board NAME, so this
# script and CI cannot drift from the matrix. Run
# `cargo run -p xtask --bin xtask -- verify-board-slugs` to see it.
#
# Called by `scripts/build-heltec-v4.sh` and `scripts/build-heltec-probe.sh`
# after every successful build, so a dev build of either board cannot produce a
# mislabelled image.
#
# USAGE (from anywhere; run after `cargo build --features <board>`):
#   bash scripts/verify-board-image.sh heltec-v4 target/xtensa-esp32s3-espidf/debug/meshcadet-firmware
#   bash scripts/verify-board-image.sh heltec-probe target/xtensa-esp32s3-espidf/debug/meshcadet-firmware
set -euo pipefail

BOARD="${1:?usage: $0 <board-name> <elf>}"
ELF="${2:?usage: $0 <board-name> <elf>}"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
FIRMWARE_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
REPO_ROOT="$(cd "$FIRMWARE_DIR/.." && pwd)"

if [[ ! -f "$ELF" ]]; then
  echo "verify-board-image.sh: no such ELF: $ELF (did the cargo build succeed?)" >&2
  exit 1
fi

# esptool from the ESP-IDF python env esp-idf-sys bootstrapped — the same kind
# of env firmware/release-container/build.sh and CI use. No separate esptool
# install. Pick the first candidate env that can actually import esptool: a
# project-local `.embuild` can hold more than one (e.g. one left by a different
# host/machine), and only the one esp-idf-sys installed this project's tools
# into has it.
#
# `find -L` is deliberate: `firmware/.embuild` is often a SYMLINK (git worktree
# isolation, a shared toolchain cache, a container bind mount), and GNU find's
# default -P never descends into a symlink named on the command line — so the
# env stayed undiscovered and this gate exited 1 AFTER a successful link.
# -L follows the symlink (and any symlinked dir inside it); -maxdepth 4 still
# bounds the walk.
IDF_PYTHON=""
while IFS= read -r env_dir; do
  if "$env_dir/bin/python" -c 'import esptool' >/dev/null 2>&1; then
    IDF_PYTHON="$env_dir/bin/python"
    break
  fi
done < <(find -L "$FIRMWARE_DIR/.embuild" "$HOME/.espressif" -maxdepth 4 \
           -type d -name 'idf*_env' -print 2>/dev/null | sort)
if [[ -z "$IDF_PYTHON" ]]; then
  # The ELF above exists, i.e. the build this gate is attached to succeeded.
  # esptool only powers THIS script's elf2image + descriptor read, so name
  # exactly what could not be checked and leave the build green.
  echo "verify-board-image.sh: WARNING: esptool unavailable — no ESP-IDF python env" >&2
  echo "  (idf*_env) found under firmware/.embuild (followed through symlinks) or" >&2
  echo "  ~/.espressif, so the app-image identity check was SKIPPED: the ELF was" >&2
  echo "  built, but its esp_app_desc.version board slug ($BOARD) was NOT verified." >&2
  echo "  Run the build once so esp-idf-sys bootstraps the env, then re-run this gate." >&2
  exit 0
fi

# The header timing fields esptool writes here are irrelevant to the descriptor,
# which always starts at 0x20 of the app image (`xtask/src/app_desc.rs`).
APP_BIN="$(mktemp)"
trap 'rm -f "$APP_BIN"' EXIT

"$IDF_PYTHON" -m esptool --chip esp32s3 elf2image -o "$APP_BIN" "$ELF" >/dev/null
# `xtask` is a host-native crate in the ROOT workspace; `firmware/`'s own
# .cargo/config.toml would force the Xtensa target onto it.
( cd "$REPO_ROOT" && cargo run --quiet --locked -p xtask --bin xtask -- \
    verify-app-desc --bin "$APP_BIN" --board "$BOARD" )
