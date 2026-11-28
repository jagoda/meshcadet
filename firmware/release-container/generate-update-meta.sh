#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
#
# firmware/release-container/generate-update-meta.sh — computes the
# layout-compatibility gate (docs/adr/0008-nondestructive-update-artifacts.md
# D2) for ONE board, and merges the per-board fragments into the published
# update-meta.json. Split out of build.sh (which invokes this as its own step,
# after producing bootloader.bin/partition-table.bin) so this specific logic —
# comparing THIS build's layout_hash against the committed baseline and
# emitting the update-meta contract that decides whether an app-only flash is
# offered as a non-destructive Upgrade — can be exercised by
# generate-update-meta.test.sh against small synthetic fixtures, without
# needing a full ESP-IDF/docker build.
#
# PER-BOARD APP IMAGES: build.sh runs once per board, so the single-board mode
# writes a FRAGMENT (`update-meta-<board>.json`) carrying the shared layout
# fields plus that board's app_asset/app_offset. --merge then folds the
# fragments into one update-meta.json whose `builds[]` entries pick the app
# asset per board. The layout fields stay top-level (and are asserted
# identical across fragments) because the partition table / bootloader layout
# is shared by every board; duplicating the upgrade_safe gate per board would
# invite the two copies to disagree. The T-Deck's app_asset/app_offset are
# ALSO kept at top level so an ADR-0008-era consumer that predates the
# per-board `builds[]` array still reads the same fields it always did.
#
# Usage:
#   generate-update-meta.sh <version> <board> <bootloader.bin> <partition-table.bin> \
#       <baseline-file> <app-asset-basename> <output-json>
#   generate-update-meta.sh --merge <fragment-dir> <output-json>
set -euo pipefail

usage() {
  cat >&2 <<'USAGE'
usage: generate-update-meta.sh <version> <board> <bootloader.bin> <partition-table.bin> <baseline-file> <app-asset-basename> <output-json>
       generate-update-meta.sh --merge <fragment-dir> <output-json>
USAGE
}

