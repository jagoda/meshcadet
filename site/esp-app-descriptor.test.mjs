// esp-app-descriptor.test.mjs — regression coverage for
// esp-app-descriptor.js, the gate that reads `esp_app_desc_t.version` out of
// a downloaded image and refuses a board-mismatched write before a byte is
// sent. Both supported devices are ESP32-S3 with the same USB VID/PID, so
// this descriptor is the ONLY pre-flash channel that identifies the board —
// see the module's own header and xtask/src/app_desc.rs (the build/release-
// time half of the same guard).
//
// Plain `node`, zero dependencies, matching this site's other *.test.mjs
// files. Run directly:
//
//   node site/esp-app-descriptor.test.mjs

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import {
  APP_DESC_MAGIC,
  APP_IMAGE_DESC_OFFSET,
  MERGED_IMAGE_DESC_OFFSET,
  VERSION_OFFSET,
  VERSION_LEN,
  PROJECT_NAME_OFFSET,
  PROJECT_NAME_LEN,
  readAppDescriptor,
  verifyBoardSlug,
} from "./esp-app-descriptor.js";
import { resolveFreshInstall } from "./flash-manifest.js";
import { verifyAppOnlyImageFits } from "./partition-layout.js";
import {
  allowsPreSlugLegacy,
  isValidUpdateMeta,
  resolveUpdateMetaApp,
} from "./upgrade-gate.js";

let checks = 0;
function ok(actual, label) {
  assert.equal(actual, true, label);
  checks++;
}
function eq(actual, expected, label) {
  assert.deepEqual(actual, expected, label);
  checks++;
}

/** Same synthetic-image shape xtask/src/app_desc.rs's own tests build. */
function syntheticImage(descOffset, version, { projectName = "meshcadet-firmware" } = {}) {
  assert.ok(version.length <= VERSION_LEN, "test fixture version fits the field");
  const image = new Uint8Array(descOffset + 256); // zero-filled, like a real NUL-padded descriptor
  image[descOffset] = APP_DESC_MAGIC & 0xff;
  image[descOffset + 1] = (APP_DESC_MAGIC >>> 8) & 0xff;
  image[descOffset + 2] = (APP_DESC_MAGIC >>> 16) & 0xff;
  image[descOffset + 3] = (APP_DESC_MAGIC >>> 24) & 0xff;
  const versionStart = descOffset + VERSION_OFFSET;
  for (let i = 0; i < version.length; i++) {
    image[versionStart + i] = version.charCodeAt(i);
  }
  const projectStart = descOffset + PROJECT_NAME_OFFSET;
  for (let i = 0; i < projectName.length; i++) {
    image[projectStart + i] = projectName.charCodeAt(i);
  }
  return image;
}

// ── The happy path: a valid board+slug pair passes ────────────────────────

{
  const appImage = syntheticImage(APP_IMAGE_DESC_OFFSET, "tdeck-plus");
  const result = verifyBoardSlug(appImage, "tdeck-plus", [APP_IMAGE_DESC_OFFSET]);
  ok(result.ok, "accepts a standalone app image carrying the selected board's slug");
  eq(result.offset, APP_IMAGE_DESC_OFFSET, "reports the descriptor offset it matched");
  eq(result.version, "tdeck-plus", "reports the slug it read");
  eq(result.projectName, "meshcadet-firmware", "reports the informational project name");
}

{
  // A merged image has the app at 0x10000, so its descriptor is at 0x10020 —
  // and offset 0x20 holds the bootloader's bytes, NOT a descriptor. This is
  // exactly the case `esptool image_info` cannot see (it inspects offset 0
  // only), which is why the flasher slices the image itself.
  const mergedImage = syntheticImage(MERGED_IMAGE_DESC_OFFSET, "heltec-v4");
  const result = verifyBoardSlug(mergedImage, "heltec-v4", [
    MERGED_IMAGE_DESC_OFFSET,
    APP_IMAGE_DESC_OFFSET,
  ]);
  ok(result.ok, "accepts a merged image whose descriptor is at the app-partition offset");
  eq(result.offset, MERGED_IMAGE_DESC_OFFSET, "matched the merged-image descriptor, not the bootloader bytes");
}

