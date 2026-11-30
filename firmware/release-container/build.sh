#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
#
# Runs INSIDE the pinned release-container (see ./Dockerfile) as its
# ENTRYPOINT. Builds PRODUCTION firmware for ONE board (default features plus
# that board's cargo feature — no diagnostics, no hil), merges bootloader +
# custom partition table + app into one flashable image (the Fresh-install
# artifact), AND keeps the standalone app image plus a compatibility-gate
# metadata fragment as a second, app-only update artifact (see
# docs/adr/0008-nondestructive-update-artifacts.md — this is the CONTRACT the
# site flasher child consumes; ADR-0004 §7 covers the merged/Fresh-install
# artifact this augments). Same script for CI (.github/workflows/release.yml)
# and a third-party local reproduction — see
# docs/release-reproducibility.md.
#
# ONE BOARD PER INVOCATION. The release workflow runs this once per board
# (tdeck-plus and heltec-v4), so each board gets its own cargo feature,
# sdkconfig overlay, image identity check, and board-named artifact pair. The
# partition table / bootloader layout is shared (firmware/partitions.csv), so
# only the app differs between boards; `layout_hash` and `upgrade_safe` are
# therefore identical across a release's per-board update-meta fragments and
# are merged into one update-meta.json by the workflow.
#
# Usage: build.sh <version e.g. v0.1.0> <source-date-epoch> <board> [--dry-run]
#
#   board: tdeck-plus | heltec-v4
#   --dry-run: print the resolved board/feature/overlay/artifact names and
#              exit WITHOUT building (used by build.test.sh / CI self-test).
#
# Expects the repo checked out at the release tag and bind-mounted at /build
# (this container's WORKDIR) — see docs/release-reproducibility.md for the
# exact `docker run` invocation. Outside the container the script falls back to
# the checkout it lives in (and to ~/export-esp.sh), which is enough to run the
# same build a developer already has set up; MESHCADET_BUILD_ROOT,
# MESHCADET_DIST_DIR, MESHCADET_EXPORT_ESP and MESHCADET_GENERATE_UPDATE_META
# override the individual locations.
set -euo pipefail

usage() {
  cat >&2 <<'USAGE'
usage: build.sh <version e.g. v0.1.0> <source-date-epoch> <board> [--dry-run]
  board: tdeck-plus | heltec-v4
USAGE
}

if [[ $# -lt 3 ]]; then
  usage
  exit 2
fi

VERSION="$1"
SOURCE_DATE_EPOCH_ARG="$2"
BOARD="$3"
shift 3

DRY_RUN=0
for arg in "$@"; do
  case "$arg" in
    --dry-run) DRY_RUN=1 ;;
    -h|--help) usage; exit 0 ;;
    *)
      echo "build.sh: unknown argument: $arg" >&2
      usage
      exit 2
      ;;
  esac
done

# ── Board matrix (keep in sync with xtask/src/board_slug.rs::BOARD_BUILDS) ──
#
# Each entry is exactly what that board's build needs:
#   CARGO_FEATURE      — firmware/Cargo.toml feature selecting BoardVariant
#                        (empty for the default T-Deck Plus build)
#   SDKCONFIG_OVERLAY  — second `sdkconfig.defaults` file, or empty for the
#                        default base file only. Later files win.
#   EXPECTED_SLUG      — esp_app_desc.version the built app must carry.
# The descriptor check below uses --expect with this literal; xtask's
# verify-board-slugs preflight separately checks the same mapping against the
# checked-in sdkconfig files, so a drift here fails before an image is shipped.
case "$BOARD" in
  tdeck-plus)
    CARGO_FEATURE=""
    SDKCONFIG_OVERLAY=""
    EXPECTED_SLUG="tdeck-plus"
    ;;
  heltec-v4)
    CARGO_FEATURE="board-heltec-v4"
    SDKCONFIG_OVERLAY="sdkconfig.heltec-v4.defaults"
    EXPECTED_SLUG="heltec-v4"
    ;;
  *)
    echo "build.sh: unknown board: $BOARD" >&2
    usage
    exit 2
    ;;
