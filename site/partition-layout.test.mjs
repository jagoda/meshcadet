// partition-layout.test.mjs — regression coverage for partition-layout.js,
// the gate that refuses to write an app image bigger than the `factory`
// partition it must fit. Its absence is what let a 6.8 MB Heltec app be
// written into a 6 MiB partition (espflash compared against the chip's 16 MB
// flash size instead, and the bootloader then refused to boot); the web
// flasher had the same unchecked gap.
//
// Plain `node`, zero dependencies, matching this site's other *.test.mjs
// files. Run directly:
//
//   node site/partition-layout.test.mjs

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import {
  FACTORY_PARTITION_OFFSET,
  FACTORY_PARTITION_SIZE,
  PARTITION_ENTRY_SIZE,
  PARTITION_TABLE_FLASH_OFFSET,
  PARTITION_TYPE_APP,
  PARTITION_SUBTYPE_FACTORY,
  findFactoryAppPartition,
  readPartitionTable,
  verifyAppOnlyImageFits,
  verifyMergedImageAppFits,
} from "./partition-layout.js";

let checks = 0;
function ok(actual, label) {
  assert.equal(actual, true, label);
  checks++;
}
function eq(actual, expected, label) {
  assert.deepEqual(actual, expected, label);
  checks++;
}

// The committed layout, used as the "real" table below. Offsets/sizes are
// firmware/partitions.csv's, mirrored here only as test inputs — the
// constants in the module are guarded against that CSV separately, below.
const REAL_ENTRIES = [
  { label: "nvs", type: 0x01, subType: 0x02, offset: 0x9000, size: 0x6000 },
  { label: "phy_init", type: 0x01, subType: 0x01, offset: 0xf000, size: 0x1000 },
  { label: "factory", type: PARTITION_TYPE_APP, subType: PARTITION_SUBTYPE_FACTORY, offset: 0x10000, size: 0x600000 },
  { label: "mc_hist", type: 0x01, subType: 0x40, offset: 0x610000, size: 0x40000 },
];

/** One 32-byte esp_partition_info_t entry (magic first: 0xAA 0x50). */
function partitionEntry({ label, type, subType, offset, size }) {
  const entry = new Uint8Array(PARTITION_ENTRY_SIZE);
  // Magic 0x50AA, little-endian — exactly what gen_esp32part.py writes.
  entry[0] = 0xaa;
  entry[1] = 0x50;
  entry[2] = type;
  entry[3] = subType;
  new DataView(entry.buffer).setUint32(4, offset, true);
  new DataView(entry.buffer).setUint32(8, size, true);
  for (let i = 0; i < label.length; i++) {
    entry[12 + i] = label.charCodeAt(i);
  }
  return entry;
}

/** A merged image: partition table at 0x8000, app bytes filling 0x10000..end. */
function mergedImage({ entries = REAL_ENTRIES, appSize } = {}) {
  const image = new Uint8Array(FACTORY_PARTITION_OFFSET + appSize);
  entries.forEach((entry, index) => {
    image.set(partitionEntry(entry), PARTITION_TABLE_FLASH_OFFSET + index * PARTITION_ENTRY_SIZE);
  });
  return image;
}

/** A bare app image (the Upgrade artifact): no partition table, just bytes. */
function appOnlyImage(size) {
  return new Uint8Array(size);
}

// ── The drift guard: constants mirror firmware/partitions.csv ─────────────

{
  const csv = readFileSync(new URL("../firmware/partitions.csv", import.meta.url), "utf-8");
  const factoryRow = csv
    .split("\n")
    .map((line) => line.trim())
    .find((line) => line.startsWith("factory,"));
  assert.ok(factoryRow, "firmware/partitions.csv still declares a `factory` partition");
  const [, , , offsetField, sizeField] = factoryRow.split(",").map((field) => field.trim());
  eq(
    FACTORY_PARTITION_OFFSET,
    Number.parseInt(offsetField, 16),
    "FACTORY_PARTITION_OFFSET matches firmware/partitions.csv's factory offset"
  );
  eq(
    FACTORY_PARTITION_SIZE,
    Number.parseInt(sizeField, 16),
    "FACTORY_PARTITION_SIZE matches firmware/partitions.csv's factory size"
  );
}

// ── Happy path: a real-sized app fits ─────────────────────────────────────

{
  // The measured production T-Deck app size from firmware/app-image-budget-
  // baseline.txt, i.e. what a correct release actually looks like.
  const appSize = 5_083_402;
  const result = verifyMergedImageAppFits(mergedImage({ appSize }));
  ok(result.ok, "accepts a merged image whose app fits the factory partition");
  eq(result.appSize, appSize, "reports the app size measured past the partition offset");
  eq(result.partitionOffset, FACTORY_PARTITION_OFFSET, "reports the factory partition offset");
  eq(result.partitionSize, FACTORY_PARTITION_SIZE, "reports the factory partition size");
}

