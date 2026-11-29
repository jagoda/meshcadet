// esp-app-descriptor.js — reads the `esp_app_desc_t` ESP-IDF embeds in every
// app image and compares its `version` field against the board the user
// selected on site/flash.html.
//
// WHY THIS EXISTS (and why it is not trusted to `esptool image_info`):
// both supported devices are ESP32-S3 parts with the SAME native USB VID/PID
// (303A:1001), so nothing observable over WebSerial distinguishes a T-Deck
// Plus from a Heltec V4 R2 at connect time — and a wrong-board write is a
// DAMAGE path, not just a boot failure (a T-Deck image drives SPI/I2C onto
// pins that are power rails and FEM controls on the Heltec). The only
// pre-flash channel that tells the two images apart is the STATIC per-board
// slug the firmware build writes into `esp_app_desc_t.version`
// (`CONFIG_APP_PROJECT_VER`, firmware/sdkconfig.defaults +
// firmware/sdkconfig.<board>.defaults; see xtask/src/app_desc.rs and
// xtask/src/board_slug.rs for the build/release-time half of the same guard).
//
// `esptool image_info` cannot do this job for a merged flash image: it only
// inspects the image header at offset 0 (the bootloader in a merged bin), so
// this module slices the app image out itself — the descriptor lives at
// 0x20 in a standalone app image (after the 24-byte image header + 8-byte
// first-segment header) and at 0x10020 in a merged image (the `factory` app
// partition starts at 0x10000, firmware/partitions.csv).
//
// PRE-SLUG RELEASES (backwards compatibility, on purpose): the static board
// slug landed after every release through v0.8.0 was published, so those
// images carry ESP-IDF's fallback `version` ("1"), not a board slug. A
// manifest with no `board` field can only be the T-Deck Plus's (see
// site/flash-manifest.js — those releases predate the Heltec V4), so the
// Fresh path accepts a readable descriptor whose version is not a known board
// slug, but ONLY for that board-less T-Deck release shape. This is a stated
// compatibility rule, not a skip: a known board slug stays authoritative (a
// `heltec-v4` descriptor on a T-Deck selection is refused whether the
// manifest is board-qualified or board-less), every board-qualified manifest
// still requires its exact slug, and a missing/unreadable descriptor is
// always a refusal.
//
// Vendored esptool-js (site/vendor/esptool-js.js) has no descriptor parser at
// all, hence the hand-rolled read below.
//
// DOM-free and free of third-party dependencies on purpose: this is the
// decision that decides whether flash.js writes a board-mismatched image, so
// it gets plain-`node` test coverage independent of a browser — same pattern
// as site/upgrade-gate.js and site/flash-manifest.js.

import { BOARD_SLUGS } from "./flash-manifest.js";

// Mirrors xtask/src/app_desc.rs's APP_DESC_MAGIC. The drift between the two
// is guarded by esp-app-descriptor.test.mjs, which reads that file and
// asserts the constants agree.
export const APP_DESC_MAGIC = 0xabcd5432;

/** `esp_app_desc_t` offset in a standalone app image (xtask: APP_IMAGE_DESC_OFFSET). */
export const APP_IMAGE_DESC_OFFSET = 0x20;

/** `esp_app_desc_t` offset in a merged image — `factory` app at 0x10000, +0x20 (xtask: MERGED_IMAGE_DESC_OFFSET). */
export const MERGED_IMAGE_DESC_OFFSET = 0x10020;

/** `version[32]` field offset, relative to the start of `esp_app_desc_t`. */
export const VERSION_OFFSET = 0x10;

/** `version[32]` field width, in bytes. */
export const VERSION_LEN = 32;

/** `project_name[32]` field offset, relative to the start of `esp_app_desc_t`. */
export const PROJECT_NAME_OFFSET = 0x30;

/** `project_name[32]` field width, in bytes. */
export const PROJECT_NAME_LEN = 32;

/** App image first, merged image second — xtask::app_desc::find's order. */
export const DEFAULT_DESC_OFFSETS = [APP_IMAGE_DESC_OFFSET, MERGED_IMAGE_DESC_OFFSET];

function hex(offset) {
  return `0x${offset.toString(16)}`;
}

/**
 * The NUL-terminated ASCII string starting at `start` of `bytes`, capped at
 * `len` bytes. esp_app_desc_t's string fields are NUL-padded, not necessarily
 * NUL-terminated when they use the full field width (same as xtask's
 * `c_string`).
 */
function readCString(bytes, start, len) {
  let out = "";
  for (let i = start; i < start + len; i++) {
    const byte = bytes[i];
    if (byte === 0) {
      break;
    }
    out += String.fromCharCode(byte);
  }
  return out;
}