esac

# Sibling files for the released bytes. The board is part of the filename for
# BOTH boards: a release from here on carries `-tdeck-plus` too, so no asset
# name can be mistaken for a board it wasn't built for. Releases already
# published keep their historical unsuffixed T-Deck names, and the site's
# asset regexes accept both (see site/flash-manifest.js).
APP_BIN_NAME="meshcadet-${VERSION}-${BOARD}-app.bin"
MERGED_BIN_NAME="meshcadet-${VERSION}-${BOARD}-merged.bin"
UPDATE_META_NAME="update-meta-${BOARD}.json"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ -n "${MESHCADET_BUILD_ROOT:-}" ]]; then
  BUILD_ROOT="$MESHCADET_BUILD_ROOT"
elif [[ -d /build/firmware ]]; then
  BUILD_ROOT=/build
else
  BUILD_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
fi
DIST_DIR="${MESHCADET_DIST_DIR:-${BUILD_ROOT}/dist}"

if [[ "$DRY_RUN" -eq 1 ]]; then
  printf 'board=%s\n' "$BOARD"
  printf 'cargo_feature=%s\n' "$CARGO_FEATURE"
  printf 'sdkconfig_defaults=%s\n' "$SDKCONFIG_OVERLAY"
  printf 'expected_slug=%s\n' "$EXPECTED_SLUG"
  printf 'app_bin=%s\n' "${DIST_DIR}/${APP_BIN_NAME}"
  printf 'merged_bin=%s\n' "${DIST_DIR}/${MERGED_BIN_NAME}"
  printf 'update_meta=%s\n' "${DIST_DIR}/${UPDATE_META_NAME}"
  exit 0
fi

# `espup install`'s export snippet (see Dockerfile) — puts rustup's `esp`
# toolchain + its bundled clang on PATH/LIBCLANG_PATH. Must happen before any
# `cargo` invocation against firmware/ (rust-toolchain.toml pins channel "esp").
EXPORT_ESP="${MESHCADET_EXPORT_ESP:-}"
if [[ -z "$EXPORT_ESP" ]]; then
  for candidate in /opt/export-esp.sh "${HOME}/export-esp.sh" /tmp/export-esp.sh; do
    if [[ -f "$candidate" ]]; then
      EXPORT_ESP="$candidate"
      break
    fi
  done
fi
if [[ -z "$EXPORT_ESP" || ! -f "$EXPORT_ESP" ]]; then
  echo "build.sh: could not locate an export-esp.sh (looked at \$MESHCADET_EXPORT_ESP, /opt/export-esp.sh, ~/export-esp.sh, /tmp/export-esp.sh)" >&2
  exit 1
fi
# shellcheck source=/dev/null
source "$EXPORT_ESP"

GENERATE_UPDATE_META="${MESHCADET_GENERATE_UPDATE_META:-/opt/generate-update-meta.sh}"
if [[ ! -x "$GENERATE_UPDATE_META" ]]; then
  GENERATE_UPDATE_META="${BUILD_ROOT}/firmware/release-container/generate-update-meta.sh"
fi
if [[ ! -x "$GENERATE_UPDATE_META" ]]; then
  echo "build.sh: could not locate generate-update-meta.sh (looked at \$MESHCADET_GENERATE_UPDATE_META, /opt/generate-update-meta.sh, ${BUILD_ROOT}/firmware/release-container/generate-update-meta.sh)" >&2
  exit 1
fi

cd "${BUILD_ROOT}/firmware"