{
  // No explicit offsets: the default search must still find the merged-image
  // descriptor (app-image offset first, then merged), same order xtask uses.
  const mergedImage = syntheticImage(MERGED_IMAGE_DESC_OFFSET, "tdeck-plus");
  const result = verifyBoardSlug(mergedImage, "tdeck-plus");
  ok(result.ok, "default offset search finds a merged image's descriptor");
  eq(result.offset, MERGED_IMAGE_DESC_OFFSET, "default search settles on the merged-image offset");
}

{
  // Full-width, non-NUL-terminated version field (the Rust side's own edge
  // case): must parse as the whole 32 bytes, not as empty.
  const version = "x".repeat(VERSION_LEN);
  const result = verifyBoardSlug(syntheticImage(APP_IMAGE_DESC_OFFSET, version), version, [
    APP_IMAGE_DESC_OFFSET,
  ]);
  ok(result.ok, "accepts a 32-byte version field with no NUL terminator");
  eq(result.version, version, "reads the full-width version field");
}

// ── Refusal 1: a mismatched slug ──────────────────────────────────────────

{
  const tdeckImage = syntheticImage(APP_IMAGE_DESC_OFFSET, "tdeck-plus");
  const result = verifyBoardSlug(tdeckImage, "heltec-v4", [APP_IMAGE_DESC_OFFSET]);
  eq(result.ok, false, "refuses a T-Deck image when the Heltec V4 is selected");
  ok(
    result.message.includes('"tdeck-plus"') && result.message.includes('"heltec-v4"'),
    "mismatch message names both the image's slug and the selected slug"
  );
  ok(
    result.message.includes("refusing to write a wrong-board image"),
    "mismatch message says it is refusing to write"
  );
}

{
  // The same bytes selected as the other board to make sure this is not
  // one-directional (a Heltec image on a T-Deck selection is just as wrong).
  const heltecImage = syntheticImage(APP_IMAGE_DESC_OFFSET, "heltec-v4");
  const result = verifyBoardSlug(heltecImage, "tdeck-plus", [APP_IMAGE_DESC_OFFSET]);
  eq(result.ok, false, "refuses a Heltec image when the T-Deck Plus is selected");
}

// ── Refusal 2: a missing descriptor (no magic) ────────────────────────────

{
  const notAnImage = new Uint8Array(MERGED_IMAGE_DESC_OFFSET + 256); // all zeros
  const result = verifyBoardSlug(notAnImage, "tdeck-plus", [
    MERGED_IMAGE_DESC_OFFSET,
    APP_IMAGE_DESC_OFFSET,
  ]);
  eq(result.ok, false, "refuses an image with no esp_app_desc_t magic");
  ok(result.message.includes("No ESP app descriptor"), "missing-descriptor message names the descriptor");
  ok(
    result.message.includes("0x10020") && result.message.includes("0x20"),
    "missing-descriptor message lists every offset it looked at"
  );
  ok(result.message.includes("Refusing to write"), "missing-descriptor message says it is refusing to write");
}

{
  const empty = new Uint8Array(0);
  const result = verifyBoardSlug(empty, "tdeck-plus");
  eq(result.ok, false, "refuses an empty download (nothing to identify)");
}

{
  // Magic present, version field truncated — still a refusal, not "empty
  // version" or a partial read.
  const image = syntheticImage(APP_IMAGE_DESC_OFFSET, "tdeck-plus");
  const truncated = image.slice(0, APP_IMAGE_DESC_OFFSET + VERSION_OFFSET + 8);
  const result = verifyBoardSlug(truncated, "tdeck-plus", [APP_IMAGE_DESC_OFFSET]);
  eq(result.ok, false, "refuses a truncated descriptor");
  ok(result.message.includes("truncated"), "truncated-descriptor message says so");
}

{
  // readAppDescriptor is the same read without the board comparison — a
  // missing descriptor must be a refusal here too (flash.js relies on it).
  const result = readAppDescriptor(new Uint8Array(0x10));
  eq(result.ok, false, "readAppDescriptor fails closed on a too-short image");
}

