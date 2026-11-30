// upgrade-gate.test.mjs — regression coverage for upgrade-gate.js's
// isValidUpdateMeta, the gate deciding whether flash.html's Upgrade path is
// ever offered — or ever writes a byte — for a given release (ADR-0008
// D2/D4, ADR-0009 D2). This is the safety-critical decision this whole
// ADR is about, so it gets plain-node test coverage independent of a
// browser/DOM, same as site/provisioner/validation.js.
//
// Plain `node`, zero dependencies (no package.json), matching this site's
// other *.test.mjs files. Run directly:
//
//   node site/upgrade-gate.test.mjs

import assert from "node:assert/strict";
import {
  allowsPreSlugLegacy,
  isLegacyUpdateMeta,
  isValidUpdateMeta,
  resolveUpdateMetaApp,
  updatableBoardSlugs,
  EXPECTED_APP_OFFSET,
} from "./upgrade-gate.js";

let checks = 0;
function ok(actual, label) {
  assert.equal(actual, true, label);
  checks++;
}
function notOk(actual, label) {
  assert.equal(actual, false, label);
  checks++;
}
function eq(actual, expected, label) {
  assert.deepEqual(actual, expected, label);
  checks++;
}

// A well-formed LEGACY update-meta.json (the shape releases published before
// per-board app images carry): top-level app fields, implicitly the T-Deck.
const VALID = {
  version: "v0.3.0",
  layout_hash: "a".repeat(64),
  layout_baseline: "a".repeat(64),
  upgrade_safe: true,
  app_asset: "meshcadet-v0.3.0-app.bin",
  app_offset: EXPECTED_APP_OFFSET,
};

ok(isValidUpdateMeta(VALID), "accepts a well-formed, upgrade_safe metadata object");

notOk(isValidUpdateMeta(null), "rejects null (not mirrored / fetch failed)");

notOk(
  isValidUpdateMeta({ ...VALID, upgrade_safe: false }),
  "rejects upgrade_safe: false (a layout-changing release, ADR-0008 D2)"
);

notOk(
  isValidUpdateMeta({ ...VALID, upgrade_safe: "true" }),
  "rejects a truthy-but-non-boolean upgrade_safe"
);

notOk(
  isValidUpdateMeta({ ...VALID, app_offset: 0 }),
  "rejects an app_offset that doesn't match the frozen factory-partition offset"
);

notOk(
  isValidUpdateMeta({ ...VALID, app_offset: "65536" }),
  "rejects a stringly-typed app_offset even if numerically equal"
);

// ── Current per-board shape: shared layout gate + builds[] ────────────────

const BOTH = {
  ...VALID,
  app_asset: "meshcadet-v0.4.0-tdeck-plus-app.bin",
  builds: [
    { board: "tdeck-plus", app_asset: "meshcadet-v0.4.0-tdeck-plus-app.bin", app_offset: EXPECTED_APP_OFFSET },
    { board: "heltec-v4", app_asset: "meshcadet-v0.4.0-heltec-v4-app.bin", app_offset: EXPECTED_APP_OFFSET },
  ],
};

ok(isValidUpdateMeta(BOTH), "accepts the current per-board metadata shape");

eq(
  resolveUpdateMetaApp(BOTH, "tdeck-plus"),
  { app_asset: "meshcadet-v0.4.0-tdeck-plus-app.bin", app_offset: EXPECTED_APP_OFFSET },
  "resolves the T-Deck Plus app asset from builds[]"
);

eq(
  resolveUpdateMetaApp(BOTH, "heltec-v4"),
  { app_asset: "meshcadet-v0.4.0-heltec-v4-app.bin", app_offset: EXPECTED_APP_OFFSET },
  "resolves the Heltec V4 app asset from builds[]"
);

eq(
  updatableBoardSlugs(BOTH),
  ["tdeck-plus", "heltec-v4"],
  "both boards resolve an app asset from a complete per-board release"
);

// Legacy metadata has no builds[]: it resolves for the T-Deck only.
eq(
  resolveUpdateMetaApp(VALID, "tdeck-plus"),
  { app_asset: "meshcadet-v0.3.0-app.bin", app_offset: EXPECTED_APP_OFFSET },
  "legacy metadata resolves its top-level unsuffixed app asset for the T-Deck Plus"
);
eq(resolveUpdateMetaApp(VALID, "heltec-v4"), null, "legacy metadata never resolves for the Heltec V4");
eq(resolveUpdateMetaApp(VALID, null), null, "no board selection resolves no app asset");
eq(resolveUpdateMetaApp(VALID, "esp32-generic"), null, "unknown board resolves no app asset");

// ── The legacy shape, and the pre-slug rule it licenses ──────────────────
//
// isLegacyUpdateMeta/allowsPreSlugLegacy are what flash.js's runUpgradeFlash
// feeds to verifyBoardSlug's `allowPreSlugLegacy`: a pre-per-board release's
// app image carries ESP-IDF's "1" fallback instead of a board slug, so without
// this the Upgrade path resolves the asset (above) and then always refuses the
// bytes it just downloaded. Real-artifact finding; see the v0.9.0 block in
// esp-app-descriptor.test.mjs.