# ── Determinism levers (docs/release-reproducibility.md §"How this is made
# reproducible") ──────────────────────────────────────────────────────────
#
# 1. MESHCADET_RELEASE_VERSION: the phase-2 seam (build.rs::emit_build_version)
#    — stamps the exact released version into the boot string instead of
#    `git rev-parse --short HEAD`, so the binary carries no build-machine- or
#    build-time-dependent git state.
# 2. SOURCE_DATE_EPOCH: the released tag's own commit date (passed in by the
#    caller — release.yml derives it via `git log -1 --format=%ct`), the
#    conventional signal several Rust/C toolchain components honor in place
#    of "now" for anything that would otherwise embed a build timestamp.
# 3. RUSTFLAGS --remap-path-prefix: rustc embeds the absolute source path of
#    every compiled file in panic messages / debug info (`file!()`). Every
#    build of this image — CI and a local reproduction alike — mounts the
#    checkout at the SAME container-internal path (/build) and uses the SAME
#    fixed CARGO_HOME (/opt/cargo, baked into the image, see Dockerfile), so
#    remapping both to fixed, build-machine-independent targets makes the
#    embedded paths identical regardless of where the reproducer's checkout
#    or cargo registry actually live on their own disk.
# 4. CONFIG_APP_REPRODUCIBLE_BUILD=y (firmware/sdkconfig.defaults): esp-idf's
#    own C-side equivalent of (2)+(3) — strips the esp_app_desc compile
#    date/time stamp and hides absolute paths in the C components' own debug
#    macros.
# 5. This container: pins libfreetype6-dev + fonts-dejavu-core (see
#    Dockerfile header comment) — the one hazard (1)-(4) cannot reach, since
#    it lives in build.rs's own host-side FreeType rasterization, not in
#    anything rustc or esp-idf's Kconfig controls.
export MESHCADET_RELEASE_VERSION="$VERSION"
export SOURCE_DATE_EPOCH="$SOURCE_DATE_EPOCH_ARG"
export RUSTFLAGS="--remap-path-prefix=/build=. --remap-path-prefix=${CARGO_HOME:-/opt/cargo}=/cargo-home ${RUSTFLAGS:-}"

# ── Per-board build selection ──────────────────────────────────────────────
#
# The board overlay is applied through esp-idf-sys's ESP_IDF_SDKCONFIG_DEFAULTS
# (later files win), exactly as the local board scripts do. The T-Deck Plus is
# the default build: leave the variable unset so its image is built from the
# same base sdkconfig as every release before this one (byte-compatible
# content, only the artifact filename gained the -tdeck-plus suffix). The
# Heltec V4 R2 is a 2 MB QUAD-PSRAM part, so its overlay flips PSRAM mode and
# restates its board slug; the witness variable makes the boot log state which
# PSRAM mode the image was compiled with (firmware/src/main.rs option_env!).
if [[ -n "$SDKCONFIG_OVERLAY" ]]; then
  export ESP_IDF_SDKCONFIG_DEFAULTS="sdkconfig.defaults;${SDKCONFIG_OVERLAY}"
else
  unset ESP_IDF_SDKCONFIG_DEFAULTS
fi
if [[ "$BOARD" == "heltec-v4" ]]; then
  export MESHCADET_HELTEC_V4_PSRAM_MODE=quad
else
  unset MESHCADET_HELTEC_V4_PSRAM_MODE
fi

# ── Per-board image-identity preflight ────────────────────────────────────
#
# `esp_app_desc.version` is a STATIC per-board slug
# (CONFIG_APP_PROJECT_VER_FROM_CONFIG in firmware/sdkconfig.defaults; see
# xtask/src/app_desc.rs). Each board's slug lives in its sdkconfig overlay, and
# overlays INHERIT: an overlay that forgets to restate
# CONFIG_APP_PROJECT_VER keeps the base file's "tdeck-plus" without failing
# anything — exactly how a Heltec board image shipped booting
# `App version: tdeck-plus`. This preflight is the cheap host-only guard over
# the WHOLE board matrix (tdeck-plus, heltec-v4, heltec-probe), so a release
# build cannot be produced while any board's overlay would embed the wrong
# slug. The built app image is checked again below, for the selected board.
(
  cd "$BUILD_ROOT"
  cargo run --locked -p xtask --bin xtask -- verify-board-slugs
)

