// flash-manifest.test.mjs — regression coverage for flash-manifest.js's
// resolveFreshInstall/resolveFreshInstallParts, the gate deciding which bytes
// get written to which flash address — and for WHICH BOARD — on the
// Fresh-install path (see the module's own header). Plain `node`, zero
// dependencies, matching this site's other *.test.mjs files. Run directly:
//
//   node site/flash-manifest.test.mjs

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import {
  BOARDS,
  BOARD_SLUGS,
  boardBySlug,
  resolveFreshInstall,
  resolveFreshInstallParts,
} from "./flash-manifest.js";

let checks = 0;
function eq(actual, expected, label) {
  assert.deepEqual(actual, expected, label);
  checks++;
}
function isNull(actual, label) {
  assert.equal(actual, null, label);
  checks++;
}
function ok(actual, label) {
  assert.equal(actual, true, label);
  checks++;
}

const CHIP = "ESP32-S3";

// A well-formed T-Deck Plus build exactly as release.yml's "Generate
// esp-web-tools manifest.json" step emits it. New releases name every asset
// with its board; the unsuffixed name is covered separately below as the
// immutable legacy shape old releases still carry.
const TDECK_BUILD = {
  chipFamily: CHIP,
  board: "tdeck-plus",
  parts: [{ path: "meshcadet-v0.4.0-tdeck-plus-merged.bin", offset: 0 }],
};

// The same for the Heltec V4 R2 + TFT kit — both boards' new asset names
// carry the board slug; the legacy T-Deck shape is covered separately below.
const HELTEC_BUILD = {
  chipFamily: CHIP,
  board: "heltec-v4",
  parts: [{ path: "meshcadet-v0.4.0-heltec-v4-merged.bin", offset: 0 }],
};

const TDECK_MANIFEST = { name: "MeshCadet", version: "v0.4.0", builds: [TDECK_BUILD] };
const HELTEC_MANIFEST = { name: "MeshCadet", version: "v0.4.0", builds: [HELTEC_BUILD] };
const BOTH_MANIFEST = { name: "MeshCadet", version: "v0.4.0", builds: [TDECK_BUILD, HELTEC_BUILD] };

// A release published before per-board asset names: the T-Deck Plus's merged
// image has no board suffix. Those assets are immutable, so the flasher must
// keep accepting this shape for the T-Deck Plus (and only for it).
const LEGACY_TDECK_MANIFEST = {
  name: "MeshCadet",
  version: "v0.3.0",
  builds: [
    {
      chipFamily: CHIP,
      board: "tdeck-plus",
      parts: [{ path: "meshcadet-v0.3.0-merged.bin", offset: 0 }],
    },
  ],
};

// ── Happy paths: each board gets its own build ────────────────────────────

eq(
  resolveFreshInstallParts(TDECK_MANIFEST, CHIP, "tdeck-plus"),
  [{ path: "meshcadet-v0.4.0-tdeck-plus-merged.bin", offset: 0 }],
  "accepts a well-formed T-Deck Plus manifest and returns its parts"
);

eq(
  resolveFreshInstallParts(HELTEC_MANIFEST, CHIP, "heltec-v4"),
  [{ path: "meshcadet-v0.4.0-heltec-v4-merged.bin", offset: 0 }],
  "accepts a well-formed Heltec V4 manifest and returns its parts"
);

eq(
  resolveFreshInstallParts(BOTH_MANIFEST, CHIP, "heltec-v4"),
  [{ path: "meshcadet-v0.4.0-heltec-v4-merged.bin", offset: 0 }],
  "picks the selected board's build out of a per-board manifest"
);

eq(
  resolveFreshInstallParts(BOTH_MANIFEST, CHIP, "tdeck-plus"),
  [{ path: "meshcadet-v0.4.0-tdeck-plus-merged.bin", offset: 0 }],
  "picks the T-Deck Plus build when that board is selected"
);

eq(
  resolveFreshInstallParts(LEGACY_TDECK_MANIFEST, CHIP, "tdeck-plus"),
  [{ path: "meshcadet-v0.3.0-merged.bin", offset: 0 }],
  "accepts an already-published unsuffixed T-Deck Plus asset from a legacy release"
);