function readU32Le(bytes, offset) {
  return (
    (bytes[offset] | (bytes[offset + 1] << 8) | (bytes[offset + 2] << 16) | (bytes[offset + 3] << 24)) >>> 0
  );
}

/**
 * Parse the `esp_app_desc_t` found at the first of `offsets` whose magic word
 * matches.
 *
 * Returns `{ ok: true, offset, version, projectName }`, or
 * `{ ok: false, message }` with a user-facing refusal (printed verbatim by
 * flash.js) on a missing magic or a truncated descriptor. Fails CLOSED: an
 * image whose descriptor cannot be read is never treated as "probably fine".
 */
export function readAppDescriptor(bytes, offsets = DEFAULT_DESC_OFFSETS) {
  const imageLength = bytes ? bytes.length : 0;
  const tried = offsets.map(hex).join(" or ");

  if (imageLength === 0) {
    return {
      ok: false,
      message: `The downloaded firmware image is empty — no ESP app descriptor (magic 0x${APP_DESC_MAGIC.toString(16).toUpperCase()}) at ${tried}, so this page can't tell which board it was built for. Refusing to write it.`,
    };
  }

  for (const offset of offsets) {
    if (offset + 4 > imageLength) {
      continue;
    }
    if (readU32Le(bytes, offset) !== APP_DESC_MAGIC) {
      continue;
    }
    const versionStart = offset + VERSION_OFFSET;
    const versionEnd = versionStart + VERSION_LEN;
    if (versionEnd > imageLength) {
      return {
        ok: false,
        message: `The ESP app descriptor at ${hex(offset)} is truncated: the image is ${imageLength} bytes, but its 32-byte version field ends at ${hex(versionEnd)}. Refusing to write an image whose board can't be identified.`,
      };
    }
    return {
      ok: true,
      offset,
      version: readCString(bytes, versionStart, VERSION_LEN),
      projectName: readCString(bytes, offset + PROJECT_NAME_OFFSET, PROJECT_NAME_LEN),
    };
  }

  return {
    ok: false,
    message: `No ESP app descriptor (magic 0x${APP_DESC_MAGIC.toString(16).toUpperCase()}) at ${tried} in the downloaded image (${imageLength} bytes). Refusing to write an image whose board can't be identified.`,
  };
}

/**
 * Verify that the image's `esp_app_desc_t.version` is `expectedSlug` — the
 * selected board's slug.
 *
 * Returns `{ ok: true, offset, version, projectName }` (plus
 * `preSlugLegacy: true` on the compatibility path below) or
 * `{ ok: false, message }`. A missing/unreadable descriptor is a refusal (not
 * "unknown board, proceed"): the whole point is to reject anything this page
 * can't positively identify. `offsets` is the caller's image-kind hint — the
 * Fresh path (merged image) tries 0x10020 first, the Upgrade path (app-only
 * image) only 0x20.
 *
 * `options.allowPreSlugLegacy` is the ONE compatibility exception, and only
 * the Fresh path sets it: a board-less manifest is a pre-per-board release,
 * which can only be a T-Deck Plus image, and the images those releases
 * published predate the board slug (their `version` is ESP-IDF's "1"
 * fallback). For that shape and the T-Deck Plus only, a readable version
 * that is NOT a known board slug is accepted. A known board slug must still
 * equal the selection, so a Heltec image cannot slip through a board-less
 * manifest; every board-qualified manifest keeps the exact-slug rule.
 */
export function verifyBoardSlug(bytes, expectedSlug, offsets = DEFAULT_DESC_OFFSETS, options = {}) {
  const desc = readAppDescriptor(bytes, offsets);
  if (!desc.ok) {
    return desc;
  }
  if (desc.version === expectedSlug) {
    return desc;
  }
  const isKnownBoardSlug = BOARD_SLUGS.includes(desc.version);
  if (
    options.allowPreSlugLegacy === true &&
    expectedSlug === "tdeck-plus" &&
    !isKnownBoardSlug
  ) {
    // Pre-slug image, board-less manifest, T-Deck Plus: the descriptor cannot
    // name a board because none existed when this image was built. That is a
    // positive identification of "older than the board slug" — and the
    // Heltec V4 did not exist then — not a failed match.
    return { ...desc, preSlugLegacy: true };
  }
  if (isKnownBoardSlug) {
    return {
      ok: false,
      message: `The downloaded image carries the board slug "${desc.version}", not the selected "${expectedSlug}" — refusing to write a wrong-board image. On the wrong board this isn't a boot failure, it drives SPI/I2C onto power-rail and FEM-control pins that must not be driven.`,
    };
  }
  return {
    ok: false,
    message: `The downloaded image carries "${desc.version}", which is not a board slug — it predates the per-board firmware, so this page can't match it to the selected "${expectedSlug}". A pre-slug image is accepted only for the T-Deck Plus from a board-less pre-per-board release — refusing to write it.`,
  };
}
