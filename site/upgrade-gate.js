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
//     guess at. Those releases' app images also predate the static board
//     slug, so `isLegacyUpdateMeta` below is what `runUpgradeFlash` feeds to
//     `verifyBoardSlug`'s `allowPreSlugLegacy` — the Upgrade-path form of the
//     same rule the Fresh path applies to a board-less `manifest.json`.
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
 * Whether `meta` is the LEGACY pre-per-board shape: no `builds[]` key at all
 * (ADR-0008-era — every release before per-board app images).
 *
 * This is the Upgrade path's counterpart of a board-less `manifest.json`: the
 * same releases, and those images predate the static board slug, so their
 * `esp_app_desc_t.version` is ESP-IDF's "1" fallback rather than a board
 * slug. `allowsPreSlugLegacy` below is the full rule `site/flash.js`'s
 * `runUpgradeFlash` feeds to `verifyBoardSlug`'s `allowPreSlugLegacy` — the
 * same compatibility rule, and the same scope, the Fresh path derives from
 * `resolveFreshInstall`'s `legacyBoardLess`.
 *
 * SHAPE ONLY, deliberately: it says nothing about which board is selected.
 * Use `allowsPreSlugLegacy` for the full rule — this predicate is the shape
 * half of it, and the per-board half is BOARDS' `acceptsBoardLessBuild`.
 *
 * A present-but-non-array `builds` value is NOT legacy: that is a malformed
 * current-shape file, which `resolveUpdateMetaApp` refuses.
 */
export function isLegacyUpdateMeta(meta) {
  return (
    meta !== null &&
    typeof meta === "object" &&
    !Object.prototype.hasOwnProperty.call(meta, "builds")
  );
}

/**
 * Whether the Upgrade path may accept a PRE-SLUG app image for this release
 * and board — i.e. whether `runUpgradeFlash` passes
 * `verifyBoardSlug`'s `allowPreSlugLegacy`.
 *
 * True exactly when the meta passes the Upgrade gate at all AND both halves
 * of the compatibility rule hold, and false for every other combination:
 *
 *   - `meta` is the legacy pre-per-board shape (see `isLegacyUpdateMeta`) —
 *     every release that shape covers predates the static board slug, so its
 *     app image's `esp_app_desc_t.version` is ESP-IDF's "1" fallback; and
 *   - `boardSlug`'s BOARDS entry states that it accepts pre-per-board images
 *     (`acceptsBoardLessBuild`, true for the T-Deck Plus alone today — the
 *     same per-board rule the Fresh path applies to a board-less manifest).
 *
 * The board-identity rule is unchanged and unmoved: `verifyBoardSlug` still
 * treats a KNOWN board slug as authoritative, so a `heltec-v4` image behind a
 * legacy meta stays refused, and a board-qualified meta never sets the flag.
 * This predicate only ever authorises "this image predates slugs", never
 * "this image is a different board".
 *
 * `isValidUpdateMeta` is folded in rather than assumed: `runUpgradeFlash`
 * already returns before this point for a meta that fails the gate, so this
 * changes nothing there — it just means a caller that forgets that check still
 * can't relax the descriptor rule on a release Upgrade isn't offered for.
 */
export function allowsPreSlugLegacy(meta, boardSlug) {
  return (
    isValidUpdateMeta(meta) &&
    isLegacyUpdateMeta(meta) &&
    boardBySlug(boardSlug)?.acceptsBoardLessBuild === true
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
