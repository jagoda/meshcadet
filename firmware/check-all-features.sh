#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# firmware/check-all-features.sh
#
# Cross-compile the firmware for every supported feature configuration to
# verify that it compiles cleanly for xtensa-esp32s3-espidf.
#
# The matrix has two axes: build ROLE (default/production, hil, heltec-probe)
# and BOARD (default T-Deck Plus, board-heltec-v4). A permutation that is only
# reachable through one role or one board is still a build someone can make, so
# it gets a step here — this is the gate that catches a feature combination
# nothing else compiles (see ADR-0016's "check-all-features.sh has to grow a
# second axis").
#
# Prerequisites: run `espup install` and `. ~/export-esp.sh` before executing.
#
# Usage (from repo root or firmware/ directory):
#   cd firmware && bash check-all-features.sh
#
# This script is the firmware build gate: a non-compiling production firmware
# previously passed CI because the workspace `cargo test` (which runs
# on the host toolchain for `protocol` + `host` crates only) never exercises
# the cross-compiled firmware crate. This script closes that gap.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR"

TARGET=xtensa-esp32s3-espidf

echo "=== firmware cross-compile check: target=$TARGET ==="
echo ""

# ── PSRAM sdkconfig preflight (host-only, milliseconds) ─────────────────────────
#
# This script only ever builds the T-Deck sdkconfig: the board-specific steps
# below deliberately do NOT pass a `sdkconfig.<board>.defaults` overlay (it
# would force an ESP-IDF C rebuild for the rest of the script), so a board
# overlay that resolves `# CONFIG_SPIRAM is not set` is invisible here — and a
# warm `firmware/target` dir keeps whatever its sdkconfig already said, so the
# only place the defect ever showed was a clean clone / CI cache miss, at LINK
# time in board_pins.rs (`undefined reference to esp_psram_is_initialized`).
#
# `xtask verify-sdkconfig-psram` resolves every board's base+overlay stack
# statically, from CLEAN semantics (`CONFIG_SPIRAM` defaults to n, and the whole
# SPI RAM menu depends on it), so it fails on the clean interpretation of these
# files even when this machine's target dir is warm. It needs no ESP toolchain.
echo "--- preflight: xtask verify-sdkconfig-psram"
(cd "$SCRIPT_DIR/.." && cargo run --quiet --locked -p xtask --bin xtask -- verify-sdkconfig-psram)
echo "    PASS"
echo ""

# Default (production) — no features active.
echo "--- [1/9] default (production): cargo build --target $TARGET"
cargo build --target "$TARGET"
echo "    PASS"
echo ""

# diagnostics — on-device instrumentation (byte counters, hex dumps, touch/GPS
# debug overlays); compiled out of production, composes with any build role.
echo "--- [2/9] diagnostics: cargo build --target $TARGET --features diagnostics"
cargo build --target "$TARGET" --features diagnostics
echo "    PASS"
echo ""

# hil — fixed HIL keys from local file; requires src/hil_keys.rs to exist.
# If hil_keys.rs is absent, this step is skipped with a warning rather than
# failing the gate (the file is gitignored and only present on a real HIL rig).
if [ -f "src/hil_keys.rs" ]; then
    echo "--- [3/9] hil: cargo build --target $TARGET --features hil"
    cargo build --target "$TARGET" --features hil
    echo "    PASS"
    echo ""
    echo "--- [4/9] hil+diagnostics: cargo build --target $TARGET --features hil,diagnostics"
    cargo build --target "$TARGET" --features hil,diagnostics
    echo "    PASS"
else
    echo "--- [3/9] hil: SKIPPED (src/hil_keys.rs not present — copy from hil_keys.example.rs)"
    echo "--- [4/9] hil+diagnostics: SKIPPED (same reason)"
fi
echo ""