isNull(
  resolveFreshInstallParts(
    {
      ...LEGACY_TDECK_MANIFEST,
      builds: LEGACY_TDECK_MANIFEST.builds.map((build) => ({ ...build, board: "heltec-v4" })),
    },
    CHIP,
    "heltec-v4"
  ),
  "does not accept the unsuffixed legacy name for the Heltec V4"
);

{
  const multiPart = { ...TDECK_MANIFEST, builds: [{ ...TDECK_BUILD, parts: [
    { path: "meshcadet-v0.4.0-tdeck-plus-merged.bin", offset: 0 },
    { path: "meshcadet-v0.4.0-tdeck-plus-merged.bin", offset: 4096 },
  ] }] };
  eq(
    resolveFreshInstallParts(multiPart, CHIP, "tdeck-plus"),
    [
      { path: "meshcadet-v0.4.0-tdeck-plus-merged.bin", offset: 0 },
      { path: "meshcadet-v0.4.0-tdeck-plus-merged.bin", offset: 4096 },
    ],
    "accepts (and preserves order of) multiple valid parts"
  );
}

// ── Refusal: a manifest with no `board` field is refused, not assumed ─────

{
  const boardLess = {
    name: "MeshCadet",
    version: "v0.3.0",
    builds: [
      {
        chipFamily: CHIP,
        parts: [{ path: "meshcadet-v0.3.0-merged.bin", offset: 0 }],
      },
    ],
  };
  isNull(
    resolveFreshInstallParts(boardLess, CHIP, "tdeck-plus"),
    "refuses a build with no board field rather than assuming it is the T-Deck Plus"
  );
  isNull(
    resolveFreshInstallParts(boardLess, CHIP, "heltec-v4"),
    "refuses a build with no board field rather than assuming it is the Heltec V4"
  );
  const result = resolveFreshInstall(boardLess, CHIP, "tdeck-plus");
  eq(result.ok, false, "board-less manifest is a refusal, not a guess");
  ok(
    result.message.includes('no "board" field'),
    "board-less refusal says the manifest has no board field"
  );
  ok(
    result.message.includes("predates board-specific images"),
    "board-less refusal explains why it can't be used"
  );
}

// ── Refusal: a manifest that only publishes the OTHER board ───────────────

{
  const result = resolveFreshInstall(TDECK_MANIFEST, CHIP, "heltec-v4");
  eq(result.ok, false, "refuses a T-Deck-only release when the Heltec V4 is selected");
  ok(
    result.message.includes("Heltec V4 R2 + TFT kit"),
    "wrong-board refusal names the selected board"
  );
  ok(result.message.includes("tdeck-plus"), "wrong-board refusal lists the boards the release has");
}

// ── Refusal: no board selected at all ─────────────────────────────────────

{
  isNull(resolveFreshInstallParts(BOTH_MANIFEST, CHIP, null), "refuses a missing board selection");
  isNull(resolveFreshInstallParts(BOTH_MANIFEST, CHIP, ""), "refuses an empty board selection");
  isNull(resolveFreshInstallParts(BOTH_MANIFEST, CHIP, "esp32-generic"), "refuses an unknown board slug");
  const result = resolveFreshInstall(BOTH_MANIFEST, CHIP, null);
  ok(result.message.includes("No board is selected"), "missing-board refusal says no board is selected");
  ok(
    result.message.includes("LilyGo T-Deck Plus") && result.message.includes("Heltec V4 R2 + TFT kit"),
    "missing-board refusal names both boards"
  );
}

// ── Existing fail-closed cases (unchanged behaviour, board added) ─────────

isNull(resolveFreshInstallParts(null, CHIP, "tdeck-plus"), "rejects null (not mirrored / fetch failed)");
isNull(resolveFreshInstallParts("not an object", CHIP, "tdeck-plus"), "rejects a non-object manifest");
isNull(
  resolveFreshInstallParts({ ...TDECK_MANIFEST, builds: undefined }, CHIP, "tdeck-plus"),
  "rejects a manifest with no builds array"
);
isNull(
  resolveFreshInstallParts({ ...TDECK_MANIFEST, builds: [] }, CHIP, "tdeck-plus"),
  "rejects a manifest with an empty builds array"
);

