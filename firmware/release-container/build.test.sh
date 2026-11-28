#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# firmware/release-container/build.test.sh — host-runnable regression test for
# build.sh's board selection, sdkconfig overlay, descriptor expectation, and
# artifact naming. Runs build.sh --dry-run, which stops before sourcing the
# esp toolchain or touching firmware/, so no ESP-IDF/docker build is needed.
#
# What this does NOT cover (needs the real release container): the cargo build
# itself, esptool elf2image/merge_bin, the descriptor read-back from an actual
# .bin, and the layout_hash comparison. Those are exercised by the release
# workflow / a full docker run; the descriptor read-back can also be checked
# with `xtask verify-app-desc` against any already-built app image.
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
build="${script_dir}/build.sh"

fail() {
  echo "FAIL: $1" >&2
  exit 1
}

plan_field() {
  local plan="$1" field="$2"
  printf '%s\n' "$plan" | sed -n "s/^${field}=//p"
}

bash -n "$build"

# ── T-Deck Plus: default build (no cargo feature, no sdkconfig overlay) ────
plan="$(bash "$build" v9.9.9 0 tdeck-plus --dry-run)"
[[ "$(plan_field "$plan" board)" == "tdeck-plus" ]] || fail "T-Deck plan board"
[[ "$(plan_field "$plan" cargo_feature)" == "" ]] || fail "T-Deck must not select a cargo feature"
[[ "$(plan_field "$plan" sdkconfig_defaults)" == "" ]] || fail "T-Deck must not set a sdkconfig overlay"
[[ "$(plan_field "$plan" expected_slug)" == "tdeck-plus" ]] || fail "T-Deck descriptor slug"
[[ "$(basename "$(plan_field "$plan" merged_bin)")" == "meshcadet-v9.9.9-tdeck-plus-merged.bin" ]] || fail "T-Deck merged artifact name"
[[ "$(basename "$(plan_field "$plan" app_bin)")" == "meshcadet-v9.9.9-tdeck-plus-app.bin" ]] || fail "T-Deck app artifact name"
[[ "$(basename "$(plan_field "$plan" update_meta)")" == "update-meta-tdeck-plus.json" ]] || fail "T-Deck update-meta fragment name"
echo "PASS: tdeck-plus -> default features/base sdkconfig, board-named artifacts"

# ── Heltec V4: board feature + quad-PSRAM overlay + heltec slug ────────────
plan="$(bash "$build" v9.9.9 0 heltec-v4 --dry-run)"
[[ "$(plan_field "$plan" board)" == "heltec-v4" ]] || fail "Heltec plan board"
[[ "$(plan_field "$plan" cargo_feature)" == "board-heltec-v4" ]] || fail "Heltec cargo feature"
[[ "$(plan_field "$plan" sdkconfig_defaults)" == "sdkconfig.heltec-v4.defaults" ]] || fail "Heltec sdkconfig overlay"
[[ "$(plan_field "$plan" expected_slug)" == "heltec-v4" ]] || fail "Heltec descriptor slug"
[[ "$(basename "$(plan_field "$plan" merged_bin)")" == "meshcadet-v9.9.9-heltec-v4-merged.bin" ]] || fail "Heltec merged artifact name"
[[ "$(basename "$(plan_field "$plan" app_bin)")" == "meshcadet-v9.9.9-heltec-v4-app.bin" ]] || fail "Heltec app artifact name"
[[ "$(basename "$(plan_field "$plan" update_meta)")" == "update-meta-heltec-v4.json" ]] || fail "Heltec update-meta fragment name"
echo "PASS: heltec-v4 -> board feature + quad-PSRAM overlay, board-named artifacts"

# ── Refusals: board is required, and only the two released boards exist ─────
if bash "$build" v9.9.9 0 >/dev/null 2>&1; then
  fail "expected build.sh to refuse a missing board"
fi
if bash "$build" v9.9.9 0 esp32-generic >/dev/null 2>&1; then
  fail "expected build.sh to refuse an unknown board"
fi
if bash "$build" v9.9.9 0 heltec-v4 --not-a-flag >/dev/null 2>&1; then
  fail "expected build.sh to refuse an unknown flag"
fi
echo "PASS: missing/unknown board and unknown flag are refused"

echo "build.test.sh: all checks passed"
