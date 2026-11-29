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
import { isValidUpdateMeta, resolveUpdateMetaApp } from "./upgrade-gate.js";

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

// ── The Upgrade path's legacy release: offered, then always refused ──────
//
// Found by running this module and site/upgrade-gate.js against the REAL
// published v0.9.0 artifacts (downloaded from the live Pages mirror) — the
// newest release whose images are still the pre-per-board shape. This is the Upgrade-path
// counterpart of the Fresh-path v0.1.0 block above, and it is the one place
// where the real data reaches a branch nothing else covers:
//
//   - v0.9.0's update-meta.json is the legacy shape (no `builds[]`):
//     isValidUpdateMeta() accepts it and resolveUpdateMetaApp() resolves its
//     unsuffixed app asset for the T-Deck Plus, so flash.js ENABLES the
//     Upgrade radio and the "Connect & Upgrade" button for this version
//     (site/flash.js's updateUpgradeConnectEnabled / applyUpdateMeta) — which
//     is what ADR-0009 D2 asks for.
//   - v0.9.0's published app image carries ESP-IDF's pre-slug `version` "1"
//     (ADR-0004's per-board amendment landed after it), exactly like its
//     merged image.
//   - runUpgradeFlash then calls
//     verifyBoardSlug(appBytes, board, [APP_IMAGE_DESC_OFFSET]) with NO
//     options, so `allowPreSlugLegacy` is never set on this path and the
//     pre-slug value is always refused — after the download, after the
//     device is selected, with a message that says a pre-slug image "is
//     accepted only for the T-Deck Plus from a board-less pre-per-board
//     release", which is precisely the release it is refusing.
//
// Net: "Upgrade to v0.9.0 (or any pre-per-board release) with the T-Deck
// Plus" is presented as available and cannot succeed. Fixing it is a
// flash.js change (pass the legacy flag when the selected version's
// update-meta.json is the legacy shape), so it is deliberately NOT applied
// here — these checks pin today's behaviour (including the exact argument
// list at the call site) so the dead end cannot shift silently.
const REAL_V090_UPDATE_META = {
  version: "v0.9.0",
  layout_hash: "011e0de9f9a66590aeaaf6a4bf0653306f0c81933f343ad5f7557387c203c0b2",
  layout_baseline: "011e0de9f9a66590aeaaf6a4bf0653306f0c81933f343ad5f7557387c203c0b2",
  upgrade_safe: true,
  app_asset: "meshcadet-v0.9.0-app.bin",
  app_offset: 65536,
};

{
  ok(isValidUpdateMeta(REAL_V090_UPDATE_META), "the real v0.9.0 update-meta.json passes the Upgrade gate");
  eq(
    resolveUpdateMetaApp(REAL_V090_UPDATE_META, "tdeck-plus"),
    { app_asset: "meshcadet-v0.9.0-app.bin", app_offset: 65536 },
    "the real v0.9.0 release resolves an Upgrade asset for the T-Deck Plus (so flash.js enables Upgrade)"
  );
  eq(
    resolveUpdateMetaApp(REAL_V090_UPDATE_META, "heltec-v4"),
    null,
    "the real v0.9.0 release resolves no Upgrade asset for the Heltec V4"
  );

  // The real v0.9.0 -app.bin's esp_app_desc_t: magic 0xabcd5432, version "1",
  // project_name "libespidf" — read out of the published 4.67 MB asset.
  const legacyAppImage = syntheticImage(APP_IMAGE_DESC_OFFSET, "1", {
    projectName: "libespidf",
  });

  // KNOWN GAP: this is the exact call site (`runUpgradeFlash`, no options) and
  // its current outcome.
  const asShipped = verifyBoardSlug(legacyAppImage, "tdeck-plus", [APP_IMAGE_DESC_OFFSET]);
  eq(
    asShipped.ok,
    false,
    "GAP PIN: runUpgradeFlash's optionless call refuses the real v0.9.0 app image it just offered"
  );
  ok(
    asShipped.message.includes("not a board slug"),
    "the refusal is the pre-slug branch, not a board mismatch — the image IS the right board's"
  );

  // The module already supports the one-argument fix the Upgrade path omits:
  // with the flag set (what the Fresh path does for this same release), the
  // identical bytes are accepted as the legacy T-Deck Plus image.
  const withLegacyFlag = verifyBoardSlug(legacyAppImage, "tdeck-plus", [APP_IMAGE_DESC_OFFSET], {
    allowPreSlugLegacy: true,
  });
  ok(withLegacyFlag.ok, "the same bytes pass once allowPreSlugLegacy is set (the fix's one flag)");
  eq(withLegacyFlag.preSlugLegacy, true, "and are reported as the legacy pre-slug path, not a slug match");
  eq(withLegacyFlag.version, "1", "reading the real v0.9.0 app image's published version value");
}

{
  // KNOWN GAP PIN — the call site, not just the module. Reading flash.js's
  // own source (same source-guard pattern as this suite's flash.html radio
  // check and csp.test.mjs) is what makes this fail the moment someone fixes
  // the wiring, instead of the module-level facts above silently staying
  // true. Remove this block and the `asShipped` assertions above when the
  // Upgrade path starts passing the legacy flag.
  const source = readFileSync(new URL("./flash.js", import.meta.url), "utf-8");
  const upgradeBody = source.slice(source.indexOf("async function runUpgradeFlash()"));
  const call = upgradeBody.match(/verifyBoardSlug\(([^)]*)\)/);
  assert.ok(call, "runUpgradeFlash still calls verifyBoardSlug");
  const args = call[1].split(",").map((arg) => arg.trim());
  eq(
    args,
    ["appBytes", "board", "[APP_IMAGE_DESC_OFFSET]"],
    "GAP PIN: runUpgradeFlash still passes no allowPreSlugLegacy, so a legacy release's app image is always refused"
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
