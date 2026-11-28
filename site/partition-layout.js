// partition-layout.js — the ESP-IDF partition-table half of the flasher's
// pre-write safety checks: read the partition table out of a merged image,
// find the `factory` app partition, and refuse to write an app image that
// does not fit inside it.
//
// WHY THIS EXISTS: the Heltec app was once 6.8 MB and got written into a
// 6 MiB `factory` partition anyway, because `espflash` compared the image
// against the chip's FLASH size (16 MB) rather than the partition it
// targets; the write "succeeded" and the bootloader then refused to boot.
// The web flasher had exactly the same gap — `flashSize: "keep"` and no
// image-vs-partition comparison at all. `factory` is 6 MB
// (firmware/partitions.csv) and the next partition (`mc_hist`, 256 KB) starts
// at 0x610000, i.e. immediately after it, so an oversized app silently
// overwrites conversation history instead of failing the write.
//
// Two input shapes, deliberately different sources:
//
//   - Merged (Fresh install) image: the partition table is IN the image at
//     flash offset 0x8000 (`esptool merge_bin` writes bootloader @0x0,
//     partition table @0x8000, app @0x10000), so the authoritative table comes
//     from the bytes about to be written. Nothing to trust but the file.
//
//   - App-only (Upgrade) image: a bare app image carries no partition table,
//     and the flasher does not read one off the device, so the `factory`
//     bounds come from the constants below. They MIRROR
//     firmware/partitions.csv and partition-layout.test.mjs parses that CSV
//     and asserts they still agree — drift fails CI rather than silently
//     letting an oversized image through (same mirror-plus-conformance-test
//     pattern as site/provisioner/codec.js).
//
// DOM-free and dependency-free on purpose (plain-`node` test coverage),
// same pattern as site/upgrade-gate.js and site/esp-app-descriptor.js.

/** Flash offset of the partition-table entry array (firmware/partitions.csv layout, bootloader @0x0). */
export const PARTITION_TABLE_FLASH_OFFSET = 0x8000;

/** ESP-IDF caps the partition table at 0xC00 bytes (0x8000..0x8C00, before nvs@0x9000). */
export const PARTITION_TABLE_MAX_LEN = 0xc00;

/**
 * One `esp_partition_info_t` (ESP-IDF v5.2.2, esp_flash_partitions.h):
 * magic(2) type(1) subtype(1) offset(4) size(4) label(16) flags(4) = 32 bytes.
 */
export const PARTITION_ENTRY_SIZE = 32;

/**
 * Each entry STARTS with this magic word (gen_esp32part.py: `MAGIC_BYTES =
 * b'\xAA\x50'`, little-endian u16 0x50AA). The `MD5_PARTITION_BEGIN`
 * terminator entry (0xEB 0xEB …) and the erased 0xFF padding after the table
 * both fail this test, which is what ends the loop.
 */
export const PARTITION_ENTRY_MAGIC = 0x50aa;

/** `esp_partition_type_t` APP. */
export const PARTITION_TYPE_APP = 0x00;

/** `esp_partition_subtype_t` factory app (the one partition the app image is written to). */
export const PARTITION_SUBTYPE_FACTORY = 0x00;

/** `factory` app partition flash offset — mirrors firmware/partitions.csv (guarded by the test). */
export const FACTORY_PARTITION_OFFSET = 0x10000;

/** `factory` app partition size, 6 MiB — mirrors firmware/partitions.csv (guarded by the test). */
export const FACTORY_PARTITION_SIZE = 0x600000;

function hex(offset) {
  return `0x${offset.toString(16)}`;
}

function formatBytes(n) {
  return `${n} bytes (${(n / (1024 * 1024)).toFixed(2)} MiB)`;
}

function readU32Le(bytes, offset) {
  return (
    (bytes[offset] | (bytes[offset + 1] << 8) | (bytes[offset + 2] << 16) | (bytes[offset + 3] << 24)) >>> 0
  );
}

function readU16Le(bytes, offset) {
  return bytes[offset] | (bytes[offset + 1] << 8);
}

/** ASCII label up to the first NUL, capped at the 16-byte field. */
function readLabel(bytes, start) {
  let out = "";
  for (let i = start; i < start + 16; i++) {
    const byte = bytes[i];
    if (byte === 0) {
      break;
    }
    out += String.fromCharCode(byte);
  }
  return out;
}

/**
 * Parse the partition-table entries at `offset` of `bytes`.
 *
 * Returns `{ ok: true, partitions: [{ label, type, subType, offset, size }] }`
 * or `{ ok: false, message }` when no entry carries the magic word (wrong
 * image kind, truncated file, or a corrupted table) — never an empty list
 * treated as "no constraints".
 */