# ── Per-board PSRAM preflight ─────────────────────────────────────────────
#
# `sdkconfig.defaults` must state CONFIG_SPIRAM=y (not the pre-5.x
# CONFIG_ESP32S3_SPIRAM_SUPPORT spelling, whose only effect is kconfgen's
# deprecated-option rename) or a CLEAN target directory resolves
# `# CONFIG_SPIRAM is not set` and the board-heltec-v4 image fails to link
# (`undefined reference to esp_psram_is_initialized`). A release container is
# nothing but clean builds, so guard the whole board matrix here rather than
# relying on a warm `target/` dir.
(
  cd "$BUILD_ROOT"
  cargo run --locked -p xtask --bin xtask -- verify-sdkconfig-psram
)

echo "=== cargo build --release --locked${CARGO_FEATURE:+ --features ${CARGO_FEATURE}} (target pinned by firmware/.cargo/config.toml) ==="
CARGO_BUILD_ARGS=(build --release --locked)
if [[ -n "$CARGO_FEATURE" ]]; then
  CARGO_BUILD_ARGS+=(--features "$CARGO_FEATURE")
fi
cargo "${CARGO_BUILD_ARGS[@]}"

TARGET_DIR="target/xtensa-esp32s3-espidf/release"
ELF="${TARGET_DIR}/meshcadet-firmware"
BOOTLOADER_BIN="${TARGET_DIR}/bootloader.bin"
PARTITION_TABLE_BIN="${TARGET_DIR}/partition-table.bin"

for f in "$ELF" "$BOOTLOADER_BIN" "$PARTITION_TABLE_BIN"; do
  if [[ ! -f "$f" ]]; then
    echo "build.sh: expected build output $f not found — did cargo build --release succeed?" >&2
    exit 1
  fi
done

# ── Locate esptool (esp-idf-sys/embuild's own ESP-IDF python env) ──────────
#
# esp-idf-sys never links the final app itself (that's Cargo's job — it only
# builds the bootloader/partition-table as their own cmake sub-projects,
# which IS why those two show up as ready-made .bin files above but the app
# doesn't — see esp-idf-sys's build/native/cargo_driver.rs
# copy_binaries_to_target_folder, which copies exactly those two). Turning
# our ELF into a flashable app image is therefore our own job, via the SAME
# esptool ESP-IDF already bootstrapped for the bootloader/partition-table
# build — no separate esptool install/version needed. embuild scopes its
# ESP-IDF tools install under firmware/.embuild for this project (same dir
# ci.yml caches as `firmware/.embuild`); fall back to the global `~/.espressif`
# location (embuild's other, non-project-scoped cache dir, also cached by
# ci.yml) if the project-local one isn't where the venv landed. `find -L`:
# `.embuild` can be a symlink (worktree isolation, shared cache, container
# mount) and find's default -P never descends into one.
IDF_PYTHON="$(find -L .embuild "$HOME/.espressif" -maxdepth 4 -type d -name 'idf*_env' -print -quit 2>/dev/null)/bin/python"
if [[ ! -x "$IDF_PYTHON" ]]; then
  echo "build.sh: could not locate the ESP-IDF python env (esptool) under firmware/.embuild or ~/.espressif" >&2
  echo "  — did the cargo build above actually invoke esp-idf-sys's ESP-IDF bootstrap?" >&2
  exit 1
fi
echo "=== esptool: ${IDF_PYTHON} -m esptool ==="