ok(isLegacyUpdateMeta(VALID), "the legacy top-level shape (no builds[]) is recognised as pre-per-board");
notOk(isLegacyUpdateMeta(BOTH), "a current per-board shape is not legacy");
notOk(isLegacyUpdateMeta({ ...BOTH, builds: [] }), "a current shape with an empty builds[] is still not legacy");
notOk(isLegacyUpdateMeta({ ...VALID, builds: { board: "tdeck-plus" } }), "a present-but-non-array builds is not legacy (malformed current shape)");
notOk(isLegacyUpdateMeta(null), "null (not mirrored / fetch failed) is not legacy");
notOk(isLegacyUpdateMeta("not an object"), "a non-object is not legacy");

// The full rule: legacy shape AND a board that accepts pre-per-board images.
// Only the T-Deck Plus does, so the Heltec V4 can never take this path even
// if a caller asks for it with a legacy meta in hand.
ok(allowsPreSlugLegacy(VALID, "tdeck-plus"), "legacy meta + T-Deck Plus licenses a pre-slug app image");
notOk(allowsPreSlugLegacy(VALID, "heltec-v4"), "legacy meta + Heltec V4 does NOT (that board has no pre-per-board image)");
notOk(allowsPreSlugLegacy(VALID, null), "legacy meta with no board selected does not");
notOk(allowsPreSlugLegacy(VALID, "esp32-generic"), "legacy meta + unknown board does not");
notOk(allowsPreSlugLegacy(BOTH, "tdeck-plus"), "a board-qualified meta never licenses a pre-slug image, even for the T-Deck Plus");
notOk(allowsPreSlugLegacy(BOTH, "heltec-v4"), "a board-qualified meta never licenses a pre-slug image for the Heltec V4");
notOk(allowsPreSlugLegacy(null, "tdeck-plus"), "no metadata licenses nothing");
notOk(
  allowsPreSlugLegacy({ ...VALID, upgrade_safe: false }, "tdeck-plus"),
  "an unsafe release licenses nothing either (the Upgrade path is never entered)"
);
notOk(
  allowsPreSlugLegacy({ ...VALID, app_asset: "evil.bin" }, "tdeck-plus"),
  "a meta that fails the Upgrade gate licenses nothing, even with the legacy shape"
);

// Fail-closed per-board cases.
eq(
  resolveUpdateMetaApp(
    { ...BOTH, builds: BOTH.builds.filter((build) => build.board !== "heltec-v4") },
    "heltec-v4"
  ),
  null,
  "refuses when builds[] has no entry for the selected board"
);
eq(
  resolveUpdateMetaApp(
    {
      ...BOTH,
      builds: [
        { ...BOTH.builds[0], app_asset: "meshcadet-v0.4.0-heltec-v4-app.bin" },
        BOTH.builds[1],
      ],
    },
    "tdeck-plus"
  ),
  null,
  "refuses a board entry naming another board's app asset"
);
eq(
  resolveUpdateMetaApp({ ...BOTH, builds: [BOTH.builds[0], BOTH.builds[0]] }, "tdeck-plus"),
  null,
  "refuses duplicate entries for the selected board rather than guessing"
);
eq(
  resolveUpdateMetaApp({ ...BOTH, builds: { board: "tdeck-plus" } }, "tdeck-plus"),
  null,
  "refuses a non-array builds value"
);
eq(
  resolveUpdateMetaApp(
    { ...BOTH, builds: [{ ...BOTH.builds[0], app_offset: 0 }, BOTH.builds[1]] },
    "tdeck-plus"
  ),
  null,
  "refuses a per-board app_offset that isn't the factory-partition offset"
);
eq(
  resolveUpdateMetaApp(
    { ...BOTH, builds: [{ ...BOTH.builds[0], app_asset: "../../evil.bin" }, BOTH.builds[1]] },
    "tdeck-plus"
  ),
  null,
  "refuses a per-board app_asset attempting path traversal"
);
eq(
  resolveUpdateMetaApp({ ...BOTH, upgrade_safe: false }, "heltec-v4"),
  null,
  "the shared upgrade_safe gate still disables Upgrade for every board"
);

notOk(
  isValidUpdateMeta({ ...VALID, app_asset: "evil.bin" }),
  "rejects an app_asset that doesn't match release.yml's naming convention"
);

notOk(
  isValidUpdateMeta({ ...VALID, app_asset: "../../evil.bin" }),
  "rejects an app_asset attempting path traversal"
);

{
  const { app_asset, ...rest } = VALID;
  notOk(isValidUpdateMeta(rest), "rejects a missing app_asset");
}

{
  const { app_offset, ...rest } = VALID;
  notOk(isValidUpdateMeta(rest), "rejects a missing app_offset");
}

console.log(`upgrade-gate.test: OK — ${checks} check(s) passed.`);
