// site/upgrade-gate.js — DOM-free validation for the Upgrade path's
// update-meta.json gate (ADR-0008 D2/D4, ADR-0009 D2). Pulled out of
// flash.js so this one piece of decision logic — whether a given
// update-meta.json both marks a release upgrade_safe AND has the exact
// shape the Upgrade flash flow needs, for the SELECTED board, before it
// writes a single byte — gets plain-node test coverage independent of a
// browser/DOM. Same pattern site/provisioner/validation.js and
// firmware/release-container/generate-update-meta.sh already follow for
// their own safety-critical decision logic.
//
// TWO SHAPES ARE ACCEPTED, ON PURPOSE:
//
//   - Legacy (every release before per-board app images): top-level
//     `app_asset`/`app_offset`, implicitly the T-Deck Plus's app. Only the
//     T-Deck Plus may use this shape; there was never a Heltec app asset to
//     guess at.
//   - Current: top-level layout gate (`upgrade_safe`, `layout_hash`,
//     `layout_baseline`, plus the T-Deck's fields for old consumers) AND a
//     `builds[]` array whose entries carry `{board, app_asset, app_offset}`.
//     The layout fields are shared because the partition table/bootloader
//     layout is identical across boards; only the app asset differs.
//
// A missing board entry, a board/asset mismatch, or a malformed `builds[]`
// fails closed (Upgrade unavailable for that board), never open.

import { BOARDS, boardBySlug } from "./flash-manifest.js";

// The `factory` app partition's fixed flash offset (firmware/partitions.csv,
// 0x10000/65536) — update-meta.json's own app_offset field is expected to
// always equal this (frozen by ADR-0008 D4). A mismatch means either a
// release-pipeline bug or a corrupted/tampered mirror, and app_offset feeds
// directly into a flash write address — refused rather than blindly
// trusted.
export const EXPECTED_APP_OFFSET = 0x10000;

// release.yml's post-per-board app-asset naming convention
// (`meshcadet-vX.Y.Z-<board>-app.bin`). app_asset feeds directly into a
// same-origin fetch URL (`firmware/<tag>/<app_asset>`, flash.js's
// runUpgradeFlash); constraining its shape rules out a malformed/tampered
// value escaping the intended firmware/<tag>/ directory (e.g. via "../").
const APP_ASSET_RE = /^meshcadet-v\d+\.\d+\.\d+(?:-tdeck-plus|-heltec-v4)?-app\.bin$/;

// Historical unsuffixed T-Deck asset (releases published before per-board
// names). Accepted only for the T-Deck Plus, and only in the legacy shape.
const LEGACY_TDECK_APP_ASSET_RE = /^meshcadet-v\d+\.\d+\.\d+-app\.bin$/;

function escapeRegExp(text) {
  return text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/** Whether `asset` is an app-image name for `board` (new name or legacy T-Deck). */
function appAssetMatchesBoard(asset, board) {
  if (typeof asset !== "string") {
    return false;
  }
  if (board.legacyAssetSuffix !== null && LEGACY_TDECK_APP_ASSET_RE.test(asset)) {
    return true;
  }
  const boardAssetRe = new RegExp(
    `^meshcadet-v\\d+\\.\\d+\\.\\d+${escapeRegExp(board.assetSuffix)}-app\\.bin$`
  );
  return boardAssetRe.test(asset);
}

/**
 * Whether `meta` (a parsed update-meta.json, or null if none was mirrored /
 * the fetch failed) marks the release upgrade_safe and has the shape the
 * Upgrade flow requires. This is the SHARED gate: the per-board app asset is
 * resolved by `resolveUpdateMetaApp` below. Any other shape — missing fields,
 * wrong types, an app_offset that doesn't match the frozen factory-partition
 * offset, an app_asset that doesn't match a known board's naming convention —
 * is treated as "Upgrade not available", the same outward behavior as
 * upgrade_safe:false. A malformed metadata file fails closed, never open.
 */
export function isValidUpdateMeta(meta) {
  return (
    meta !== null &&
    typeof meta === "object" &&
    meta.upgrade_safe === true &&
    typeof meta.app_asset === "string" &&
    APP_ASSET_RE.test(meta.app_asset) &&
    meta.app_offset === EXPECTED_APP_OFFSET
  );
}

/**
 * Resolve the app-only `{app_asset, app_offset}` for `boardSlug`, or `null`
 * if this release doesn't publish a valid app image for that board.
 *
 * Current update-meta.json files carry a `builds[]` array; the selected
 * board's entry must exist exactly once and name that board's asset. Legacy
 * files (no `builds` key) resolve only for the T-Deck Plus, whose top-level
 * unsuffixed asset is exactly what those releases published. Any malformed
 * `builds` value, duplicate board entry, board/asset mismatch, or wrong offset
 * is a refusal — app_asset/app_offset feed a flash write directly.
 */
export function resolveUpdateMetaApp(meta, boardSlug) {
  if (!isValidUpdateMeta(meta)) {
    return null;
  }
  const board = boardBySlug(boardSlug);
  if (!board) {
    return null;
  }

  if (Object.prototype.hasOwnProperty.call(meta, "builds")) {
    if (!Array.isArray(meta.builds)) {
      return null;
    }
    const matches = meta.builds.filter(
      (candidate) =>
        candidate !== null &&
        typeof candidate === "object" &&
        candidate.board === board.slug
    );
    if (matches.length !== 1) {
      return null;
    }
    const build = matches[0];
    if (
      !appAssetMatchesBoard(build.app_asset, board) ||
      build.app_offset !== EXPECTED_APP_OFFSET
    ) {
      return null;
    }
    return { app_asset: build.app_asset, app_offset: build.app_offset };
  }

  // Legacy shape: top-level app fields were always the T-Deck Plus's.
  if (board.slug !== "tdeck-plus") {
    return null;
  }
  if (!LEGACY_TDECK_APP_ASSET_RE.test(meta.app_asset)) {
    return null;
  }
  return { app_asset: meta.app_asset, app_offset: meta.app_offset };
}

/** Every known board slug's resolvable app asset, for diagnostics/tests. */
export function updatableBoardSlugs(meta) {
  return BOARDS.filter((board) => resolveUpdateMetaApp(meta, board.slug) !== null).map(
    (board) => board.slug
  );
}