// ── Legacy pre-slug images: accepted only for a board-less T-Deck release ─
//
// The real v0.1.0 manifest (a published, immutable release): one ESP32-S3
// build, no `board` field, one unsuffixed merged part. Its image carries
// ESP-IDF's "1" version fallback because the static board slug landed after
// v0.8.0 was published. This block is the exact end-to-end decision flash.js
// makes for that release: manifest → parts → descriptor gate → proceeds.
const LEGACY_V010_MANIFEST = {
  name: "MeshCadet",
  version: "v0.1.0",
  builds: [
    {
      chipFamily: "ESP32-S3",
      parts: [{ path: "meshcadet-v0.1.0-merged.bin", offset: 0 }],
    },
  ],
};
const LEGACY_DESC_OFFSETS = [MERGED_IMAGE_DESC_OFFSET, APP_IMAGE_DESC_OFFSET];
const LEGACY_TDECK = resolveFreshInstall(LEGACY_V010_MANIFEST, "ESP32-S3", "tdeck-plus");

{
  ok(LEGACY_TDECK.ok, "the real v0.1.0 board-less manifest resolves for the T-Deck Plus");
  eq(
    LEGACY_TDECK.parts,
    [{ path: "meshcadet-v0.1.0-merged.bin", offset: 0 }],
    "v0.1.0 resolves to its merged image at offset 0"
  );
  eq(LEGACY_TDECK.legacyBoardLess, true, "v0.1.0 is reported as the board-less legacy shape");

  const mergedImage = syntheticImage(MERGED_IMAGE_DESC_OFFSET, "1", {
    projectName: "libespidf",
  });
  const descriptor = verifyBoardSlug(mergedImage, "tdeck-plus", LEGACY_DESC_OFFSETS, {
    allowPreSlugLegacy: LEGACY_TDECK.legacyBoardLess,
  });
  ok(descriptor.ok, "the real v0.1.0 pre-slug descriptor is accepted for the T-Deck Plus");
  eq(descriptor.preSlugLegacy, true, "the legacy descriptor path is reported, not passed off as a slug match");
  eq(descriptor.version, "1", "reads the real published image's version value");
  eq(descriptor.offset, MERGED_IMAGE_DESC_OFFSET, "read the merged image's descriptor offset");
}

{
  // A known board slug stays authoritative even on the legacy path: the
  // Heltec V4 did not exist when board-less manifests were published, so a
  // Heltec image behind one is a tampered/corrupted release, not a legacy one.
  const result = verifyBoardSlug(
    syntheticImage(MERGED_IMAGE_DESC_OFFSET, "heltec-v4"),
    "tdeck-plus",
    LEGACY_DESC_OFFSETS,
    { allowPreSlugLegacy: LEGACY_TDECK.legacyBoardLess }
  );
  eq(result.ok, false, "refuses a Heltec-slugged image even with the legacy descriptor rule enabled");
  ok(
    result.message.includes('"heltec-v4"') && result.message.includes('"tdeck-plus"'),
    "legacy slug refusal names both the image's slug and the selected slug"
  );
  ok(
    result.message.includes("refusing to write a wrong-board image"),
    "legacy slug refusal says it is refusing to write"
  );
}

{
  // Only a board-less manifest may use the exception; the real v0.1.0
  // manifest is still refused for the Heltec before any descriptor is read.
  const resolved = resolveFreshInstall(LEGACY_V010_MANIFEST, "ESP32-S3", "heltec-v4");
  eq(resolved.ok, false, "refuses the board-less v0.1.0 manifest for the Heltec V4");
  ok(resolved.message.includes('no "board" field'), "Heltec legacy refusal names the missing board field");
  ok(
    resolved.message.includes("T-Deck Plus"),
    "Heltec legacy refusal points at the only board the release has"
  );
}

{
  // A board-qualified manifest keeps the exact-slug rule: a pre-slug value is
  // not accepted just because it is not a board slug.
  const result = verifyBoardSlug(
    syntheticImage(MERGED_IMAGE_DESC_OFFSET, "1"),
    "tdeck-plus",
    LEGACY_DESC_OFFSETS
  );
  eq(result.ok, false, "refuses a pre-slug descriptor for a board-qualified manifest");
  ok(result.message.includes("not a board slug"), "pre-slug refusal explains the value is not a slug");
  ok(
    result.message.includes("accepted only for the T-Deck Plus"),
    "pre-slug refusal states the only shape that accepts it"
  );
}