# ── Merge mode: fold per-board fragments into the published update-meta.json ─
if [[ "${1:-}" == "--merge" ]]; then
  if [[ $# -ne 3 ]]; then
    usage
    exit 2
  fi
  FRAGMENT_DIR="$2"
  OUTPUT_JSON="$3"
  if [[ ! -d "$FRAGMENT_DIR" ]]; then
    echo "generate-update-meta.sh: fragment directory not found: $FRAGMENT_DIR" >&2
    exit 1
  fi

  shopt -s nullglob
  FRAGMENTS=("$FRAGMENT_DIR"/update-meta-*.json)
  shopt -u nullglob
  if [[ ${#FRAGMENTS[@]} -eq 0 ]]; then
    echo "generate-update-meta.sh: no update-meta-<board>.json fragments in $FRAGMENT_DIR" >&2
    exit 1
  fi

  python3 - "$OUTPUT_JSON" "${FRAGMENTS[@]}" <<'PY'
import json
import os
import sys

out_path = sys.argv[1]
paths = sys.argv[2:]
fragments = []
for path in paths:
    with open(path, encoding="utf-8") as handle:
        fragment = json.load(handle)
    for key in ("version", "layout_hash", "layout_baseline", "board", "app_asset"):
        if not isinstance(fragment.get(key), str) or not fragment[key]:
            raise SystemExit(
                f"generate-update-meta.sh: {path}: missing/non-string {key!r}"
            )
    if not isinstance(fragment.get("upgrade_safe"), bool):
        raise SystemExit(
            f"generate-update-meta.sh: {path}: upgrade_safe must be a boolean"
        )
    if fragment.get("app_offset") != 65536:
        raise SystemExit(
            f"generate-update-meta.sh: {path}: app_offset must be 65536 "
            f"(the factory partition offset), got {fragment.get('app_offset')!r}"
        )
    expected_name = f"update-meta-{fragment['board']}.json"
    if os.path.basename(path) != expected_name:
        raise SystemExit(
            f"generate-update-meta.sh: {path}: board {fragment['board']!r} "
            f"must live in {expected_name!r}"
        )
    fragments.append(fragment)

boards = [fragment["board"] for fragment in fragments]
if len(set(boards)) != len(boards):
    raise SystemExit(
        f"generate-update-meta.sh: duplicate board fragment(s) in {paths}: {boards}"
    )

shared = {
    key: fragments[0][key]
    for key in ("version", "layout_hash", "layout_baseline", "upgrade_safe")
}
for fragment in fragments[1:]:
    for key, expected in shared.items():
        if fragment[key] != expected:
            raise SystemExit(
                f"generate-update-meta.sh: {fragment['board']} fragment {key}="
                f"{fragment[key]!r} disagrees with {fragments[0]['board']} "
                f"fragment's {expected!r} — every board in a release must share "
                f"the same layout gate"
            )

# Deterministic order: the default/T-Deck build first, then the rest by slug.
fragments.sort(
    key=lambda fragment: (
        0 if fragment["board"] == "tdeck-plus" else 1,
        fragment["board"],
    )
)
default = fragments[0]
merged = {
    "version": shared["version"],
    "layout_hash": shared["layout_hash"],
    "layout_baseline": shared["layout_baseline"],
    "upgrade_safe": shared["upgrade_safe"],
    "app_asset": default["app_asset"],
    "app_offset": default["app_offset"],
    "builds": [
        {
            "board": fragment["board"],
            "app_asset": fragment["app_asset"],
            "app_offset": fragment["app_offset"],
        }
        for fragment in fragments
    ],
}
with open(out_path, "w", encoding="utf-8") as handle:
    json.dump(merged, handle, indent=2)
    handle.write("\n")
print(
    "generate-update-meta.sh: merged "
    + ", ".join(boards)
    + f" -> {out_path} (layout_hash={shared['layout_hash']} "
    f"upgrade_safe={str(shared['upgrade_safe']).lower()})"
)
PY
  exit 0
fi

if [[ $# -ne 7 ]]; then
  usage
  exit 2
fi

VERSION="$1"
BOARD="$2"
BOOTLOADER_BIN="$3"
PARTITION_TABLE_BIN="$4"
BASELINE_FILE="$5"
APP_ASSET="$6"
OUTPUT_JSON="$7"

if [[ ! "$BOARD" =~ ^[a-z0-9-]+$ ]]; then
  echo "generate-update-meta.sh: invalid board slug: $BOARD" >&2
  exit 1
fi

for f in "$BOOTLOADER_BIN" "$PARTITION_TABLE_BIN"; do
  if [[ ! -f "$f" ]]; then
    echo "generate-update-meta.sh: missing input $f" >&2
    exit 1
  fi
done

if [[ ! -f "$BASELINE_FILE" ]]; then
  echo "generate-update-meta.sh: missing layout-hash baseline $BASELINE_FILE — the committed baseline (see docs/adr/0008-nondestructive-update-artifacts.md); a missing baseline is a build defect, not a soft-fail case" >&2
  exit 1
fi

# Baseline file format: '#'-comment and blank lines ignored, exactly one
# remaining hex-hash line expected (firmware/layout-baseline.txt's own
# header comment documents this and how the seeded value was derived).
LAYOUT_BASELINE="$(grep -v '^[[:space:]]*#' "$BASELINE_FILE" | grep -v '^[[:space:]]*$' | tr -d '[:space:]')"
if [[ -z "$LAYOUT_BASELINE" ]]; then
  echo "generate-update-meta.sh: $BASELINE_FILE has no non-comment hash line" >&2
  exit 1
fi

# layout_hash = sha256(bootloader.bin || partition-table.bin) — the RAW file
# bytes concatenated, not a slice of a padded merged image (see ADR-0008 D2
# for why the distinction matters). Shared by every board: the partition table
# and bootloader layout do not vary by board.
LAYOUT_HASH="$(cat "$BOOTLOADER_BIN" "$PARTITION_TABLE_BIN" | sha256sum | cut -d' ' -f1)"
if [[ "$LAYOUT_HASH" == "$LAYOUT_BASELINE" ]]; then
  UPGRADE_SAFE=true
else
  UPGRADE_SAFE=false
fi

cat > "$OUTPUT_JSON" <<EOF
{
  "version": "${VERSION}",
  "board": "${BOARD}",
  "layout_hash": "${LAYOUT_HASH}",
  "layout_baseline": "${LAYOUT_BASELINE}",
  "upgrade_safe": ${UPGRADE_SAFE},
  "app_asset": "${APP_ASSET}",
  "app_offset": 65536
}
EOF
echo "generate-update-meta.sh: wrote ${OUTPUT_JSON} for board ${BOARD} (layout_hash=${LAYOUT_HASH} upgrade_safe=${UPGRADE_SAFE})"