export function readPartitionTable(
  bytes,
  { offset = PARTITION_TABLE_FLASH_OFFSET, maxLength = PARTITION_TABLE_MAX_LEN } = {}
) {
  const imageLength = bytes ? bytes.length : 0;
  const end = Math.min(offset + maxLength, imageLength);
  const partitions = [];

  for (let cursor = offset; cursor + PARTITION_ENTRY_SIZE <= end; cursor += PARTITION_ENTRY_SIZE) {
    if (readU16Le(bytes, cursor) !== PARTITION_ENTRY_MAGIC) {
      break;
    }
    partitions.push({
      type: bytes[cursor + 2],
      subType: bytes[cursor + 3],
      offset: readU32Le(bytes, cursor + 4),
      size: readU32Le(bytes, cursor + 8),
      label: readLabel(bytes, cursor + 12),
    });
  }

  if (partitions.length === 0) {
    return {
      ok: false,
      message: `No ESP partition table (entry magic 0x${PARTITION_ENTRY_MAGIC.toString(16).toUpperCase()}) at ${hex(offset)} in the merged image (${imageLength} bytes). Refusing to write an image whose app partition can't be verified.`,
    };
  }
  return { ok: true, partitions };
}

/** The `factory` app partition (type app, subtype factory) in a parsed table, or null. */
export function findFactoryAppPartition(partitions) {
  return (
    partitions.find(
      (entry) => entry.type === PARTITION_TYPE_APP && entry.subType === PARTITION_SUBTYPE_FACTORY
    ) ?? null
  );
}

/**
 * Refuse when `appSize` does not fit `partitionSize`.
 *
 * `source` names the image the size came from, for the refusal message
 * (e.g. "the merged image's factory-partition app"). Returns
 * `{ ok: true, appSize, partitionSize }` or `{ ok: false, message }`.
 */
export function verifyAppSizeFits(appSize, partitionSize, source) {
  if (!Number.isInteger(appSize) || appSize <= 0) {
    return {
      ok: false,
      message: `${source}: the measured image size (${appSize}) isn't a positive byte count. Refusing to write it.`,
    };
  }
  if (!Number.isInteger(partitionSize) || partitionSize <= 0) {
    return {
      ok: false,
      message: `${source}: couldn't determine the factory partition size (${partitionSize}). Refusing to write an image whose fit can't be verified.`,
    };
  }

  if (appSize > partitionSize) {
    return {
      ok: false,
      message: `${source} is ${formatBytes(appSize)}, but the factory partition it must fit is only ${formatBytes(partitionSize)} — ${formatBytes(appSize - partitionSize)} too big. Refusing to write it: the overflow would land in the next partition (mc_hist, your saved conversation history) instead of the write failing.`,
    };
  }
  return { ok: true, appSize, partitionSize };
}

/**
 * Fresh-install check: parse the partition table out of the merged image,
 * require the `factory` app partition at the expected offset, and verify the
 * app bytes that follow it fit inside that partition.
 *
 * `mergedImage` is the whole merged flash image (the manifest part at offset
 * 0). Returns `{ ok: true, appSize, partitionOffset, partitionSize }` or
 * `{ ok: false, message }`.
 */
export function verifyMergedImageAppFits(mergedImage) {
  const table = readPartitionTable(mergedImage);
  if (!table.ok) {
    return table;
  }

  const factory = findFactoryAppPartition(table.partitions);
  if (!factory) {
    return {
      ok: false,
      message: `The merged image's partition table has no factory app partition (type app, subtype factory) — refusing to write an image whose app partition can't be verified.`,
    };
  }
  if (factory.offset !== FACTORY_PARTITION_OFFSET) {
    return {
      ok: false,
      message: `The merged image's partition table puts its "${factory.label}" app partition at ${hex(factory.offset)}, not the expected ${hex(FACTORY_PARTITION_OFFSET)} — refusing to write at a mismatched offset.`,
    };
  }
  if (mergedImage.length <= factory.offset) {
    return {
      ok: false,
      message: `The merged image is ${formatBytes(mergedImage.length)}, which doesn't even reach its app partition at ${hex(factory.offset)} — refusing to write it.`,
    };
  }

  // A merged image is dense from 0x0 to the end of its last input, and the app
  // is that last input, so everything past the app-partition offset is app.
  const appSize = mergedImage.length - factory.offset;
  const fits = verifyAppSizeFits(
    appSize,
    factory.size,
    `The merged image's app (at ${hex(factory.offset)})`
  );
  if (!fits.ok) {
    return fits;
  }
  return { ok: true, appSize, partitionOffset: factory.offset, partitionSize: factory.size };
}

/**
 * Upgrade check: an app-only image carries no partition table, so compare its
 * whole length against the `factory` size mirrored from
 * firmware/partitions.csv (guarded by the test).
 *
 * Returns `{ ok: true, appSize, partitionSize }` or `{ ok: false, message }`.
 */
export function verifyAppOnlyImageFits(appImage) {
  const appSize = appImage ? appImage.length : 0;
  return verifyAppSizeFits(
    appSize,
    FACTORY_PARTITION_SIZE,
    "The app-only update image"
  );
}