{
  // The exception is T-Deck-only even if a caller passes it for Heltec.
  const result = verifyBoardSlug(
    syntheticImage(MERGED_IMAGE_DESC_OFFSET, "1"),
    "heltec-v4",
    LEGACY_DESC_OFFSETS,
    { allowPreSlugLegacy: true }
  );
  eq(result.ok, false, "refuses a pre-slug descriptor for the Heltec V4 even with the legacy flag set");
}

{
  // Missing/unreadable descriptors are still refusals on the legacy path.
  const result = verifyBoardSlug(
    new Uint8Array(MERGED_IMAGE_DESC_OFFSET + 256),
    "tdeck-plus",
    LEGACY_DESC_OFFSETS,
    { allowPreSlugLegacy: LEGACY_TDECK.legacyBoardLess }
  );
  eq(result.ok, false, "refuses a missing descriptor on the legacy path");
  ok(result.message.includes("No ESP app descriptor"), "legacy missing-descriptor message names the descriptor");
  ok(
    result.message.includes("Refusing to write"),
    "legacy missing-descriptor message says it is refusing to write"
  );
}

// ── The Upgrade path's legacy release: pre-slug images must still install ─
//
// The Upgrade-path counterpart of the Fresh-path v0.1.0 block above, found by
// running these modules against the REAL published v0.9.0 artifacts (the
// newest release still on the pre-per-board shape). It used to be a dead end:
//
//   - v0.9.0's update-meta.json is the legacy shape (no `builds[]`), so
//     isValidUpdateMeta() and resolveUpdateMetaApp() both accept it for the
//     T-Deck Plus and flash.js offers Upgrade — which is what ADR-0009 D2
//     promises for that shape.
//   - Its published -app.bin carries the pre-slug `version` "1" (the static
//     board slug landed after that release), exactly like its merged image.
//   - runUpgradeFlash used to call verifyBoardSlug with no options, so that
//     image was refused AFTER the download, by a message saying a pre-slug
//     image is "accepted only for the T-Deck Plus from a board-less
//     pre-per-board release" — the very shape it was refusing.
//
// The fix routes the Upgrade path through the same per-board compatibility
// rule the Fresh path uses (`allowsPreSlugLegacy` in upgrade-gate.js, from
// the legacy meta shape + BOARDS' `acceptsBoardLessBuild`). Everything below
// asserts the user-visible outcome — which asset, which flash offset, which
// board — not just that a predicate returns true, and pins the distinctions
// that must survive: a KNOWN board slug still wins over the legacy rule, a
// board-qualified meta never gets the exception at all, and the Heltec V4 is
// refused on every legacy path.

const REAL_V090_MANIFEST = {
  name: "MeshCadet",
  version: "v0.9.0",
  builds: [
    {
      chipFamily: "ESP32-S3",
      parts: [{ path: "meshcadet-v0.9.0-merged.bin", offset: 0 }],
    },
  ],
};

const REAL_V090_UPDATE_META = {
  version: "v0.9.0",
  layout_hash: "011e0de9f9a66590aeaaf6a4bf0653306f0c81933f343ad5f7557387c203c0b2",
  layout_baseline: "011e0de9f9a66590aeaaf6a4bf0653306f0c81933f343ad5f7557387c203c0b2",
  upgrade_safe: true,
  app_asset: "meshcadet-v0.9.0-app.bin",
  app_offset: 65536,
};

/** The real v0.10.0 update-meta.json shape: shared layout gate + builds[]. */
const REAL_V010_UPDATE_META = {
  version: "v0.10.0",
  layout_hash: "011e0de9f9a66590aeaaf6a4bf0653306f0c81933f343ad5f7557387c203c0b2",
  layout_baseline: "011e0de9f9a66590aeaaf6a4bf0653306f0c81933f343ad5f7557387c203c0b2",
  upgrade_safe: true,
  app_asset: "meshcadet-v0.10.0-tdeck-plus-app.bin",
  app_offset: 65536,
  builds: [
    { board: "tdeck-plus", app_asset: "meshcadet-v0.10.0-tdeck-plus-app.bin", app_offset: 65536 },
    { board: "heltec-v4", app_asset: "meshcadet-v0.10.0-heltec-v4-app.bin", app_offset: 65536 },
  ],
};

