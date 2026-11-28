#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# Build (and optionally flash + monitor) the Heltec V4 hardware-identify probe.
#
# WHY THIS SCRIPT EXISTS: the probe must be compiled with the R2 (2 MB QUAD
# PSRAM) sdkconfig, not the repo's default T-Deck (8 MB OCTAL) one — otherwise a
# "0 MB PSRAM" reading cannot distinguish an R2 part from an R8 part. See
# sdkconfig.heltec-probe.defaults for the full rationale.
#
# The overlay is applied through esp-idf-sys's `ESP_IDF_SDKCONFIG_DEFAULTS`
# environment variable, so it changes NOTHING in the repo and nothing in any
# default build: unset the variable (i.e. plain `cargo build`) and the
# production sdkconfig is back, byte for byte.
#
# The variable is also the probe's build-mode witness: this script exports
# MESHCADET_HELTEC_PROBE_PSRAM_MODE=quad, which `firmware/src/heltec_probe.rs`
# reads with `option_env!` and prints as `probe: psram build_mode=quad`. A plain
# `cargo build --features heltec-probe` prints `build_mode=unset` plus a warning
# instead of silently mis-reporting the memory part.
#
# The `heltec-probe` cargo feature also selects the Heltec V4 board target
# (`board-heltec-v4` in firmware/Cargo.toml), so the board tables compiled into
# this image agree with the `heltec-v4` descriptor this script verifies below —
# a probe image can no longer be a T-Deck-table build wearing a Heltec label
# (firmware/src/main.rs has a compile_error! guard for that state).
#
# USAGE
#   cd firmware
#   . ../scripts/../../export-esp.sh   # or ~/export-esp.sh, as for any build
#   bash scripts/build-heltec-probe.sh            # build only
#   bash scripts/build-heltec-probe.sh --flash    # build, flash, then monitor
#
# The `--flash` path reuses the normal cargo runner
# (scripts/flash-with-partition-table.sh), so the bootloader/partition-table
# repair and `--no-skip` staleness fix apply exactly as for a normal build.
#
# WHAT TO LOOK FOR ON THE SERIAL CONSOLE
#   probe: begin ...             build identity + git SHA
#   probe: chip ...              ESP32-S3 model/revision, flash MB, base MAC
#   probe: psram ...             R2 vs R8 answer (verdict=MATCHES_CONFIGURED)
#   probe: fem ...               GC1109 vs KCT8103L answer (verdict=...)
#   probe: vext ...              external rail enabled (gpio36=LOW)
#   probe: i2c bus=touch ...     0x2E = CHSC6x touch controller present
#   probe: i2c bus=oled ...      0x3C/0x3D would mean the BARE board
#   probe: gpio45 ...            informational only
#   probe: panel ...             only when the touch kit is confirmed
#   probe: rotation ...          reference frame, pre/post-switch facts, repaints,
#                                clipping-trap verdict and timings (landscape ↔
#                                portrait, 3 s hold each way)
#   probe: done                  every stage ran (stages_failed= counts failures)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
FIRMWARE_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$FIRMWARE_DIR"

TARGET=xtensa-esp32s3-espidf

# Self-heal the recursive `out/target` directory copies the esp-idf-sys
# partitions.csv glob creates under the target dir before cargo starts.
# Idempotent and a no-op on a clean target; see the script header.
bash "$SCRIPT_DIR/prune-nested-targets.sh"

# Applied by esp-idf-sys (later files win); the probe overlay only flips the
# PSRAM bus mode to quad.
export ESP_IDF_SDKCONFIG_DEFAULTS="sdkconfig.defaults;sdkconfig.heltec-probe.defaults"
# Witness read by `firmware/src/heltec_probe.rs` (option_env!) so the serial log
# states which PSRAM mode was actually compiled in.
export MESHCADET_HELTEC_PROBE_PSRAM_MODE=quad

if [ "${1:-}" = "--flash" ]; then
    echo "=== heltec-probe: build + flash + monitor (quad PSRAM overlay) ==="
    cargo build --target "$TARGET" --features heltec-probe
    # Image identity gate BEFORE anything is written to flash: the probe runs
    # on the Heltec V4, so its image must carry "heltec-v4" rather than the
    # base sdkconfig's "tdeck-plus" (see scripts/verify-board-image.sh).
    bash "$SCRIPT_DIR/verify-board-image.sh" heltec-probe \
        "target/$TARGET/debug/meshcadet-firmware"
    cargo run --target "$TARGET" --features heltec-probe
elif [ $# -eq 0 ]; then
    echo "=== heltec-probe: build (quad PSRAM overlay) ==="
    cargo build --target "$TARGET" --features heltec-probe
    # Image identity gate: `esp_app_desc.version` must be the slug of the board
    # this probe identifies (see scripts/verify-board-image.sh).
    bash "$SCRIPT_DIR/verify-board-image.sh" heltec-probe \
        "target/$TARGET/debug/meshcadet-firmware"
    echo
    echo "Built: target/$TARGET/debug/meshcadet-firmware"
    echo "Flash + monitor with: bash scripts/build-heltec-probe.sh --flash"
else
    echo "usage: $0 [--flash]" >&2
    exit 2
fi
