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