/** Each published app asset's real `esp_app_desc.version`, read off the bytes. */
const PUBLISHED_APP_VERSIONS = {
  "meshcadet-v0.9.0-app.bin": "1",
  "meshcadet-v0.10.0-tdeck-plus-app.bin": "tdeck-plus",
  "meshcadet-v0.10.0-heltec-v4-app.bin": "heltec-v4",
};

/**
 * The Upgrade path's decision sequence, in runUpgradeFlash's order, returning
 * what the user would actually get: the asset and flash offset that would be
 * written, for which board, or the stage that refused. `versionOverrides`
 * swaps one asset's descriptor slug (to model a tampered/corrupt release).
 * The wiring itself (which predicate feeds `allowPreSlugLegacy`) is pinned by
 * the flash.js source guard at the end of this block.
 */
function upgradeOutcome(meta, board, versionOverrides = {}) {
  if (!isValidUpdateMeta(meta)) {
    return { ok: false, stage: "offer" }; // radio disabled — Fresh install only
  }
  const app = resolveUpdateMetaApp(meta, board);
  if (app === null) {
    return { ok: false, stage: "offer" }; // "no app-only image for this board"
  }
  const version = versionOverrides[app.app_asset] ?? PUBLISHED_APP_VERSIONS[app.app_asset];
  const bytes = syntheticImage(APP_IMAGE_DESC_OFFSET, version, { projectName: "libespidf" });
  const descriptor = verifyBoardSlug(bytes, board, [APP_IMAGE_DESC_OFFSET], {
    allowPreSlugLegacy: allowsPreSlugLegacy(meta, board),
  });
  if (!descriptor.ok) {
    return { ok: false, stage: "descriptor", message: descriptor.message, app };
  }
  const fit = verifyAppOnlyImageFits(bytes);
  if (!fit.ok) {
    return { ok: false, stage: "fit", message: fit.message, app };
  }
  return {
    ok: true,
    board,
    app_asset: app.app_asset,
    app_offset: app.app_offset,
    version: descriptor.version,
    preSlugLegacy: descriptor.preSlugLegacy === true,
    appSize: fit.appSize,
    partitionSize: fit.partitionSize,
  };
}

{
  // The regression: legacy meta + T-Deck Plus + the real pre-slug image.
  const outcome = upgradeOutcome(REAL_V090_UPDATE_META, "tdeck-plus");
  eq(outcome.ok, true, "GAP FIXED: the real v0.9.0 app image installs via Upgrade for the T-Deck Plus");
  eq(outcome.board, "tdeck-plus", "…for the board the user selected");
  eq(outcome.app_asset, "meshcadet-v0.9.0-app.bin", "…from that release's published app asset");
  eq(outcome.app_offset, 65536, "…written at the factory partition's offset");
  eq(outcome.version, "1", "…reading the real image's published pre-slug version");
  eq(outcome.preSlugLegacy, true, "…and reporting it as the pre-slug legacy path, not a slug match");
  eq(outcome.appSize, APP_IMAGE_DESC_OFFSET + 256, "…having also passed the app-size-vs-factory-partition gate");
  eq(outcome.partitionSize, 0x600000, "…against the real 6 MiB factory partition");
}

{
  // The legacy rule authorises "predates slugs", never "different board": a
  // Heltec-slugged image behind a legacy meta is a tampered/broken release
  // (the Heltec did not exist then), and must stay refused.
  const outcome = upgradeOutcome(REAL_V090_UPDATE_META, "tdeck-plus", {
    "meshcadet-v0.9.0-app.bin": "heltec-v4",
  });
  eq(outcome.ok, false, "refuses a Heltec-slugged image behind a legacy meta");
  eq(outcome.stage, "descriptor", "…at the descriptor gate, not by guessing later");
  ok(
    outcome.message.includes('"heltec-v4"') && outcome.message.includes('"tdeck-plus"'),
    "…naming the image's slug and the selected board"
  );
  ok(
    outcome.message.includes("refusing to write a wrong-board image"),
    "…as a wrong-board refusal, not a pre-slug one"
  );
}

