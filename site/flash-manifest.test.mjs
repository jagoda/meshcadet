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

// The OLDEST published release shape — a manifest with only `chipFamily` and
// one merged part, copied verbatim from the real v0.1.0 release (mirrored on
// GitHub Releases). There is no `board` field: v0.1.0 predates both per-board
// images and the Heltec V4, so this can only ever be a T-Deck Plus image. It
// must keep resolving for the T-Deck Plus; the version dropdown still offers
// it for rollback, and its assets are immutable.
const OLDEST_PUBLISHED_MANIFEST = {
  name: "MeshCadet",
  version: "v0.1.0",
  builds: [
    {
      chipFamily: CHIP,
      parts: [{ path: "meshcadet-v0.1.0-merged.bin", offset: 0 }],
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

eq(
  resolveFreshInstallParts(OLDEST_PUBLISHED_MANIFEST, CHIP, "tdeck-plus"),
  [{ path: "meshcadet-v0.1.0-merged.bin", offset: 0 }],
  "accepts the oldest published release shape (no board field) for the T-Deck Plus"
);

eq(
  resolveFreshInstall(OLDEST_PUBLISHED_MANIFEST, CHIP, "tdeck-plus").legacyBoardLess,
  true,
  "reports a board-less (pre-per-board) build to the descriptor gate"
);

eq(
  resolveFreshInstall(TDECK_MANIFEST, CHIP, "tdeck-plus").legacyBoardLess,
  false,
  "a board-qualified manifest is not treated as the legacy shape"
);

eq(
  resolveFreshInstall(
    {
      ...TDECK_MANIFEST,
      builds: [
        {
          chipFamily: CHIP,
          parts: [{ path: "meshcadet-v0.1.0-merged.bin", offset: 0 }],
        },
        TDECK_BUILD,
      ],
    },
    CHIP,
    "tdeck-plus"
  ).legacyBoardLess,
  false,
  "a board-qualified build wins over a board-less sibling, so the legacy descriptor rule stays off"
);

eq(
  resolveFreshInstallParts(
    {
      ...OLDEST_PUBLISHED_MANIFEST,
      builds: [
        {
          chipFamily: CHIP,
          parts: [{ path: "meshcadet-v0.1.0-tdeck-plus-merged.bin", offset: 0 }],
        },
      ],
    },
    CHIP,
    "tdeck-plus"
  ),
  [{ path: "meshcadet-v0.1.0-tdeck-plus-merged.bin", offset: 0 }],
  "accepts a board-less build naming a board-suffixed T-Deck Plus asset too"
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

// ── Backwards compatibility: a board-less build is a T-Deck Plus image ─────
//
// A manifest with no `board` field predates per-board images, and therefore
// the Heltec V4, so the T-Deck Plus entry states that as a compatibility rule
// (`acceptsBoardLessBuild`). The oldest releases stay flashable there; the
// Heltec entry refuses, because a board-less Heltec image has never existed.

{
  isNull(
    resolveFreshInstallParts(OLDEST_PUBLISHED_MANIFEST, CHIP, "heltec-v4"),
    "refuses a board-less pre-Heltec manifest when the Heltec V4 is selected"
  );
  const result = resolveFreshInstall(OLDEST_PUBLISHED_MANIFEST, CHIP, "heltec-v4");
  eq(result.ok, false, "board-less manifest is still a refusal for the Heltec V4");
  ok(
    result.message.includes('no "board" field'),
    "Heltec refusal names the missing board field"
  );
  ok(
    result.message.includes("T-Deck Plus"),
    "Heltec refusal says the release's only image is the T-Deck Plus's"
  );
  ok(result.message.includes("newer release"), "Heltec refusal offers the newer-release path");
}

{
  // Only an actually-missing key is the legacy shape. A null or empty string
  // is a malformed field, not a statement that the image is a T-Deck one.
  for (const bad of [null, ""]) {
    isNull(
      resolveFreshInstallParts(
        {
          ...OLDEST_PUBLISHED_MANIFEST,
          builds: [
            {
              chipFamily: CHIP,
              board: bad,
              parts: [{ path: "meshcadet-v0.1.0-merged.bin", offset: 0 }],
            },
          ],
        },
        CHIP,
        "tdeck-plus"
      ),
      `refuses a ${JSON.stringify(bad)} board field rather than treating it as legacy`
    );
  }
}

{
  const boardLess = {
    chipFamily: CHIP,
    parts: [{ path: "meshcadet-v0.1.0-merged.bin", offset: 0 }],
  };
  isNull(
    resolveFreshInstallParts(
      { ...OLDEST_PUBLISHED_MANIFEST, builds: [boardLess, { ...boardLess }] },
      CHIP,
      "tdeck-plus"
    ),
    "refuses an ambiguous manifest with more than one board-less build"
  );
}

{
  // The legacy path is not a bypass of the asset-name gate: a board-less
  // build naming a Heltec-suffixed asset is still refused for the T-Deck.
  isNull(
    resolveFreshInstallParts(
      {
        ...OLDEST_PUBLISHED_MANIFEST,
        builds: [
          {
            chipFamily: CHIP,
            parts: [{ path: "meshcadet-v0.1.0-heltec-v4-merged.bin", offset: 0 }],
          },
        ],
      },
      CHIP,
      "tdeck-plus"
    ),
    "refuses a board-less build whose part is named for the Heltec V4"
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

// ── The real v0.10.0 manifest: first release with a two-segment minor ─────
//
// Verbatim from the published (mirrored) firmware/v0.10.0/manifest.json —
// the first release that is BOTH per-board and `v0.10.0`. Every fixture
// above uses a single-digit minor (v0.1.0 … v0.4.0), so nothing else in this
// file exercises `mergedAssetRe` against a version whose minor is two digits:
// a regex tightened to `v\d\.\d\.\d` (or any parser that splits the tag
// naively) would pass every existing case and refuse this real release
// outright. It also pins the cross-resolve rule against the real
// per-board asset names rather than synthetic ones.
const REAL_V010_MANIFEST = {
  name: "MeshCadet",
  version: "v0.10.0",
  builds: [
    {
      chipFamily: CHIP,
      board: "tdeck-plus",
      parts: [{ path: "meshcadet-v0.10.0-tdeck-plus-merged.bin", offset: 0 }],
    },
    {
      chipFamily: CHIP,
      board: "heltec-v4",
      parts: [{ path: "meshcadet-v0.10.0-heltec-v4-merged.bin", offset: 0 }],
    },
  ],
};

{
  const tdeck = resolveFreshInstall(REAL_V010_MANIFEST, CHIP, "tdeck-plus");
  const heltec = resolveFreshInstall(REAL_V010_MANIFEST, CHIP, "heltec-v4");
  ok(tdeck.ok, "resolves the real v0.10.0 T-Deck Plus build (two-digit minor)");
  ok(heltec.ok, "resolves the real v0.10.0 Heltec V4 build (two-digit minor)");
  eq(
    tdeck.parts,
    [{ path: "meshcadet-v0.10.0-tdeck-plus-merged.bin", offset: 0 }],
    "v0.10.0 resolves the T-Deck Plus merged image at offset 0"
  );
  eq(
    heltec.parts,
    [{ path: "meshcadet-v0.10.0-heltec-v4-merged.bin", offset: 0 }],
    "v0.10.0 resolves the Heltec V4 merged image at offset 0"
  );
  eq(tdeck.legacyBoardLess, false, "the real v0.10.0 manifest is board-qualified, not the legacy shape");
  eq(heltec.legacyBoardLess, false, "the real v0.10.0 manifest is board-qualified, not the legacy shape");
  ok(
    !tdeck.parts.some((part) => part.path.includes("heltec")) &&
      !heltec.parts.some((part) => part.path.includes("tdeck")),
    "the real v0.10.0 manifest never cross-resolves one board's image onto the other"
  );
}

// ── The real v0.9.0 manifest: the legacy shape, still flashable ───────────
//
// Verbatim from the published (mirrored) firmware/v0.9.0/manifest.json — the
// newest release that predates per-board images, so the Fresh path's
// board-less rule and the pre-slug descriptor rule are what keep it in the
// version dropdown at all. The Upgrade path derives the same rule from that
// release's update-meta.json (see esp-app-descriptor.test.mjs); this is the
// Fresh half, unchanged by that fix.
const REAL_V090_MANIFEST = {
  name: "MeshCadet",
  version: "v0.9.0",
  builds: [
    {
      chipFamily: CHIP,
      parts: [{ path: "meshcadet-v0.9.0-merged.bin", offset: 0 }],
    },
  ],
};

{
  const tdeck = resolveFreshInstall(REAL_V090_MANIFEST, CHIP, "tdeck-plus");
  ok(tdeck.ok, "the real v0.9.0 board-less manifest still resolves for the T-Deck Plus");
  eq(
    tdeck.parts,
    [{ path: "meshcadet-v0.9.0-merged.bin", offset: 0 }],
    "…to its unsuffixed legacy merged image at offset 0"
  );
  eq(tdeck.legacyBoardLess, true, "…reported as the board-less legacy shape");

  const heltec = resolveFreshInstall(REAL_V090_MANIFEST, CHIP, "heltec-v4");
  eq(heltec.ok, false, "the real v0.9.0 manifest is still refused for the Heltec V4");
  ok(heltec.message.includes('no "board" field'), "…naming the missing board field");
  isNull(
    resolveFreshInstallParts(REAL_V090_MANIFEST, CHIP, "heltec-v4"),
    "…and returns no parts for it"
  );
}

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
  eq(
    boardBySlug("tdeck-plus").acceptsBoardLessBuild,
    true,
    "the T-Deck Plus accepts a board-less manifest (its pre-per-board releases)"
  );
  eq(
    boardBySlug("heltec-v4").acceptsBoardLessBuild,
    false,
    "the Heltec V4 refuses a board-less manifest — it predates that board"
  );
  eq(boardBySlug("nope"), null, "unknown board slugs resolve to null");
}

console.log(`flash-manifest.test: OK — ${checks} check(s) passed.`);