# ── Flash timing params: read from THIS board's own resolved sdkconfig, not
# hardcoded — the ground truth for what the bootloader/app headers must
# agree on (esp-idf-sys writes the fully-resolved config back out at
# OUT_DIR/sdkconfig (plain KConfig .config format — OUT_DIR/build/config/
# only holds the CMake-generated sdkconfig.cmake/.h/.json siblings, not this
# file); OUT_DIR itself is a per-build content hash, hence the find). There is
# one OUT_DIR per distinct sdkconfig, so after a T-Deck + Heltec run in the
# same target tree BOTH configs are present: select the one carrying THIS
# board's slug instead of whichever find happens to see first. Fail loudly
# rather than guess if a future sdkconfig change picks an option this script
# doesn't recognize.
SDKCONFIG_RESOLVED=""
while IFS= read -r candidate; do
  if grep -qx "CONFIG_APP_PROJECT_VER=\"${EXPECTED_SLUG}\"" "$candidate" \
    || grep -qx "CONFIG_APP_PROJECT_VER=${EXPECTED_SLUG}" "$candidate"; then
    SDKCONFIG_RESOLVED="$candidate"
    break
  fi
done < <(find "${TARGET_DIR}/build" -path '*/out/sdkconfig' -print 2>/dev/null)
if [[ -z "$SDKCONFIG_RESOLVED" ]]; then
  echo "build.sh: could not locate a resolved sdkconfig for board ${BOARD} (CONFIG_APP_PROJECT_VER=\"${EXPECTED_SLUG}\") under ${TARGET_DIR}/build/esp-idf-sys-*/out/" >&2
  exit 1
fi

flash_mode=""
for m in qio qout dio dout; do
  if grep -qx "CONFIG_ESPTOOLPY_FLASHMODE_${m^^}=y" "$SDKCONFIG_RESOLVED"; then
    flash_mode="$m"
    break
  fi
done
[[ -n "$flash_mode" ]] || { echo "build.sh: could not determine CONFIG_ESPTOOLPY_FLASHMODE_* from ${SDKCONFIG_RESOLVED}" >&2; exit 1; }

flash_freq=""
for f in 80m 40m 26m 20m; do
  if grep -qx "CONFIG_ESPTOOLPY_FLASHFREQ_${f^^}=y" "$SDKCONFIG_RESOLVED"; then
    flash_freq="$f"
    break
  fi
done
[[ -n "$flash_freq" ]] || { echo "build.sh: could not determine CONFIG_ESPTOOLPY_FLASHFREQ_* from ${SDKCONFIG_RESOLVED}" >&2; exit 1; }

flash_size=""
for s in 1MB 2MB 4MB 8MB 16MB 32MB; do
  if grep -qx "CONFIG_ESPTOOLPY_FLASHSIZE_${s^^}=y" "$SDKCONFIG_RESOLVED"; then
    flash_size="$s"
    break
  fi
done
[[ -n "$flash_size" ]] || { echo "build.sh: could not determine CONFIG_ESPTOOLPY_FLASHSIZE_* from ${SDKCONFIG_RESOLVED}" >&2; exit 1; }

echo "    board=${BOARD} flash_mode=${flash_mode} flash_freq=${flash_freq} flash_size=${flash_size} (from ${SDKCONFIG_RESOLVED})"

mkdir -p "$DIST_DIR"
# Board-named app-only update artifact (ADR-0008): the bare `factory` app
# image, meant to be flashed ALONE at 0x10000 to upgrade a device without
# touching `nvs`@0x9000 or `mc_hist`@0x610000. Unlike the old behavior, this
# file is a KEPT build output, not a scratch intermediate — do not `rm` it
# after merge_bin below.
APP_BIN="${DIST_DIR}/${APP_BIN_NAME}"
MERGED_BIN="${DIST_DIR}/${MERGED_BIN_NAME}"

"$IDF_PYTHON" -m esptool --chip esp32s3 elf2image \
  --flash_mode "$flash_mode" --flash_freq "$flash_freq" --flash_size "$flash_size" \
  -o "$APP_BIN" "$ELF"