{
  // The Heltec V4 has no pre-per-board image at all, so a legacy meta is
  // refused before any descriptor is read — no download, no device I/O.
  eq(
    upgradeOutcome(REAL_V090_UPDATE_META, "heltec-v4"),
    { ok: false, stage: "offer" },
    "refuses the legacy v0.9.0 meta for the Heltec V4 (Upgrade not offered)"
  );
  eq(
    resolveUpdateMetaApp(REAL_V090_UPDATE_META, "heltec-v4"),
    null,
    "…because that release publishes no app-only image for it"
  );
}

{
  // The current per-board shape: an exact slug match installs, both boards.
  const tdeck = upgradeOutcome(REAL_V010_UPDATE_META, "tdeck-plus");
  eq(tdeck.ok, true, "the real v0.10.0 meta resolves an Upgrade for the T-Deck Plus");
  eq(tdeck.app_asset, "meshcadet-v0.10.0-tdeck-plus-app.bin", "…its own board's app asset");
  eq(tdeck.app_offset, 65536, "…at 0x10000");
  eq(tdeck.version, "tdeck-plus", "…matching its descriptor slug");
  eq(tdeck.preSlugLegacy, false, "…as a real slug match, not the legacy exception");

  const heltec = upgradeOutcome(REAL_V010_UPDATE_META, "heltec-v4");
  eq(heltec.ok, true, "the real v0.10.0 meta resolves an Upgrade for the Heltec V4");
  eq(heltec.app_asset, "meshcadet-v0.10.0-heltec-v4-app.bin", "…its own board's app asset, not the T-Deck's");
  eq(heltec.app_offset, 65536, "…at 0x10000");
  eq(heltec.version, "heltec-v4", "…matching its descriptor slug");
  eq(heltec.preSlugLegacy, false, "…as a real slug match");
}

{
  // A board-qualified meta must NOT get the exception: same release, same
  // selected board, but a pre-slug image means a broken/tampered mirror, not
  // a pre-per-board release.
  const outcome = upgradeOutcome(REAL_V010_UPDATE_META, "tdeck-plus", {
    "meshcadet-v0.10.0-tdeck-plus-app.bin": "1",
  });
  eq(outcome.ok, false, "refuses a pre-slug image behind a board-qualified meta");
  eq(outcome.stage, "descriptor", "…at the descriptor gate");
  ok(outcome.message.includes("not a board slug"), "…via the pre-slug refusal");
}

{
  // Same for a known mismatched slug on the current shape.
  const outcome = upgradeOutcome(REAL_V010_UPDATE_META, "tdeck-plus", {
    "meshcadet-v0.10.0-tdeck-plus-app.bin": "heltec-v4",
  });
  eq(outcome.ok, false, "refuses a Heltec-slugged image behind a board-qualified T-Deck meta");
  eq(outcome.stage, "descriptor", "…at the descriptor gate");
  ok(outcome.message.includes("refusing to write a wrong-board image"), "…as a wrong-board refusal");
}

{
  // The Fresh path is untouched by the Upgrade-path fix: the legacy v0.9.0
  // manifest still resolves its merged image at offset 0 for the T-Deck Plus
  // (with the pre-slug exception derived from the MANIFEST, `legacyBoardLess`)
  // and is still refused for the Heltec V4.
  const fresh = resolveFreshInstall(REAL_V090_MANIFEST, "ESP32-S3", "tdeck-plus");
  eq(fresh.ok, true, "the real v0.9.0 manifest still resolves for the T-Deck Plus");
  eq(fresh.parts, [{ path: "meshcadet-v0.9.0-merged.bin", offset: 0 }], "…to its merged image at 0");
  eq(fresh.legacyBoardLess, true, "…as the board-less legacy shape");
  const mergedImage = syntheticImage(MERGED_IMAGE_DESC_OFFSET, "1", { projectName: "libespidf" });
  const descriptor = verifyBoardSlug(mergedImage, "tdeck-plus", LEGACY_DESC_OFFSETS, {
    allowPreSlugLegacy: fresh.legacyBoardLess,
  });
  ok(descriptor.ok, "…whose pre-slug descriptor is still accepted");
  eq(descriptor.preSlugLegacy, true, "…through the legacy path");
  eq(
    resolveFreshInstall(REAL_V090_MANIFEST, "ESP32-S3", "heltec-v4").ok,
    false,
    "…and the real v0.9.0 manifest is still refused for the Heltec V4"
  );
  // The Upgrade-side rule must not leak into the Fresh path: a board-qualified
  // manifest never gets the exception, however the update-meta looks.
  eq(
    allowsPreSlugLegacy(REAL_V010_UPDATE_META, "tdeck-plus"),
    false,
    "the current meta never licenses a pre-slug image, so the Fresh path's rule is unchanged"
  );
}

