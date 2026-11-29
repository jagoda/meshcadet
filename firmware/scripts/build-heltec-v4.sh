#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# Build (and optionally flash + monitor) the Heltec WiFi LoRa 32 V4 R2 +
# TFT/touch-kit firmware (ADR-0016 slice d1).
#
# WHY THIS SCRIPT EXISTS: the Heltec V4 R2 is a 2 MB QUAD-PSRAM part. The repo
# default sdkconfig is the T-Deck's 8 MB OCTAL one, which on this board drives
# GPIO33-37 as an octal bus (GPIO33 is the panel's MOSI here) and fails
# `esp_psram_init`. The overlay `sdkconfig.heltec-v4.defaults` flips exactly the
# PSRAM mode; the firmware additionally checks the initialised size against the
# board profile at boot and refuses to run the UI on a mismatch.
#
# The overlay is applied through esp-idf-sys's `ESP_IDF_SDKCONFIG_DEFAULTS`
# environment variable, so it changes NOTHING in the repo and nothing in any
# default build: unset the variable (i.e. plain `cargo build`) and the T-Deck
# production sdkconfig is back, byte for byte.
#
# The variable is also the build-mode witness: this script exports
# MESHCADET_HELTEC_V4_PSRAM_MODE=quad, which `firmware/src/main.rs` reads with
# `option_env!` and prints at boot alongside the actual `esp_psram_get_size()`
# reading. A plain `cargo build --features board-heltec-v4` prints
# `build_psram_mode=unset` and is expected to fail the runtime size assertion
# (it inherits the T-Deck octal config).
#
# USAGE
#   cd firmware
#   . ~/export-esp.sh
#   bash scripts/build-heltec-v4.sh            # build only
#   bash scripts/build-heltec-v4.sh --flash    # build, flash, then monitor
#
# This build ENABLES TX. The FEM is a KCT8103L (V4.3) with no TX bypass, so
# every TX is a PA-path TX at the clamped 9 dBm SX1262 drive. The nominal
# 22 dBm antenna figure is derived from the FEM's 13 dB gain (a figure not
# traced to a datasheet in this tree) and has not been bench-measured on this
# unit. Radio::transmit raises CTX for the keyed interval
# and drives it low again on every exit path. **Do not transmit without an
# antenna fitted**: the firmware cannot detect one, and the PA dissipates the
# reflected power. The battery meter is now real (Heltec schematic 390k/100k
# divider, ADC1_CH0/GPIO1, gate GPIO37) and the dispatcher blocks TX below
# 3.3 V once the meter has boot-settled and is not on external power, but a
# high-resistance cell can still sag under a PA pulse — use a supply that can
# carry the PA.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
FIRMWARE_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$FIRMWARE_DIR"

TARGET=xtensa-esp32s3-espidf

# Self-heal the recursive `out/target` directory copies the esp-idf-sys
# partitions.csv glob creates under the target dir before cargo starts.
# Idempotent and a no-op on a clean target; see the script header.
bash "$SCRIPT_DIR/prune-nested-targets.sh"

# Later files win: this overlay only flips the PSRAM bus mode to quad.
export ESP_IDF_SDKCONFIG_DEFAULTS="sdkconfig.defaults;sdkconfig.heltec-v4.defaults"
# Witness read by `firmware/src/main.rs` (option_env!) so the boot log states
# which PSRAM mode this image was compiled with.
export MESHCADET_HELTEC_V4_PSRAM_MODE=quad

if [ "${1:-}" = "--flash" ]; then
    echo "=== heltec-v4: build + flash + monitor (R2 quad PSRAM overlay) ==="
    cargo build --target "$TARGET" --features board-heltec-v4
    # Image identity gate BEFORE anything is written to flash: this image must
    # carry this board's slug, not the base sdkconfig's "tdeck-plus".
    bash "$SCRIPT_DIR/verify-board-image.sh" heltec-v4 \
        "target/$TARGET/debug/meshcadet-firmware"
    cargo run --target "$TARGET" --features board-heltec-v4
elif [ $# -eq 0 ]; then
    echo "=== heltec-v4: build (R2 quad PSRAM overlay) ==="
    cargo build --target "$TARGET" --features board-heltec-v4
    # Image identity gate: `esp_app_desc.version` must be this board's slug
    # (see scripts/verify-board-image.sh and xtask/src/board_slug.rs).
    bash "$SCRIPT_DIR/verify-board-image.sh" heltec-v4 \
        "target/$TARGET/debug/meshcadet-firmware"
    echo
    echo "Built: target/$TARGET/debug/meshcadet-firmware"
    echo "Flash + monitor with: bash scripts/build-heltec-v4.sh --flash"
else
    echo "usage: $0 [--flash]" >&2
    exit 2
fi