# ── Image identity gate ────────────────────────────────────────────────────
#
# esp_app_desc.version is a STATIC per-board slug (CONFIG_APP_PROJECT_VER_FROM_CONFIG
# in firmware/sdkconfig.defaults), not a git-describe-derived release version.
# Refuse to publish an image whose descriptor does not carry the SELECTED
# board's slug: both supported boards are ESP32-S3 with the same USB VID/PID,
# so this field is the only pre-flash way to tell their images apart. The
# expected slug comes from the board matrix above (the same table
# `verify-board-slugs` checked) instead of a literal per call site, so the two
# cannot drift. Uses the host-native xtask crate from BUILD_ROOT (not
# firmware/, whose .cargo/config.toml would force the Xtensa target onto this
# host binary).
(
  cd "$BUILD_ROOT"
  cargo run --locked -p xtask --bin xtask -- verify-app-desc \
    --bin "$APP_BIN" --expect "$EXPECTED_SLUG"
)

# Offsets are firmware/partitions.csv's fixed, documented layout (see that
# file + firmware/scripts/flash-with-partition-table.sh, which flashes the
# same three components separately for local `cargo run` dev flashing): the
# bootloader at 0x0 (ESP32-S3's bootloader offset — NOT 0x1000, that's
# original ESP32), our custom partition-table.bin (carrying `mc_hist`) at
# 0x8000, and the `factory` app partition at 0x10000. This layout is shared by
# both boards — do not make it board-specific.
"$IDF_PYTHON" -m esptool --chip esp32s3 merge_bin \
  --flash_mode "$flash_mode" --flash_freq "$flash_freq" --flash_size "$flash_size" \
  -o "$MERGED_BIN" \
  0x0     "$BOOTLOADER_BIN" \
  0x8000  "$PARTITION_TABLE_BIN" \
  0x10000 "$APP_BIN"

echo "=== wrote ${MERGED_BIN} (Fresh-install artifact for ${BOARD}) ==="
echo "=== wrote ${APP_BIN} (kept — app-only update artifact, see ADR-0008) ==="

# ── Compatibility-gate metadata (ADR-0008, plan D2 revised by R1) ──────────
#
# An app-only flash at 0x10000 is only safe over a device whose installed
# bootloader + partition table are byte-identical to THIS release's — a
# resized/moved partition means the app would either not fit or misalign
# against the device's actual layout. `layout_hash` is that fingerprint;
# `upgrade_safe` records whether it matches the COMMITTED baseline
# (firmware/layout-baseline.txt — the source of truth, seeded from the
# shipped v0.1.0/v0.2.0 layout; NOT the previous release's own metadata, since
# no release before this one ever emitted a layout_hash to compare against).
# This mission (ADR-0008) owns bumping that baseline whenever it
# intentionally changes firmware/partitions.csv or the bootloader layout.
#
# Each invocation writes a per-board FRAGMENT (update-meta-<board>.json) with
# the shared layout gate plus this board's app_asset/app_offset. The release
# workflow merges the fragments into one update-meta.json with a per-board
# `builds[]` array (and the T-Deck's fields also kept at top level for
# backwards compatibility with ADR-0008's original single-app shape).
#
# Split into its own script (/opt/generate-update-meta.sh, COPYed in by
# ./Dockerfile) rather than inlined here so this specific comparison — the
# one piece of this release pipeline that decides whether an app-only flash
# is offered as a non-destructive Upgrade — has its own test coverage
# (generate-update-meta.test.sh) against synthetic fixtures, independent of
# a full ESP-IDF/docker build.
"$GENERATE_UPDATE_META" "$VERSION" "$BOARD" "$BOOTLOADER_BIN" "$PARTITION_TABLE_BIN" \
  layout-baseline.txt "$APP_BIN_NAME" "${DIST_DIR}/${UPDATE_META_NAME}"