{
  // The call site, pinned: flash.js must keep feeding the shared rule (not a
  // hand-rolled copy, and not `true`) into the descriptor gate on the Upgrade
  // path. Reading its source is the same guard pattern as this suite's
  // flash.html radio check and csp.test.mjs.
  const source = readFileSync(new URL("./flash.js", import.meta.url), "utf-8");
  const upgradeBody = source.slice(source.indexOf("async function runUpgradeFlash()"));
  const call = upgradeBody.match(/verifyBoardSlug\(([\s\S]*?)\);/);
  assert.ok(call, "runUpgradeFlash still calls verifyBoardSlug");
  ok(
    call[1].includes("appBytes, board, [APP_IMAGE_DESC_OFFSET]"),
    "…on the downloaded app bytes, for the selected board, at the app-image descriptor offset"
  );
  eq(
    call[0].match(/allowPreSlugLegacy: ([^\n]+?),\s*\}\);/)?.[1]?.trim(),
    "allowsPreSlugLegacy(currentUpdateMeta, board)",
    "…deriving allowPreSlugLegacy from the shared per-board legacy rule"
  );
  ok(
    !/allowPreSlugLegacy:\s*true/.test(upgradeBody),
    "…and never hard-coding the exception on"
  );
}

// ── Drift guard: the constants mirror xtask/src/app_desc.rs ───────────────

function rustConst(source, name) {
  const match = source.match(new RegExp(`pub const ${name}: [A-Za-z0-9]+ = ([^;]+);`));
  assert.ok(match, `xtask/src/app_desc.rs still declares ${name}`);
  const literal = match[1].trim().replace(/_/g, "");
  return /^0x/i.test(literal) ? Number.parseInt(literal.slice(2), 16) : Number.parseInt(literal, 10);
}

{
  const rust = readFileSync(new URL("../xtask/src/app_desc.rs", import.meta.url), "utf-8");
  eq(APP_DESC_MAGIC, rustConst(rust, "APP_DESC_MAGIC"), "APP_DESC_MAGIC matches xtask/src/app_desc.rs");
  eq(
    APP_IMAGE_DESC_OFFSET,
    rustConst(rust, "APP_IMAGE_DESC_OFFSET"),
    "APP_IMAGE_DESC_OFFSET matches xtask/src/app_desc.rs"
  );
  eq(
    MERGED_IMAGE_DESC_OFFSET,
    rustConst(rust, "MERGED_IMAGE_DESC_OFFSET"),
    "MERGED_IMAGE_DESC_OFFSET matches xtask/src/app_desc.rs"
  );
  eq(VERSION_OFFSET, rustConst(rust, "VERSION_OFFSET"), "VERSION_OFFSET matches xtask/src/app_desc.rs");
  eq(VERSION_LEN, rustConst(rust, "VERSION_LEN"), "VERSION_LEN matches xtask/src/app_desc.rs");
  eq(
    PROJECT_NAME_OFFSET,
    rustConst(rust, "PROJECT_NAME_OFFSET"),
    "PROJECT_NAME_OFFSET matches xtask/src/app_desc.rs"
  );
  eq(
    PROJECT_NAME_LEN,
    rustConst(rust, "PROJECT_NAME_LEN"),
    "PROJECT_NAME_LEN matches xtask/src/app_desc.rs"
  );
}

console.log(`esp-app-descriptor.test: OK — ${checks} check(s) passed.`);
