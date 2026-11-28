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