# heltec-probe — the case-closed Heltec V4 hardware-identify build. This step is
# a COMPILE gate only: it proves the feature and its module compile out of the
# normal app/graph, not that the probe's PSRAM reading is meaningful. A
# meaningful R2-vs-R8 reading needs the quad sdkconfig overlay, which is passed
# as an environment variable by scripts/build-heltec-probe.sh (deliberately not
# set here, so this gate stays a no-op for every other configuration's
# sdkconfig and does not force ESP-IDF C rebuilds for the whole script).
#
# `heltec-probe` enables `board-heltec-v4` (firmware/Cargo.toml), so this also
# compiles the required probe/board pair: the probe runs on a Heltec V4 and its
# image carries the heltec-v4 descriptor, so it must not be built against the
# T-Deck board table. main.rs has a compile_error! guard for that state.
echo "--- [5/9] heltec-probe: cargo build --target $TARGET --features heltec-probe"
cargo build --target "$TARGET" --features heltec-probe
echo "    PASS"
echo ""

# board-heltec-v4 — the second production board (Heltec V4 R2 + TFT/touch kit).
# COMPILE gate only: this step deliberately does not set the quad-PSRAM sdkconfig
# overlay (that would force an ESP-IDF C rebuild for the rest of the script and
# change every other configuration's sdkconfig). The runtime PSRAM assertion in
# the firmware, and `scripts/build-heltec-v4.sh`, are what make the overlay a
# required part of an actual device build. The overlay's *resolved* PSRAM
# enablement is gated by the `xtask verify-sdkconfig-psram` preflight at the top
# of this script, precisely because this step cannot see it.
echo "--- [6/9] board-heltec-v4: cargo build --target $TARGET --features board-heltec-v4"
cargo build --target "$TARGET" --features board-heltec-v4
echo "    PASS"
echo ""

# board-heltec-v4 + diagnostics — the touch-calibration instrumentation build.
#
# This combination used to be compiled by NOTHING: the `diagnostics` step above
# is the T-Deck board, the `board-heltec-v4` step is production, and neither the
# two together. The CHSC6x calibration lines (raw->logical transform, running
# raw min/max range, long-press summary — see
# `firmware_core::ui::chsc6x`'s
# `format_touch_event`/`format_calibration_summary`) exist only under
# `all(diagnostics, board-heltec-v4)`, so the only build in which several
# "measured" touch claims can be reproduced was invisible to this gate and to
# CI, and a board-gated diagnostics path could rot between measurements. It is
# now a compile gate like every other permutation.
#
# Same compile-only caveat as [6/9]: no quad-PSRAM sdkconfig overlay here (the
# overlay would force an ESP-IDF C rebuild for the rest of the script). To
# actually flash it, README's "Heltec touch calibration (the `diagnostics`
# build)" subsection carries the exact command, including the overlay and the
# build-mode witness.
echo "--- [7/9] board-heltec-v4+diagnostics: cargo build --target $TARGET --features board-heltec-v4,diagnostics"
cargo build --target "$TARGET" --features board-heltec-v4,diagnostics
echo "    PASS"
if [ -f "src/hil_keys.rs" ]; then
    echo ""
    # board-heltec-v4 + hil — the real-mesh interop build role on the Heltec
    # board target. The HIL rig is a T-Deck today, but the role is board-gated
    # build code, not a rig fact, so it must at least compile here.
    echo "--- [8/9] board-heltec-v4+hil: cargo build --target $TARGET --features board-heltec-v4,hil"
    cargo build --target "$TARGET" --features board-heltec-v4,hil
    echo "    PASS"
else
    echo "    [8/9] board-heltec-v4+hil: SKIPPED (src/hil_keys.rs not present — same reason as [3/9])"
fi
echo ""

# The explicit probe+board pair, spelled out even though the `heltec-probe`
# feature already enables `board-heltec-v4`: this is the combination the CI
# descriptor step builds the probe image from, and keeping an explicit compile
# step here means removing the feature implication cannot silently turn the
# probe back into a T-Deck-table build without this gate noticing.
echo "--- [9/9] heltec-probe+board-heltec-v4: cargo build --target $TARGET --features heltec-probe,board-heltec-v4"
cargo build --target "$TARGET" --features heltec-probe,board-heltec-v4
echo "    PASS"
echo ""
echo "=== firmware cross-compile check: ALL PASS ==="