isNull(
  resolveFreshInstallParts(
    { ...TDECK_MANIFEST, builds: [{ ...TDECK_BUILD, chipFamily: "ESP32" }] },
    CHIP,
    "tdeck-plus"
  ),
  "rejects a manifest with no build matching the connected device's chip family"
);

isNull(
  resolveFreshInstallParts({ ...TDECK_MANIFEST, builds: [{ ...TDECK_BUILD, parts: [] }] }, CHIP, "tdeck-plus"),
  "rejects a matching build with no parts"
);

isNull(
  resolveFreshInstallParts(
    {
      ...TDECK_MANIFEST,
      builds: [{ ...TDECK_BUILD, parts: [{ path: "evil.bin", offset: 0 }] }],
    },
    CHIP,
    "tdeck-plus"
  ),
  "rejects a part path that doesn't match release.yml's merged-image naming convention"
);

isNull(
  resolveFreshInstallParts(
    {
      ...TDECK_MANIFEST,
      builds: [{ ...TDECK_BUILD, parts: [{ path: "../../evil.bin", offset: 0 }] }],
    },
    CHIP,
    "tdeck-plus"
  ),
  "rejects a part path attempting path traversal"
);

isNull(
  // The T-Deck Plus's naming convention is board-specific: a Heltec-suffixed
  // asset in a `tdeck-plus` build is a mismatch, not a valid path.
  resolveFreshInstallParts(
    {
      ...TDECK_MANIFEST,
      builds: [{ ...TDECK_BUILD, parts: [{ path: "meshcadet-v0.4.0-heltec-v4-merged.bin", offset: 0 }] }],
    },
    CHIP,
    "tdeck-plus"
  ),
  "rejects a part named for a different board"
);

isNull(
  resolveFreshInstallParts(
    {
      ...TDECK_MANIFEST,
      builds: [{ ...TDECK_BUILD, parts: [{ path: "meshcadet-v0.4.0-tdeck-plus-merged.bin", offset: -1 }] }],
    },
    CHIP,
    "tdeck-plus"
  ),
  "rejects a negative offset"
);

isNull(
  resolveFreshInstallParts(
    {
      ...TDECK_MANIFEST,
      builds: [{ ...TDECK_BUILD, parts: [{ path: "meshcadet-v0.4.0-tdeck-plus-merged.bin", offset: "0" }] }],
    },
    CHIP,
    "tdeck-plus"
  ),
  "rejects a stringly-typed offset even if numerically equal"
);

isNull(
  resolveFreshInstallParts(
    { ...TDECK_MANIFEST, builds: [{ ...TDECK_BUILD, parts: [{ offset: 0 }] }] },
    CHIP,
    "tdeck-plus"
  ),
  "rejects a part missing its path"
);

// ── The board table matches the page's selector ───────────────────────────

{
  const html = readFileSync(new URL("./flash.html", import.meta.url), "utf-8");
  const radioValues = [
    ...html.matchAll(/<input[^>]*name="board"[^>]*value="([^"]+)"/g),
  ].map((match) => match[1]);
  eq(radioValues, BOARD_SLUGS, "flash.html's board radios offer exactly the boards flash-manifest.js knows");
  ok(!/<input[^>]*name="board"[^>]*checked/.test(html), "no board radio is preselected — a default could silently be wrong");
  eq(BOARDS.length, 2, "exactly two boards are supported today");
  eq(boardBySlug("tdeck-plus").assetSuffix, "-tdeck-plus", "new T-Deck Plus assets carry its board slug");
  eq(boardBySlug("tdeck-plus").legacyAssetSuffix, "", "the T-Deck Plus still accepts its historical unsuffixed asset name");
  eq(boardBySlug("heltec-v4").assetSuffix, "-heltec-v4", "the Heltec V4's assets carry its board slug");
  eq(boardBySlug("heltec-v4").legacyAssetSuffix, null, "the Heltec V4 has no legacy unsuffixed assets");
  eq(boardBySlug("nope"), null, "unknown board slugs resolve to null");
}

console.log(`flash-manifest.test: OK — ${checks} check(s) passed.`);