{
  const table = readPartitionTable(mergedImage({ appSize: 1024 }));
  ok(table.ok, "reads the partition table out of a merged image");
  eq(table.partitions.length, 4, "parses every entry in the table");
  const factory = findFactoryAppPartition(table.partitions);
  assert.ok(factory, "finds the factory app partition");
  eq(factory.label, "factory", "reports the factory partition's label");
  eq(factory.offset, FACTORY_PARTITION_OFFSET, "reports the factory partition's offset");
  eq(factory.size, FACTORY_PARTITION_SIZE, "reports the factory partition's size");
}

// ── Refusal 3: an oversized app ───────────────────────────────────────────

{
  // The exact defect this check exists for: 6.8 MB into a 6 MiB partition.
  const result = verifyMergedImageAppFits(mergedImage({ appSize: 6_800_000 }));
  eq(result.ok, false, "refuses a merged image whose app overflows the factory partition");
  ok(result.message.includes("6800000 bytes"), "oversize message gives the app size in bytes");
  ok(result.message.includes("6291456 bytes"), "oversize message gives the partition size in bytes");
  ok(result.message.includes("too big"), "oversize message says how much too big");
  ok(result.message.includes("mc_hist"), "oversize message names where the overflow would land");
}

{
  // One byte over is still a refusal — no slop, no rounding.
  const result = verifyMergedImageAppFits(mergedImage({ appSize: FACTORY_PARTITION_SIZE + 1 }));
  eq(result.ok, false, "refuses an app one byte larger than the partition");
}

{
  // Exactly filling the partition is fine (partition tables are exclusive
  // ranges: size 0x600000 starting at 0x10000 ends at 0x610000).
  const result = verifyMergedImageAppFits(mergedImage({ appSize: FACTORY_PARTITION_SIZE }));
  ok(result.ok, "accepts an app that exactly fills the factory partition");
}

// ── The Upgrade path's app-only check (no partition table in the image) ───

{
  const result = verifyAppOnlyImageFits(appOnlyImage(5_083_402));
  ok(result.ok, "accepts a real-sized app-only update image");
  eq(result.partitionSize, FACTORY_PARTITION_SIZE, "checks the app-only image against the factory size");
}

{
  const result = verifyAppOnlyImageFits(appOnlyImage(6_800_000));
  eq(result.ok, false, "refuses an oversized app-only update image");
  ok(result.message.includes("app-only update image"), "app-only oversize message names the image");
  ok(result.message.includes("6800000 bytes"), "app-only oversize message gives the app size");
}

{
  const result = verifyAppOnlyImageFits(new Uint8Array(0));
  eq(result.ok, false, "refuses a zero-length app-only image (nothing to measure)");
}

// ── Other fail-closed cases ───────────────────────────────────────────────

{
  const notAMergedImage = new Uint8Array(FACTORY_PARTITION_OFFSET + 1024); // all zeros
  const result = verifyMergedImageAppFits(notAMergedImage);
  eq(result.ok, false, "refuses bytes with no partition table");
  ok(result.message.includes("No ESP partition table"), "missing-table message names the table");
}

{
  const entries = REAL_ENTRIES.filter((entry) => entry.label !== "factory");
  const result = verifyMergedImageAppFits(mergedImage({ entries, appSize: 1024 }));
  eq(result.ok, false, "refuses a partition table with no factory app partition");
  ok(result.message.includes("no factory app partition"), "missing-factory message says so");
}

{
  const entries = REAL_ENTRIES.map((entry) =>
    entry.label === "factory" ? { ...entry, offset: 0x20000 } : entry
  );
  const result = verifyMergedImageAppFits(mergedImage({ entries, appSize: 1024 }));
  eq(result.ok, false, "refuses a factory app partition at an unexpected offset");
  ok(result.message.includes("0x20000"), "offset-mismatch message names the partition table's offset");
  ok(result.message.includes("0x10000"), "offset-mismatch message names the expected offset");
}

{
  // A "merged" image that stops before its own app partition — the size
  // math would otherwise underflow into a negative app size.
  const result = verifyMergedImageAppFits(mergedImage({ appSize: 0 }));
  eq(result.ok, false, "refuses a merged image too short to reach its app partition");
  ok(
    result.message.includes("doesn't even reach its app partition"),
    "too-short message explains the image never reaches the app offset"
  );
}

console.log(`partition-layout.test: OK — ${checks} check(s) passed.`);
