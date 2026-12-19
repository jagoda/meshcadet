#!/usr/bin/env node
// codec.conformance.test.mjs — asserts codec.js reproduces every golden
// vector emitted by the real Rust codec, byte-for-byte / field-for-field.
//
// This is the CI guard `docs/adr/0007-provisioner-codec.md` promises: codec.js
// is a hand port of `protocol::provisioning` (see that file's header), so
// nothing but this check catches wire-format drift between the two.
//
// Usage:
//   cargo run -q -p xtask --bin gen-prov-golden-vectors > /tmp/golden-vectors.json
//   node site/provisioner/codec.conformance.test.mjs /tmp/golden-vectors.json
//
// The vectors path is OPTIONAL. Given none, this generates them itself by
// invoking the same `cargo run` above — so the natural whole-suite command,
//
//   node --test site/provisioner/*.test.mjs
//
// actually works. Before that fallback existed, this file (which is a plain
// argv-driven script, not a `node:test` module) was picked up by that glob,
// exited 2 on "usage:", and made the whole suite red for a reason that was
// not a real failure — a trap that repeatedly got copied into build-gate
// checklists as a command that could never pass. The fallback fails LOUD if
// cargo isn't available or the generator errors: a missing toolchain must
// never read as a silent pass for a wire-conformance guard.
//
// No runtime dependencies beyond Node's own `node:assert`/`node:fs` — no
// build step, no package.json, matching site/README.md's "no build step, on
// purpose" convention. `.github/workflows/pages-check.yml` runs the two
// explicit commands above (never the fallback) on every PR touching
// `site/provisioner/**` or `protocol/src/{provisioning,history}.rs`.

import { strict as assert } from "node:assert";
import { readFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { dirname, resolve } from "node:path";

import * as codec from "./codec.js";

/// Generate the golden vectors straight from the real Rust codec. Throws
/// (nonzero exit) rather than returning empty if the generator can't run.
function generateVectors() {
  const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
  console.log("codec.conformance: no vectors path given — generating from the Rust codec…");
  return execFileSync(
    "cargo",
    ["run", "-q", "-p", "xtask", "--bin", "gen-prov-golden-vectors"],
    { cwd: repoRoot, encoding: "utf-8", maxBuffer: 64 * 1024 * 1024 }
  );
}

const vectorsPath = process.argv[2];
const vectorsJson = vectorsPath ? readFileSync(vectorsPath, "utf-8") : generateVectors();

const vectors = JSON.parse(vectorsJson);
assert.ok(Array.isArray(vectors) && vectors.length > 0, "golden-vectors.json must be a non-empty array");

let passed = 0;
const failures = [];

function check(name, fn) {
  try {
    fn();
    passed++;
  } catch (err) {
    failures.push({ name, err });
  }
}

// ── Local (non-golden-vector) sanity checks ──────────────────────────────────
//
// These don't need Rust-generated fixtures: CRC-16/ARC's known-answer value
// is a universal property of the algorithm (see docs/adr/0002-provisioning-
// wire-format.md), and find_magic_start's resync behavior is pure JS logic
// mirroring host/src/session.rs (not itself part of protocol::provisioning's
// public API, so it has no Rust golden vectors to derive from).

check("crc16 known-answer for \"123456789\" is 0xBB3D", () => {
  const crc = codec.crc16(new TextEncoder().encode("123456789"));
  assert.equal(crc, 0xbb3d);
});

check("findMagicStart skips ESP-IDF log-noise bytes", () => {
  const logNoise = new TextEncoder().encode("I (1234) boot: UNPROVISIONED\n");
  const frame = codec.encodeFrame(codec.FRAME_RSP_OK);
  const buf = new Uint8Array(logNoise.length + frame.length);
  buf.set(logNoise, 0);
  buf.set(frame, logNoise.length);
  assert.equal(codec.findMagicStart(buf), logNoise.length);
});

check("findMagicStart returns buf.length when no magic candidate exists", () => {
  const buf = new TextEncoder().encode("no magic bytes here at all");
  assert.equal(codec.findMagicStart(buf), buf.length);
});

check("findMagicStart skips a lone first-magic-byte false positive", () => {
  // 'M' (0x4D) followed by something other than 'C' (0x43) must NOT be
  // mistaken for PROV_MAGIC — mirrors host/src/session.rs's own comment on
  // this exact case.
  const buf = new Uint8Array([0x4d, 0x00, 0x4d, 0x43]);
  assert.equal(codec.findMagicStart(buf), 2);
});

check("decodeFrame rejects a truncated buffer", () => {
  assert.throws(() => codec.decodeFrame(new Uint8Array(4)), (err) => err instanceof codec.ProvError && err.kind === "TruncatedFrame");
});

check("decodeFrame rejects bad magic", () => {
  const frame = codec.encodeFrame(codec.FRAME_RSP_OK);
  frame[0] = 0xff;
  assert.throws(() => codec.decodeFrame(frame), (err) => err instanceof codec.ProvError && err.kind === "BadMagic");
});

check("decodeFrame rejects a CRC mismatch", () => {
  const frame = codec.encodeFrame(codec.FRAME_QUERY_STATUS);
  frame[frame.length - 1] ^= 0xff;
  assert.throws(() => codec.decodeFrame(frame), (err) => err instanceof codec.ProvError && err.kind === "CrcMismatch");
});

// Payload-decode error paths beyond frame-level errors — not wire-format
// drift risks (the golden vectors above already pin the byte layout), but a
// real correctness property future provisioner-page code depends on to
// surface actionable errors on a corrupt/malicious payload rather than
// silently mis-parsing one.

check("decodeRspIdentity rejects an over-length name_len", () => {
  // name_len byte (offset 33) claims 33 bytes, one past MAX_NAME_LEN (32).
  const payload = new Uint8Array(34);
  payload[33] = codec.MAX_NAME_LEN + 1;
  assert.throws(
    () => codec.decodeRspIdentity(payload),
    (err) => err instanceof codec.ProvError && err.kind === "NameTooLong",
  );
});

check("encodeUpdateContact omits unnamed fields and refuses an empty update", () => {
  const pk = new Uint8Array(32).fill(0x12);
  const telemetryOnly = codec.encodeUpdateContact(pk, true, undefined);
  assert.equal(telemetryOnly.length, 34);
  assert.equal(telemetryOnly[32], codec.CONTACT_UPDATE_TELEMETRY);
  assert.equal(telemetryOnly[33], 1);
  const nameOnly = codec.encodeUpdateContact(pk, undefined, "Renamed");
  assert.equal(nameOnly[32], codec.CONTACT_UPDATE_NAME);
  assert.equal(nameOnly[33], 7);
  assert.throws(() => codec.encodeUpdateContact(pk, undefined, undefined), /at least one/);
  assert.throws(() => codec.encodeUpdateContact(pk, undefined, "a".repeat(codec.MAX_NAME_LEN + 1)), /at most 32 bytes/);
});

check("encodeUpdateChannel/Room refuse over-length names", () => {
  const id = new Uint8Array(32).fill(0x34);
  assert.throws(() => codec.encodeUpdateChannel(id, "a".repeat(codec.MAX_NAME_LEN + 1)), /at most 32 bytes/);
  assert.throws(() => codec.encodeUpdateRoom(id, "a".repeat(codec.MAX_NAME_LEN + 1)), /at most 32 bytes/);
  assert.equal(codec.encodeUpdateChannel(id, "").length, 33);
  assert.equal(codec.encodeUpdateRoom(id, "").length, 33);
});

check("decodeRspContact rejects an over-length name_len", () => {
  const payload = new Uint8Array(35);
  payload[34] = codec.MAX_NAME_LEN + 1;
  assert.throws(
    () => codec.decodeRspContact(payload),
    (err) => err instanceof codec.ProvError && err.kind === "NameTooLong",
  );
});

check("decodeRspChannel rejects an over-length name_len", () => {
  const payload = new Uint8Array(5);
  payload[4] = codec.MAX_NAME_LEN + 1;
  assert.throws(
    () => codec.decodeRspChannel(payload),
    (err) => err instanceof codec.ProvError && err.kind === "NameTooLong",
  );
});

check("decodeRspRoom rejects a payload shorter than the 39-byte floor", () => {
  assert.throws(
    () => codec.decodeRspRoom(new Uint8Array(38)),
    (err) => err instanceof codec.ProvError && err.kind === "TruncatedPayload",
  );
});

check("decodeRspRoom rejects an over-length out_path_len", () => {
  const payload = new Uint8Array(40);
  payload[38] = codec.MAX_ROOM_PATH_LEN + 1;
  assert.throws(
    () => codec.decodeRspRoom(payload),
    (err) => err instanceof codec.ProvError && err.kind === "PathTooLong",
  );
});

check("decodeRspStatus rejects a payload shorter than the legacy 55-byte floor", () => {
  assert.throws(
    () => codec.decodeRspStatus(new Uint8Array(54)),
    (err) => err instanceof codec.ProvError && err.kind === "TruncatedPayload",
  );
});

check("decodeRspError rejects a msg_len claiming more bytes than are present", () => {
  const payload = new Uint8Array([0, 5, 0x61, 0x62]); // error_code=0, msg_len=5, only 2 bytes of msg follow
  assert.throws(
    () => codec.decodeRspError(payload),
    (err) => err instanceof codec.ProvError && err.kind === "TruncatedPayload",
  );
});

check("decodeRspNotifDefaults rejects a payload shorter than the 2-byte floor", () => {
  for (const len of [0, 1]) {
    assert.throws(
      () => codec.decodeRspNotifDefaults(new Uint8Array(len)),
      (err) => err instanceof codec.ProvError && err.kind === "TruncatedPayload",
      `a ${len}-byte payload must be rejected, never read as { visual: false, audible: false }`
    );
  }
});

check("decodeRspNotifDefaults maps any non-zero flag byte to true", () => {
  assert.deepEqual(codec.decodeRspNotifDefaults(new Uint8Array([2, 0xff])), {
    visual: true,
    audible: true,
  });
  assert.deepEqual(codec.decodeRspNotifDefaults(new Uint8Array([0, 0])), {
    visual: false,
    audible: false,
  });
  // Trailing bytes are tolerated, the same convention every decoder here uses.
  assert.deepEqual(codec.decodeRspNotifDefaults(new Uint8Array([1, 0, 0xaa])), {
    visual: true,
    audible: false,
  });
});

check("decodeRspLock rejects a payload shorter than the 4-byte floor", () => {
  assert.throws(
    () => codec.decodeRspLock(new Uint8Array(3)),
    (err) => err instanceof codec.ProvError && err.kind === "TruncatedPayload",
  );
});

check("decodeRspRegion rejects an over-length name_len byte", () => {
  const payload = new Uint8Array(2);
  payload[0] = codec.REGION_NAME_MAX + 1;
  assert.throws(
    () => codec.decodeRspRegion(payload),
    (err) => err instanceof codec.ProvError && err.kind === "RegionNameInvalid",
  );
});

check("decodeRspRegion rejects a private ('$') or malformed name from the wire", () => {
  for (const bytes of [[0x24, 0x73], [0x62, 0x61, 0x64, 0x20, 0x6e]]) {
    const payload = new Uint8Array(1 + bytes.length);
    payload[0] = bytes.length;
    payload.set(bytes, 1);
    assert.throws(
      () => codec.decodeRspRegion(payload),
      (err) => err instanceof codec.ProvError && err.kind === "RegionNameInvalid",
    );
  }
});

check("decodeRspRegion accepts an empty name (no region configured)", () => {
  assert.deepEqual(codec.decodeRspRegion(new Uint8Array([0])), { name: "", name_len: 0 });
});

check("encodeSetRegion rejects invalid, over-length, and private names (empty is clear)", () => {
  assert.throws(() => codec.encodeSetRegion("bad name"), /invalid region-name byte/);
  assert.throws(() => codec.encodeSetRegion("A".repeat(codec.REGION_NAME_MAX + 1)), /at most 31 bytes/);
  assert.throws(() => codec.encodeSetRegion("$private"), /private/);
  assert.equal(codec.bytesToHex(codec.encodeSetRegion("")), "00");
});

check("encodeSetRegion accepts a public name and preserves a leading '#'", () => {
  assert.equal(codec.bytesToHex(codec.encodeSetRegion("seattle")), "0773656174746c65");
  assert.equal(codec.bytesToHex(codec.encodeSetRegion("#bay-area")), "09236261792d61726561");
  // Empty is the explicit clear command at the codec layer.
  assert.equal(codec.bytesToHex(codec.encodeSetRegion("")), "00");
});

check("encodeSetLockPin rejects a pin that isn't exactly LOCK_PIN_LEN ASCII digits", () => {
  assert.throws(() => codec.encodeSetLockPin("123"), /exactly 4 ASCII digits/);
  assert.throws(() => codec.encodeSetLockPin("12345"), /exactly 4 ASCII digits/);
  assert.throws(() => codec.encodeSetLockPin("12a4"), /exactly 4 ASCII digits/);
  assert.throws(() => codec.encodeSetLockPin(""), /exactly 4 ASCII digits/);
});

check("encodeSetLockPin accepts a well-formed 4-digit pin", () => {
  const payload = codec.encodeSetLockPin("0192");
  assert.equal(codec.bytesToHex(payload), "30313932");
});

check("decodeRspHistoryEntry returns null (not throw) on a truncated payload", () => {
  // Mirrors protocol::history::decode_rsp_history_entry's Option contract —
  // there is no ProvError variant for this codec (it lives outside
  // protocol::provisioning).
  assert.equal(codec.decodeRspHistoryEntry(new Uint8Array(8)), null);
});

check("decodeRspHistoryEntry returns null on an unrecognised msg_type byte", () => {
  const payload = new Uint8Array(9);
  payload[2] = 0xff; // neither HISTORY_MSG_TYPE_DM (0) nor HISTORY_MSG_TYPE_GRP_TXT (1)
  assert.equal(codec.decodeRspHistoryEntry(payload), null);
});

// decodeRspAdvert has no protocol::provisioning ProvError counterpart to
// golden-vector against (see the op's own header comment above) — its two
// error paths mirror Session::query_advert's two anyhow::bail! sites
// (host/src/session.rs) exactly, so they're covered here as plain-Error
// local checks, the same way the other decoders' error paths are above.

check("decodeRspAdvert rejects a payload shorter than the 102-byte structural floor", () => {
  assert.throws(() => codec.decodeRspAdvert(new Uint8Array(101)), /too short/);
});

check("decodeRspAdvert rejects a payload with the wrong header byte", () => {
  const payload = new Uint8Array(102);
  payload[0] = 0x00; // anything other than 0x11 (VER0 | ADVERT<<2 | FLOOD)
  assert.throws(() => codec.decodeRspAdvert(payload), /unexpected header byte/);
});

check("decodeRspAdvert accepts a minimal 102-byte structurally valid payload (empty appdata)", () => {
  const payload = new Uint8Array(102);
  payload[0] = 0x11;
  const card = codec.decodeRspAdvert(payload);
  assert.equal(card.length, 102);
  assert.notEqual(card, payload, "must return a copy, not an alias of the input buffer");
});

check("config chunk encode/decode rejects empty, oversize and truncated payloads", () => {
  assert.throws(() => codec.encodeImportConfigChunk(0, new Uint8Array(0)), /1\.\.128/);
  assert.throws(() => codec.encodeImportConfigChunk(0, new Uint8Array(129)), /1\.\.128/);
  assert.throws(
    () => codec.decodeConfigChunk(new Uint8Array([0, 0, 0])),
    (err) => err instanceof codec.ProvError && err.kind === "ConfigChunkInvalid"
  );
  const payload = codec.encodeImportConfigChunk(0, new Uint8Array([1, 2, 3]));
  assert.equal(payload.length, 6);
  assert.equal(payload[2], 3);
  const decoded = codec.decodeRspConfigChunk(payload);
  assert.equal(decoded.offset, 0);
  assert.equal(decoded.data_len, 3);
  assert.equal(decoded.data.length, codec.MAX_CONFIG_CHUNK_DATA_LEN);
  assert.deepEqual(Array.from(decoded.data.subarray(0, 3)), [1, 2, 3]);
});

check("config frame IDs and error codes match ADR-0020", () => {
  assert.equal(codec.FRAME_EXPORT_CONFIG, 0x73);
  assert.equal(codec.FRAME_IMPORT_CONFIG_BEGIN, 0x74);
  assert.equal(codec.FRAME_IMPORT_CONFIG_CHUNK, 0x75);
  assert.equal(codec.FRAME_IMPORT_CONFIG_COMMIT, 0x76);
  assert.equal(codec.FRAME_IMPORT_CONFIG_ABORT, 0x77);
  assert.equal(codec.FRAME_RSP_CONFIG_CHUNK, 0x91);
  assert.equal(codec.FRAME_RSP_CONFIG_DONE, 0x92);
  assert.equal(codec.ERR_CONFIG_INVALID, 0x0b);
  assert.equal(codec.ERR_CONFIG_SEQUENCE, 0x0c);
  assert.equal(codec.MAX_CONFIG_CHUNK_PAYLOAD_LEN, 131);
});

// ── Golden-vector conformance ─────────────────────────────────────────────────

const ENCODE_OPS = {
  query_status: () => new Uint8Array(0),
  query_contacts: () => new Uint8Array(0),
  query_channels: () => new Uint8Array(0),
  query_rooms: () => new Uint8Array(0),
  query_advert: (p) => codec.encodeQueryAdvert(p.host_unix_time),
  query_lock: () => new Uint8Array(0),
  query_region: () => new Uint8Array(0),
  query_device_info: () => new Uint8Array(0),
  query_notif_defaults: () => new Uint8Array(0),
  set_region: (p) => codec.encodeSetRegion(p.name),
  set_lock_pin: (p) => codec.encodeSetLockPin(p.pin),
  set_lock_config: (p) => codec.encodeSetLockConfig(p.lock_flags, p.lock_timeout_s),
  commit_provisioning: () => new Uint8Array(0),
  export_history: () => new Uint8Array(0),
  clear_history: () => new Uint8Array(0),
  export_config: () => new Uint8Array(0),
  import_config_begin: (p) =>
    codec.encodeImportConfigBegin(p.version, p.total_len, p.crc32),
  import_config_chunk: (p) =>
    codec.encodeImportConfigChunk(p.offset, codec.hexToBytes(p.data)),
  import_config_commit: () => new Uint8Array(0),
  import_config_abort: () => new Uint8Array(0),
  add_contact: (p) => codec.encodeAddContact(codec.hexToBytes(p.pubkey), p.telemetry_enable, p.name),
  del_contact: (p) => codec.encodeDelContact(codec.hexToBytes(p.pubkey)),
  update_contact: (p) => codec.encodeUpdateContact(codec.hexToBytes(p.pubkey), p.telemetry_enable, p.name),
  add_channel: (p) => codec.encodeAddChannel(codec.hexToBytes(p.secret), p.key_len, p.primary, p.name),
  del_channel: (p) => codec.encodeDelChannel(codec.hexToBytes(p.secret)),
  update_channel: (p) => codec.encodeUpdateChannel(codec.hexToBytes(p.secret), p.name),
  add_room: (p) => codec.encodeAddRoom(codec.hexToBytes(p.pubkey), p.guest_password, p.name),
  del_room: (p) => codec.encodeDelRoom(codec.hexToBytes(p.pubkey)),
  update_room: (p) => codec.encodeUpdateRoom(codec.hexToBytes(p.pubkey), p.name),
  set_notif_defaults: (p) => codec.encodeSetNotifDefaults(p.visual, p.audible),
  set_pin: (p) => codec.encodeSetPin(p.pin),
  set_device_name: (p) => codec.encodeSetDeviceName(p.name),
};

const DECODE_OPS = {
  rsp_error: codec.decodeRspError,
  rsp_status: codec.decodeRspStatus,
  rsp_identity: codec.decodeRspIdentity,
  rsp_contact: codec.decodeRspContact,
  rsp_channel: codec.decodeRspChannel,
  rsp_room: codec.decodeRspRoom,
  rsp_history_entry: codec.decodeRspHistoryEntry,
  rsp_advert: codec.decodeRspAdvert,
  rsp_lock: codec.decodeRspLock,
  rsp_region: codec.decodeRspRegion,
  rsp_device_info: codec.decodeRspDeviceInfo,
  rsp_notif_defaults: codec.decodeRspNotifDefaults,
  rsp_config_chunk: codec.decodeRspConfigChunk,
  rsp_config_done: codec.decodeRspConfigDone,
};

// Fields that are raw byte arrays (`Uint8Array`) in codec.js's decoded
// objects but hex strings in the golden vector's `expect` — hex-encode
// before comparing. `decodeRspAdvert` is the one decoder that returns the
// raw bytes directly (not wrapped in a field-object, since the card is
// opaque signed data with no sub-fields `protocol::provisioning` parses) —
// hex-encode it the same way a `Uint8Array` field would be.
function normalizeForCompare(decoded) {
  if (decoded instanceof Uint8Array) {
    return codec.bytesToHex(decoded);
  }
  const out = {};
  for (const [key, value] of Object.entries(decoded)) {
    out[key] = value instanceof Uint8Array ? codec.bytesToHex(value) : value;
  }
  return out;
}

for (const vector of vectors) {
  if (vector.direction === "encode") {
    check(`encode: ${vector.name}`, () => {
      const buildPayload = ENCODE_OPS[vector.op];
      assert.ok(buildPayload, `no ENCODE_OPS entry for op "${vector.op}"`);
      const payload = buildPayload(vector.params);
      assert.equal(codec.bytesToHex(payload), vector.payload_hex, "payload_hex mismatch");
      const frame = codec.encodeFrame(vector.frame_type, payload);
      assert.equal(codec.bytesToHex(frame), vector.frame_hex, "frame_hex mismatch");
    });
    continue;
  }

  // direction === "decode"
  check(`decode: ${vector.name}`, () => {
    const frameBytes = codec.hexToBytes(vector.frame_hex);
    const { frameType, payload } = codec.decodeFrame(frameBytes);
    assert.equal(frameType, vector.frame_type, "frame_type mismatch");
    assert.equal(codec.bytesToHex(payload), vector.payload_hex, "payload_hex mismatch");

    if (vector.op === "frame_only") {
      assert.equal(payload.length, 0, "frame_only vector expected an empty payload");
      return;
    }

    const decodeFn = DECODE_OPS[vector.op];
    assert.ok(decodeFn, `no DECODE_OPS entry for op "${vector.op}"`);
    const decoded = decodeFn(payload);
    assert.ok(decoded !== null, `${vector.op} decode returned null for a well-formed golden payload`);
    assert.deepEqual(normalizeForCompare(decoded), vector.expect, "decoded fields mismatch");
  });
}

// ── Report ────────────────────────────────────────────────────────────────────

if (failures.length > 0) {
  console.error(`codec.conformance: ${failures.length}/${passed + failures.length} check(s) FAILED\n`);
  for (const { name, err } of failures) {
    console.error(`✗ ${name}`);
    console.error(`  ${err.message}\n`);
  }
  process.exit(1);
}

console.log(`codec.conformance: OK — ${passed} check(s) passed (${vectors.length} golden vectors).`);
