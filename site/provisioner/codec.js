// codec.js — pure-JS port of MeshCadet's USB-serial provisioning wire
// protocol (`protocol/src/provisioning.rs`, plus the `FRAME_RSP_HISTORY_ENTRY`
// payload codec in `protocol/src/history.rs`, and `find_magic_start` from
// `host/src/session.rs`).
//
// This is a deliberate hand port, NOT a WASM build of `protocol` (see
// docs/adr/0007-provisioner-codec.md — pure JS keeps the site's "no build
// step, on purpose" convention, site/README.md). A hand port has no compiler
// to catch wire-format drift, so `.github/workflows/pages-check.yml` runs
// `codec.conformance.test.mjs` against golden vectors generated straight from
// the real Rust codec (`xtask --bin gen-prov-golden-vectors`) on every PR
// that touches either side. If you change ANYTHING here, run that check
// locally (see the test file's header) before opening a PR.
//
// Field-naming convention: decoded objects use the SAME snake_case field
// names as the Rust payload structs (e.g. `gps_lat_e7`, `battery_raw_mv`)
// rather than idiomatic-JS camelCase, on purpose — it keeps this file a
// literal, line-searchable mirror of `protocol/src/provisioning.rs` for
// whoever has to eyeball a diff against it later.
//
// No build step: plain ES module, loaded directly by the browser or by
// `node` for the conformance test — no bundler, no TypeScript compile.

// ── Frame layout constants (mirrors provisioning.rs "Constants") ────────────

export const PROV_MAGIC = new Uint8Array([0x4d, 0x43]); // "MC"
export const FRAME_OVERHEAD = 7; // magic(2) + type(1) + len(2) + crc(2)
export const MAX_NAME_LEN = 32;
/** Maximum region-name length (bytes), mirroring `REGION_NAME_MAX` (upstream `RegionEntry::name[31]`). */
export const REGION_NAME_MAX = 31;
export const MAX_PIN_LEN = 16;
export const MAX_ERR_MSG_LEN = 64;
/**
 * Fixed width of the board-slug field in an `RspDeviceInfo` payload (bytes),
 * mirroring `MAX_BOARD_SLUG_LEN`. Zero-padded, so a device-info frame is the
 * same length whatever the board — a future longer slug is a decode-side
 * concern, not a wire change.
 */
export const MAX_BOARD_SLUG_LEN = 16;
/** Total encoded length of an `RspDeviceInfo` payload: `board_len(1) | board(16) | protocol_version(1) | flags(1)`. */
export const RSP_DEVICE_INFO_PAYLOAD_LEN = 1 + MAX_BOARD_SLUG_LEN + 1 + 1;
/** Device-info payload semantics a current device reports (`DEVICE_INFO_PROTOCOL_VERSION`). */
export const DEVICE_INFO_PROTOCOL_VERSION = 1;
/** `flags` bit: the build drives a display panel. */
export const DEVICE_INFO_FLAG_HAS_DISPLAY = 0x01;
/** `flags` bit: text entry is a fitted physical keyboard. */
export const DEVICE_INFO_FLAG_PHYSICAL_KEYBOARD = 0x02;
/** `flags` bit: the expansion kit's buzzer is fitted. */
export const DEVICE_INFO_FLAG_BUZZER = 0x04;
// From protocol::history — shared by FRAME_RSP_HISTORY_ENTRY's payload.
export const MAX_HISTORY_TEXT_LEN = 64;
export const MAX_RSP_HISTORY_ENTRY_PAYLOAD = 73;
// From protocol::advert — the self-advert "biz card" FRAME_RSP_ADVERT carries
// as its whole payload, verbatim (see FRAME_RSP_ADVERT's doc comment below).
export const MAX_ADVERT_CARD_LEN = 134;
// Config-backup transfer (ADR-0020): chunk payload = offset(2 LE)+data_len(1)+data(<=128).
export const MAX_CONFIG_CHUNK_DATA_LEN = 128;
export const CONFIG_CHUNK_HEADER_LEN = 3;
export const MAX_CONFIG_CHUNK_PAYLOAD_LEN = CONFIG_CHUNK_HEADER_LEN + MAX_CONFIG_CHUNK_DATA_LEN;
export const IMPORT_CONFIG_BEGIN_PAYLOAD_LEN = 7;
export const RSP_CONFIG_DONE_PAYLOAD_LEN = 7;
export const ERR_CONFIG_INVALID = 0x0b;
export const ERR_CONFIG_SEQUENCE = 0x0c;

// ── Frame-type constants (mirrors provisioning.rs "Frame type constants") ───

export const FRAME_QUERY_STATUS = 0x01;
export const FRAME_QUERY_CONTACTS = 0x02;
export const FRAME_QUERY_CHANNELS = 0x03;
/**
 * Ask the device to build and return its self-advert "biz card" (see
 * `crate::advert::build_self_advert_card`). Payload: `u32` LE host unix
 * time — the device has no RTC of its own and stamps the card with this
 * value. The device replies `FRAME_RSP_ADVERT`.
 */
export const FRAME_QUERY_ADVERT = 0x04;
/**
 * Query the device's configured room-server contacts (streamed enumeration).
 * The device replies with N x `FRAME_RSP_ROOM` then `FRAME_RSP_ROOMS_DONE`,
 * mirroring `FRAME_QUERY_CONTACTS`/`FRAME_QUERY_CHANNELS`.
 */
export const FRAME_QUERY_ROOMS = 0x05;
/**
 * Query the device's current screen-lock configuration and PIN-set state.
 * Payload: empty. The device replies `FRAME_RSP_LOCK`. Deliberately a
 * dedicated query/response pair rather than folding lock state into
 * `FRAME_QUERY_STATUS`/`decodeRspStatus` — that payload stays frozen.
 */
export const FRAME_QUERY_LOCK = 0x06;

/**
 * Query the device's configured MeshCore region name. Payload: empty. The
 * device replies `FRAME_RSP_REGION` (empty name = no region configured).
 * Dedicated pair rather than a field on `RSP_STATUS`, mirroring
 * `FRAME_QUERY_LOCK`.
 */
export const FRAME_QUERY_REGION = 0x07;
/**
 * Query the device's compile-time board identity. Payload: empty. Both
 * firmware servers reply `FRAME_RSP_DEVICE_INFO`.
 *
 * OPTIONAL frame: firmware that predates it answers silence once provisioned
 * (`admin_server`'s unknown-frame arm emits no reply), so callers must probe
 * with a short budget and degrade to "unknown" rather than treating silence
 * as a failed session — see `session.js`'s `queryDeviceInfo()`.
 */
export const FRAME_QUERY_DEVICE_INFO = 0x08;
/**
 * Query the device's CURRENT notification defaults (`visual` + `audible`).
 * Payload: empty. The device replies `FRAME_RSP_NOTIF_DEFAULTS`.
 *
 * Read-back counterpart to `FRAME_SET_NOTIF_DEFAULTS` (which was write-only),
 * carrying the SAME `visual(1) | audible(1)` payload — one encoding, both
 * directions. Code `0x09` is the next free command code (the query block runs
 * `0x01..=0x08`; the next command after is `0x10`).
 *
 * OPTIONAL frame, like `FRAME_QUERY_DEVICE_INFO`: firmware that predates it
 * answers silence once provisioned, so callers must probe with a short budget
 * and degrade to "unknown" — never render silence as "both flags are off".
 * See `session.js`'s `queryNotifDefaults()`.
 */
export const FRAME_QUERY_NOTIF_DEFAULTS = 0x09;

export const FRAME_ADD_CONTACT = 0x10;
export const FRAME_DEL_CONTACT = 0x11;
/**
 * Update an existing contact in place, keyed by pubkey. Payload:
 * `pubkey(32) | update_flags(1) | [telemetry(1)] | [name_len(1) | name(N)]`
 * where `update_flags` selects any combination of `CONTACT_UPDATE_TELEMETRY`
 * and `CONTACT_UPDATE_NAME`; unselected fields are preserved. Mirrors
 * `protocol::provisioning::FRAME_UPDATE_CONTACT`.
 */
export const FRAME_UPDATE_CONTACT = 0x12;
/** `update_flags` bit: apply the telemetry byte. */
export const CONTACT_UPDATE_TELEMETRY = 0x01;
/** `update_flags` bit: apply the length-prefixed display name (empty clears). */
export const CONTACT_UPDATE_NAME = 0x02;

export const FRAME_ADD_CHANNEL = 0x20;
export const FRAME_DEL_CHANNEL = 0x21;
/**
 * Add (or replace) a room-server contact: a contact entry with
 * `role == ROLE_ROOM` plus its guest password. Numbered to continue the
 * `ADD_CHANNEL`/`DEL_CHANNEL` add/del-entity sequence — see
 * `protocol::provisioning::FRAME_ADD_ROOM`'s doc comment.
 */
export const FRAME_ADD_ROOM = 0x22;
/** Delete a room-server contact (its contact entry AND room extras) by pubkey. */
export const FRAME_DEL_ROOM = 0x23;
/**
 * Rename an existing channel in place by full 32-byte secret. Payload:
 * `secret(32) | name_len(1) | name(N)` — empty name clears; key/key_len/default
 * flag preserved. Mirrors `protocol::provisioning::FRAME_UPDATE_CHANNEL`.
 */
export const FRAME_UPDATE_CHANNEL = 0x24;
/**
 * Rename an existing room-server contact in place by pubkey. Payload:
 * `pubkey(32) | name_len(1) | name(N)` — empty name clears; role, guest
 * password, and room extras preserved. Mirrors
 * `protocol::provisioning::FRAME_UPDATE_ROOM`.
 */
export const FRAME_UPDATE_ROOM = 0x25;

/** Max room guest-password length this codec will encode (NUL byte included on the Rust side). */
export const MAX_ROOM_PASSWORD_LEN = 16;
/** Max learned mesh-route path length carried in an `RspRoom` payload. */
export const MAX_ROOM_PATH_LEN = 64;

export const FRAME_SET_NOTIF_DEFAULTS = 0x40;

export const FRAME_SET_PIN = 0x50;
export const FRAME_SET_DEVICE_NAME = 0x51;
/**
 * Set the screen-lock PIN. Payload: a fixed `LOCK_PIN_LEN`-byte ASCII-digit
 * PIN, distinct from the admin PIN (`FRAME_SET_PIN`). Rejected at the
 * device's decode path if the payload is not exactly `LOCK_PIN_LEN` bytes or
 * contains any non-ASCII-digit byte — 4-digit enforcement is a decode-path
 * invariant, not a UI-layer check (mirrored client-side in
 * `validation.js`, never a substitute for it).
 */
export const FRAME_SET_LOCK_PIN = 0x52;
/**
 * Set the screen-lock enable flag(s) and idle timeout. Payload:
 * `lock_flags(1) | lock_timeout_s(2 LE)`. `RSP_OK` for this frame means
 * "accepted and forwarded", not "persisted" — persistence completes
 * asynchronously on the device's UI thread.
 */
export const FRAME_SET_LOCK_CONFIG = 0x53;

/**
 * Set (or clear) the device's MeshCore region name. Payload:
 * `name_len(1) | name(name_len)`; empty clears. The name is validated against
 * upstream `RegionMap`'s character rules; a leading `$` (private region) is
 * rejected because upstream has no private-keystore implementation. Region
 * scoping is provisioner/CLI-only by design — no on-device control.
 */
export const FRAME_SET_REGION = 0x54;

export const FRAME_COMMIT_PROVISIONING = 0x70;
export const FRAME_EXPORT_HISTORY = 0x71;
export const FRAME_CLEAR_HISTORY = 0x72;
/**
 * Export the complete logical config as canonical `.mcbk` bytes, streamed as
 * `FRAME_RSP_CONFIG_CHUNK` frames then `FRAME_RSP_CONFIG_DONE`. Payload:
 * empty. Read-only/idempotent. Identity seed/private key and message history
 * are excluded. See ADR-0020.
 */
export const FRAME_EXPORT_CONFIG = 0x73;
/** Import BEGIN: `version(1) | total_len(2 LE) | crc32(4 LE)`. */
export const FRAME_IMPORT_CONFIG_BEGIN = 0x74;
/**
 * Import CHUNK: `offset(2 LE) | data_len(1) | data(<=128)`, max 131 bytes.
 * Contiguous from 0; exact retries of staged bytes are idempotent.
 */
export const FRAME_IMPORT_CONFIG_CHUNK = 0x75;
/** Import COMMIT (empty): validate + journal + reboot to apply atomically. */
export const FRAME_IMPORT_CONFIG_COMMIT = 0x76;
/** Import ABORT (empty): clear staging/session (idempotent). */
export const FRAME_IMPORT_CONFIG_ABORT = 0x77;

export const FRAME_RSP_OK = 0x80;
export const FRAME_RSP_ERROR = 0x81;
export const FRAME_RSP_STATUS = 0x82;
export const FRAME_RSP_IDENTITY = 0x83;
export const FRAME_RSP_HISTORY_ENTRY = 0x84;
export const FRAME_RSP_HISTORY_DONE = 0x85;
export const FRAME_RSP_CONTACT = 0x86;
export const FRAME_RSP_CONTACTS_DONE = 0x87;
export const FRAME_RSP_CHANNEL = 0x88;
export const FRAME_RSP_CHANNELS_DONE = 0x89;
/**
 * Response: answer to `FRAME_QUERY_ADVERT`. Payload: the raw self-advert
 * card bytes, verbatim. The frame's own 2-byte `payload_len` already carries
 * the card length, so there is deliberately no inner length field — decode
 * with `decodeFrame` and validate/pass through the whole payload with
 * `decodeRspAdvert`.
 */
export const FRAME_RSP_ADVERT = 0x8a;
/**
 * Response: one room-server contact in a streamed room enumeration (answer
 * to `FRAME_QUERY_ROOMS`). The guest password is deliberately NOT echoed
 * back — same precedent as `FRAME_RSP_CHANNEL` not echoing the channel
 * secret.
 */
export const FRAME_RSP_ROOM = 0x8b;
/** Response: terminal frame of a room enumeration stream (no payload). */
export const FRAME_RSP_ROOMS_DONE = 0x8c;
/**
 * Response: answer to `FRAME_QUERY_LOCK`. Payload: `lock_flags(1) |
 * lock_timeout_s(2 LE) | pin_set(1)`. The PIN itself is deliberately NOT
 * echoed back — same precedent as `FRAME_RSP_ROOM` not echoing the guest
 * password — only whether one is currently set.
 */
export const FRAME_RSP_LOCK = 0x8d;

/**
 * Response: answer to `FRAME_QUERY_REGION`. Payload:
 * `name_len(1) | name(name_len)`; empty means no region configured. Never
 * echoes a derived key.
 */
export const FRAME_RSP_REGION = 0x8e;

/**
 * Response: answer to `FRAME_QUERY_DEVICE_INFO`. Payload: `board_len(1) |
 * board(16) | protocol_version(1) | flags(1)` — always
 * `RSP_DEVICE_INFO_PAYLOAD_LEN` (19) bytes, with `board` zero-padded past
 * `board_len`. The board slug is the SAME string the image carries in
 * `esp_app_desc.version` (the web flasher's per-board identity). Unknown
 * `flags` bits and unknown `protocol_version` values are returned verbatim,
 * never rejected.
 */
export const FRAME_RSP_DEVICE_INFO = 0x8f;

/**
 * Response: answer to `FRAME_QUERY_NOTIF_DEFAULTS`. Payload:
 * `visual(1) | audible(1)` — byte-for-byte the same layout
 * `FRAME_SET_NOTIF_DEFAULTS` carries (one struct, both directions). Code
 * `0x90` is the next free response code (the response block runs
 * `0x80..=0x8f`).
 */
export const FRAME_RSP_NOTIF_DEFAULTS = 0x90;
/**
 * Response: one chunk of a streamed config export. Payload:
 * `offset(2 LE) | data_len(1) | data(data_len)` — same layout as
 * `FRAME_IMPORT_CONFIG_CHUNK`, max 131 bytes. Contains secret material; never
 * log/print raw payloads.
 */
export const FRAME_RSP_CONFIG_CHUNK = 0x91;
/**
 * Response: terminal frame of a config export. Payload:
 * `total_len(2 LE) | crc32(4 LE) | version(1)`.
 */
export const FRAME_RSP_CONFIG_DONE = 0x92;

// ── Screen-lock constants (mirrors provisioning.rs's "Screen-lock
//    constants") ────────────────────────────────────────────────────────────

/**
 * Fixed length of the lock PIN, in ASCII-digit bytes. Unlike `MAX_PIN_LEN`
 * (the admin PIN's variable-length ceiling), the lock PIN is always exactly
 * this many digits.
 */
export const LOCK_PIN_LEN = 4;

/** `lock_flags` bit 0 — the lock enable/disable toggle. */
export const LOCK_SCREEN_ENABLE = 0x01;
/**
 * `lock_flags` bit 1 — provisioner-forbids-on-device-disable. Defined and
 * documented as reserved; behaviour is NOT shipped by this campaign — see
 * `protocol::provisioning::LOCK_NO_DEVICE_DISABLE`'s doc comment.
 */
export const LOCK_NO_DEVICE_DISABLE = 0x02;

/** Minimum accepted `lock_timeout_s` (seconds of idle time before the lock trips). */
export const LOCK_TIMEOUT_MIN_S = 15;
/** Maximum accepted `lock_timeout_s`. */
export const LOCK_TIMEOUT_MAX_S = 3600;
/** Default `lock_timeout_s` (5 minutes). */
export const LOCK_TIMEOUT_DEFAULT_S = 300;

// `protocol::history::HistoryMsgType`.
export const HISTORY_MSG_TYPE_DM = 0;
export const HISTORY_MSG_TYPE_GRP_TXT = 1;

// ── Errors ────────────────────────────────────────────────────────────────────

/**
 * Mirrors `protocol::provisioning::ProvError`'s variants (as `.kind`):
 * `TruncatedFrame`, `BadMagic`, `CrcMismatch`, `TruncatedPayload`,
 * `NameTooLong`, `PinTooLong`, `PasswordTooLong`, `PathTooLong`,
 * `LockPinInvalid`, `RegionNameInvalid`.
 */
export class ProvError extends Error {
  constructor(kind) {
    super(kind);
    this.name = "ProvError";
    this.kind = kind;
  }
}

// ── Hex helpers ───────────────────────────────────────────────────────────────
//
// Not present in the Rust codec (which takes/returns raw byte arrays) but
// needed on the JS side: pubkeys/secrets arrive from `<input>` fields or
// `crypto.getRandomValues` as hex, and get displayed back as hex.

export function bytesToHex(bytes) {
  let out = "";
  for (let i = 0; i < bytes.length; i++) {
    out += bytes[i].toString(16).padStart(2, "0");
  }
  return out;
}

export function hexToBytes(hexStr) {
  const clean = hexStr.trim();
  if (clean.length % 2 !== 0) {
    throw new Error(`hexToBytes: odd-length hex string (${clean.length} chars)`);
  }
  const out = new Uint8Array(clean.length / 2);
  for (let i = 0; i < out.length; i++) {
    const byteHex = clean.slice(i * 2, i * 2 + 2);
    const value = Number.parseInt(byteHex, 16);
    if (Number.isNaN(value)) {
      throw new Error(`hexToBytes: invalid hex byte "${byteHex}"`);
    }
    out[i] = value;
  }
  return out;
}

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder("utf-8", { fatal: false });
// Strict twin used where a lossy replacement character would be a protocol
// error rather than a display choice (the device-info board slug — see
// `decodeRspDeviceInfo`, which mirrors Rust's `BoardSlugInvalid` rejection).
const strictTextDecoder = new TextDecoder("utf-8", { fatal: true });

function encodeUtf8(str) {
  return textEncoder.encode(str ?? "");
}

function decodeUtf8(bytes) {
  return textDecoder.decode(bytes);
}

// ── CRC-16/ARC (mirrors provisioning.rs's private `crc16`) ──────────────────
//
// Polynomial 0x8005, reflected; init 0x0000; no final XOR. Known-answer:
// crc16(utf8("123456789")) === 0xBB3D (see docs/adr/0002-provisioning-wire-
// format.md and this file's own conformance test).

export function crc16(bytes) {
  let crc = 0;
  for (let i = 0; i < bytes.length; i++) {
    crc ^= bytes[i];
    for (let bit = 0; bit < 8; bit++) {
      if (crc & 1) {
        crc = (crc >>> 1) ^ 0xa001;
      } else {
        crc = crc >>> 1;
      }
    }
  }
  return crc & 0xffff;
}

// ── Frame-level encode/decode (mirrors provisioning.rs's "Frame-level
//    encode / decode") ───────────────────────────────────────────────────────

/**
 * Encode a provisioning frame. `payload` defaults to an empty buffer for the
 * many frame types with no payload (QUERY_STATUS, COMMIT_PROVISIONING, ...).
 * Returns the full frame as a fresh `Uint8Array`.
 */
export function encodeFrame(frameType, payload = new Uint8Array(0)) {
  const plen = payload.length;
  const out = new Uint8Array(FRAME_OVERHEAD + plen);
  out[0] = PROV_MAGIC[0];
  out[1] = PROV_MAGIC[1];
  out[2] = frameType;
  out[3] = plen & 0xff;
  out[4] = (plen >>> 8) & 0xff;
  out.set(payload, 5);
  const crc = crc16(out.subarray(0, 5 + plen));
  out[5 + plen] = crc & 0xff;
  out[5 + plen + 1] = (crc >>> 8) & 0xff;
  return out;
}

/**
 * Decode a provisioning frame from `buf` (a `Uint8Array`).
 *
 * Returns `{ frameType, payload }` where `payload` is a zero-copy subarray
 * of `buf`. Throws `ProvError` on `BadMagic` / `TruncatedFrame` /
 * `CrcMismatch`, exactly mirroring `decode_frame`'s error precedence.
 */
export function decodeFrame(buf) {
  if (buf.length < FRAME_OVERHEAD) {
    throw new ProvError("TruncatedFrame");
  }
  if (buf[0] !== PROV_MAGIC[0] || buf[1] !== PROV_MAGIC[1]) {
    throw new ProvError("BadMagic");
  }
  const frameType = buf[2];
  const plen = buf[3] | (buf[4] << 8);
  const total = FRAME_OVERHEAD + plen;
  if (buf.length < total) {
    throw new ProvError("TruncatedFrame");
  }
  const crcExpected = buf[5 + plen] | (buf[5 + plen + 1] << 8);
  const crcActual = crc16(buf.subarray(0, 5 + plen));
  if (crcActual !== crcExpected) {
    throw new ProvError("CrcMismatch");
  }
  return { frameType, payload: buf.subarray(5, 5 + plen) };
}

// ── Frame synchronisation (mirrors `find_magic_start` in
//    `host/src/session.rs` / `firmware/src/provisioning_server.rs`) ─────────

/**
 * Return the index of the first byte in `buf` that could be the start of a
 * `PROV_MAGIC` sequence, or `buf.length` if no candidate is found. Used to
 * resync past ESP-IDF log-noise bytes interleaved with binary frames on the
 * same USB-serial stream, exactly as the host CLI does.
 */
export function findMagicStart(buf) {
  const m0 = PROV_MAGIC[0];
  const m1 = PROV_MAGIC[1];
  for (let i = 0; i < buf.length; i++) {
    if (buf[i] === m0) {
      if (i + 1 < buf.length) {
        if (buf[i + 1] === m1) {
          return i;
        }
        // m0 not followed by m1 — keep scanning.
      } else {
        // m0 at the end of the buffer — can't confirm or deny yet; preserve
        // it for the next recv iteration.
        return i;
      }
    }
  }
  return buf.length; // No magic candidate found — discard the entire buffer.
}

// ── Payload encode functions (host -> device commands) ──────────────────────
//
// Mirrors provisioning.rs's "Payload encode functions": every encoder
// silently truncates an over-length name/pin to its MAX_*_LEN (matching
// Rust's `.min(MAX_..._LEN)`) rather than throwing — truncation is a
// decode-time-detectable data-loss condition, not an encode-time error, in
// the Rust codec, so this mirrors that exactly.
//
// Exception: `encodeSetLockPin`. Its Rust counterpart (`encode_set_lock_pin`)
// takes a fixed-size `[u8; LOCK_PIN_LEN]`, not a `.min()`-truncated slice —
// there is no "over-length" case to silently truncate, by construction. The
// JS mirror throws instead, on purpose (see that function's own doc
// comment): `encode_set_pin` accepting 16 arbitrary bytes is precisely the
// shape the lock PIN's wire contract does not repeat, in either language.

/** Wire layout: `pubkey(32) | telemetry_enable(1) | name_len(1) | name(name_len)` */
export function encodeAddContact(pubkey, telemetryEnable, name) {
  const nameBytes = encodeUtf8(name).subarray(0, MAX_NAME_LEN);
  const out = new Uint8Array(34 + nameBytes.length);
  out.set(pubkey.subarray(0, 32), 0);
  out[32] = telemetryEnable ? 1 : 0;
  out[33] = nameBytes.length;
  out.set(nameBytes, 34);
  return out;
}

/**
 * Encode an `UpdateContact` payload. `telemetryEnable` and `name` are
 * independent optional fields: `undefined`/`null` omits that field (device
 * preserves it), while an empty `name` string is present and clears the
 * stored display name. At least one field must be provided.
 *
 * Wire layout: `pubkey(32) | update_flags(1) | [telemetry(1)] |
 * [name_len(1) | name(name_len)]`. Unlike `encodeAddContact`, an over-length
 * name throws rather than truncating — the Rust update encoder/decoder rejects
 * it, so the browser must refuse instead of silently sending a different name.
 */
export function encodeUpdateContact(pubkey, telemetryEnable, name) {
  const hasTelemetry = telemetryEnable !== undefined && telemetryEnable !== null;
  const hasName = name !== undefined && name !== null;
  if (!hasTelemetry && !hasName) {
    throw new Error("encodeUpdateContact: at least one of telemetryEnable or name must be provided");
  }
  let flags = 0;
  let nameBytes = null;
  if (hasTelemetry) flags |= CONTACT_UPDATE_TELEMETRY;
  if (hasName) {
    nameBytes = encodeUtf8(name);
    if (nameBytes.length > MAX_NAME_LEN) {
      throw new Error(
        `encodeUpdateContact: contact name must be at most ${MAX_NAME_LEN} bytes (UTF-8); got ${nameBytes.length} bytes`
      );
    }
    flags |= CONTACT_UPDATE_NAME;
  }
  const out = new Uint8Array(33 + (hasTelemetry ? 1 : 0) + (hasName ? 1 + nameBytes.length : 0));
  out.set(pubkey.subarray(0, 32), 0);
  out[32] = flags;
  let off = 33;
  if (hasTelemetry) {
    out[off] = telemetryEnable ? 1 : 0;
    off += 1;
  }
  if (hasName) {
    out[off] = nameBytes.length;
    off += 1;
    out.set(nameBytes, off);
  }
  return out;
}

/**
 * Encode a `QueryAdvert` payload. Wire layout: `host_unix_time(4 LE)`.
 * `hostUnixTime` is the BROWSER's current wall-clock unix time (seconds) —
 * the device has no RTC of its own and stamps the returned card with this
 * value; see `Session::query_advert` (`host/src/session.rs`), which sends
 * the same field from the host's clock.
 */
export function encodeQueryAdvert(hostUnixTime) {
  const out = new Uint8Array(4);
  new DataView(out.buffer).setUint32(0, hostUnixTime >>> 0, true);
  return out;
}

/** Wire layout: `pubkey(32)` */
export function encodeDelContact(pubkey) {
  return pubkey.slice(0, 32);
}

/** Wire layout: `secret(32) | key_len(1) | primary(1) | name_len(1) | name(name_len)` */
export function encodeAddChannel(secret, keyLen, primary, name) {
  const nameBytes = encodeUtf8(name).subarray(0, MAX_NAME_LEN);
  const out = new Uint8Array(35 + nameBytes.length);
  out.set(secret.subarray(0, 32), 0);
  out[32] = keyLen;
  out[33] = primary ? 1 : 0;
  out[34] = nameBytes.length;
  out.set(nameBytes, 35);
  return out;
}

/** Wire layout: `secret(32)` */
export function encodeDelChannel(secret) {
  return secret.slice(0, 32);
}

/**
 * Encode an `UpdateChannel` payload. Wire layout:
 * `secret(32) | name_len(1) | name(name_len)` — empty name clears; the key,
 * key_len, and default flag are preserved. Over-length names throw (mirrors
 * the Rust update encoder/decoder's byte check).
 */
export function encodeUpdateChannel(secret, name) {
  const nameBytes = encodeUtf8(name ?? "");
  if (nameBytes.length > MAX_NAME_LEN) {
    throw new Error(
      `encodeUpdateChannel: channel name must be at most ${MAX_NAME_LEN} bytes (UTF-8); got ${nameBytes.length} bytes`
    );
  }
  const out = new Uint8Array(33 + nameBytes.length);
  out.set(secret.subarray(0, 32), 0);
  out[32] = nameBytes.length;
  out.set(nameBytes, 33);
  return out;
}

/** Wire layout: `pubkey(32) | guest_password_len(1) | guest_password(N) | name_len(1) | name(M)` */
export function encodeAddRoom(pubkey, guestPassword, name) {
  const pwBytes = encodeUtf8(guestPassword).subarray(0, MAX_ROOM_PASSWORD_LEN);
  const nameBytes = encodeUtf8(name).subarray(0, MAX_NAME_LEN);
  const out = new Uint8Array(34 + pwBytes.length + nameBytes.length);
  out.set(pubkey.subarray(0, 32), 0);
  out[32] = pwBytes.length;
  out.set(pwBytes, 33);
  out[33 + pwBytes.length] = nameBytes.length;
  out.set(nameBytes, 34 + pwBytes.length);
  return out;
}

/** Wire layout: `pubkey(32)` — identical shape to `encodeDelContact`. */
export function encodeDelRoom(pubkey) {
  return encodeDelContact(pubkey);
}

/**
 * Encode an `UpdateRoom` payload. Wire layout:
 * `pubkey(32) | name_len(1) | name(name_len)` — empty name clears; role,
 * guest password, and learned room extras are preserved. Over-length names
 * throw (mirrors the Rust update encoder/decoder's byte check).
 */
export function encodeUpdateRoom(pubkey, name) {
  const nameBytes = encodeUtf8(name ?? "");
  if (nameBytes.length > MAX_NAME_LEN) {
    throw new Error(
      `encodeUpdateRoom: room name must be at most ${MAX_NAME_LEN} bytes (UTF-8); got ${nameBytes.length} bytes`
    );
  }
  const out = new Uint8Array(33 + nameBytes.length);
  out.set(pubkey.subarray(0, 32), 0);
  out[32] = nameBytes.length;
  out.set(nameBytes, 33);
  return out;
}

/** Wire layout: `visual(1) | audible(1)` */
export function encodeSetNotifDefaults(visual, audible) {
  return new Uint8Array([visual ? 1 : 0, audible ? 1 : 0]);
}

/** Wire layout: `pin_len(1) | pin(pin_len)` */
export function encodeSetPin(pin) {
  const pinBytes = encodeUtf8(pin).subarray(0, MAX_PIN_LEN);
  const out = new Uint8Array(1 + pinBytes.length);
  out[0] = pinBytes.length;
  out.set(pinBytes, 1);
  return out;
}

/** Wire layout: `name_len(1) | name(name_len)` */
export function encodeSetDeviceName(name) {
  const nameBytes = encodeUtf8(name).subarray(0, MAX_NAME_LEN);
  const out = new Uint8Array(1 + nameBytes.length);
  out[0] = nameBytes.length;
  out.set(nameBytes, 1);
  return out;
}

/**
 * Encode a `SetLockPin` payload. Wire layout: `pin(LOCK_PIN_LEN)` — always
 * exactly `LOCK_PIN_LEN` bytes, no length prefix (mirrors
 * `encode_set_lock_pin`'s fixed-size `[u8; LOCK_PIN_LEN]` signature).
 *
 * Unlike `encodeSetPin` (which silently truncates an over-length PIN to
 * `MAX_PIN_LEN`), this does not silently accept an arbitrary-length input:
 * `pin` must already be exactly `LOCK_PIN_LEN` ASCII digits (validated
 * client-side by `validation.js` before this is ever called, mirroring the
 * decode-path rejection that is the actual enforcement point). Throws a
 * plain `Error` — not `ProvError`, since this is an encode-time caller
 * contract, not a wire-decode outcome — if that invariant is violated.
 */
export function encodeSetLockPin(pin) {
  const pinBytes = encodeUtf8(pin);
  if (pinBytes.length !== LOCK_PIN_LEN || !/^[0-9]+$/.test(pin)) {
    throw new Error(
      `encodeSetLockPin: pin must be exactly ${LOCK_PIN_LEN} ASCII digits, got ${JSON.stringify(pin)}`
    );
  }
  return pinBytes;
}

/** Wire layout: `lock_flags(1) | lock_timeout_s(2 LE)` */
export function encodeSetLockConfig(lockFlags, lockTimeoutS) {
  const out = new Uint8Array(3);
  out[0] = lockFlags & 0xff;
  new DataView(out.buffer).setUint16(1, lockTimeoutS & 0xffff, true);
  return out;
}

/**
 * `true` if `byte` is accepted by upstream `RegionMap::is_name_char`.
 * Byte-for-byte mirror: `-`, `$`, `#`, ASCII digits, or any byte `>= 'A'`
 * (which deliberately admits lowercase and UTF-8 bytes >= 0x80).
 */
export function isRegionNameByte(byte) {
  return byte === 0x2d || byte === 0x24 || byte === 0x23 || (byte >= 0x30 && byte <= 0x39) || byte >= 0x41;
}

function assertValidRegionName(nameBytes) {
  if (nameBytes.length === 0) {
    throw new Error("encodeSetRegion: region name must not be empty (use clearRegion to clear)");
  }
  if (nameBytes.length > REGION_NAME_MAX) {
    throw new Error(`encodeSetRegion: region name must be at most ${REGION_NAME_MAX} bytes; got ${nameBytes.length}`);
  }
  if (nameBytes[0] === 0x24) {
    throw new Error("encodeSetRegion: private ('$') regions are not supported");
  }
  for (let i = 0; i < nameBytes.length; i++) {
    if (!isRegionNameByte(nameBytes[i])) {
      throw new Error(`encodeSetRegion: invalid region-name byte 0x${nameBytes[i].toString(16)} at index ${i}`);
    }
  }
}

/**
 * Encode a `SetRegion` payload. Wire layout: `name_len(1) | name(name_len)`.
 * An empty name is the explicit clear command and is accepted. Unlike
 * `encodeSetDeviceName` (which silently truncates), a non-empty name is
 * validated and throws rather than truncating: a silently shortened region
 * name would scope traffic to the wrong region.
 */
export function encodeSetRegion(name) {
  const nameBytes = encodeUtf8(name);
  if (nameBytes.length > 0) {
    assertValidRegionName(nameBytes);
  }
  const out = new Uint8Array(1 + nameBytes.length);
  out[0] = nameBytes.length;
  out.set(nameBytes, 1);
  return out;
}

/** Encode an `ImportConfigBegin` payload. Wire layout: `version(1) | total_len(2 LE) | crc32(4 LE)`. */
export function encodeImportConfigBegin(version, totalLen, crc32) {
  const out = new Uint8Array(IMPORT_CONFIG_BEGIN_PAYLOAD_LEN);
  out[0] = version & 0xff;
  const view = new DataView(out.buffer);
  view.setUint16(1, totalLen & 0xffff, true);
  view.setUint32(3, crc32 >>> 0, true);
  return out;
}

/**
 * Encode a config chunk payload (`FRAME_IMPORT_CONFIG_CHUNK` / response
 * `FRAME_RSP_CONFIG_CHUNK`): `offset(2 LE) | data_len(1) | data(data_len)`.
 * Rejects empty or >128-byte chunks rather than truncating.
 */
export function encodeImportConfigChunk(offset, data) {
  if (!(data instanceof Uint8Array)) {
    data = new Uint8Array(data);
  }
  if (data.length === 0 || data.length > MAX_CONFIG_CHUNK_DATA_LEN) {
    throw new Error(`encodeImportConfigChunk: chunk must be 1..${MAX_CONFIG_CHUNK_DATA_LEN} bytes; got ${data.length}`);
  }
  const out = new Uint8Array(CONFIG_CHUNK_HEADER_LEN + data.length);
  new DataView(out.buffer).setUint16(0, offset & 0xffff, true);
  out[2] = data.length;
  out.set(data, 3);
  return out;
}

/** Same layout/limits as encodeImportConfigChunk. */
export function encodeRspConfigChunk(offset, data) {
  return encodeImportConfigChunk(offset, data);
}

/** Encode a `RspConfigDone` payload: `total_len(2 LE) | crc32(4 LE) | version(1)`. */
export function encodeRspConfigDone(totalLen, crc32, version) {
  const out = new Uint8Array(RSP_CONFIG_DONE_PAYLOAD_LEN);
  const view = new DataView(out.buffer);
  view.setUint16(0, totalLen & 0xffff, true);
  view.setUint32(2, crc32 >>> 0, true);
  out[6] = version & 0xff;
  return out;
}

// ── Payload decode functions (device -> host responses) ─────────────────────
//
// Mirrors provisioning.rs's "Payload decode functions" byte-for-byte,
// including field order and error precedence.

function requireLen(payload, min) {
  if (payload.length < min) {
    throw new ProvError("TruncatedPayload");
  }
}

/**
 * Decode an `RspNotifDefaults` payload (answer to
 * `FRAME_QUERY_NOTIF_DEFAULTS`). Wire layout: `visual(1) | audible(1)` —
 * identical to the `SetNotifDefaults` payload, so a pair encoded by
 * `encodeSetNotifDefaults` decodes through this (and vice versa) by
 * construction.
 *
 * A truncated payload is a `TruncatedPayload` error, never a silent
 * `{ visual: false, audible: false }`: "the device says both are off" and
 * "the device's answer was unreadable" are different facts, and only the
 * caller (see `notif-defaults.js`) can decide how to present the second.
 */
export function decodeRspNotifDefaults(payload) {
  requireLen(payload, 2);
  return {
    visual: payload[0] !== 0,
    audible: payload[1] !== 0,
  };
}

/**
 * Decode an `RspLock` payload. Wire layout: `lock_flags(1) |
 * lock_timeout_s(2 LE) | pin_set(1)`. The PIN is never part of this
 * payload — see `FRAME_RSP_LOCK`'s doc comment.
 */
export function decodeRspLock(payload) {
  requireLen(payload, 4);
  const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength);
  return {
    lock_flags: payload[0],
    lock_timeout_s: view.getUint16(1, true),
    pin_set: payload[3] !== 0,
  };
}

/**
 * Decode an `RspRegion` payload. Wire layout:
 * `name_len(1) | name(name_len)`. An empty name is valid and means no region
 * is configured. A non-empty name must pass `assertValidRegionName`.
 */
export function decodeRspRegion(payload) {
  requireLen(payload, 1);
  const nameLen = payload[0];
  if (nameLen > REGION_NAME_MAX) {
    throw new ProvError("RegionNameInvalid");
  }
  requireLen(payload, 1 + nameLen);
  const nameBytes = payload.subarray(1, 1 + nameLen);
  if (nameLen > 0) {
    try {
      assertValidRegionName(nameBytes);
    } catch {
      throw new ProvError("RegionNameInvalid");
    }
  }
  return {
    name: decodeUtf8(nameBytes),
    name_len: nameLen,
  };
}

/** Decode an `RspDeviceInfo` payload. Wire layout: `board_len(1) |
 * board(16) | protocol_version(1) | flags(1)`.
 *
 * Requires the full fixed-width payload (trailing bytes are tolerated, like
 * every other decoder here). Rejects a `board_len` past `MAX_BOARD_SLUG_LEN`
 * and non-UTF-8 slug bytes, mirroring Rust's `ProvError::BoardSlugInvalid`.
 * `protocol_version`/`flags` are returned verbatim — an unknown version or
 * unknown flag bits are a caller-side interpretation question, never a decode
 * failure. */
export function decodeRspDeviceInfo(payload) {
  requireLen(payload, RSP_DEVICE_INFO_PAYLOAD_LEN);
  const boardLen = payload[0];
  if (boardLen > MAX_BOARD_SLUG_LEN) {
    throw new ProvError("BoardSlugInvalid");
  }
  const boardBytes = payload.subarray(1, 1 + boardLen);
  let board;
  try {
    board = strictTextDecoder.decode(boardBytes);
  } catch {
    throw new ProvError("BoardSlugInvalid");
  }
  return {
    board,
    board_len: boardLen,
    protocol_version: payload[1 + MAX_BOARD_SLUG_LEN],
    flags: payload[RSP_DEVICE_INFO_PAYLOAD_LEN - 1],
  };
}

/** Decode an `ImportConfigBegin` payload. */
export function decodeImportConfigBegin(payload) {
  requireLen(payload, IMPORT_CONFIG_BEGIN_PAYLOAD_LEN);
  const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength);
  return {
    version: payload[0],
    total_len: view.getUint16(1, true),
    crc32: view.getUint32(3, true),
  };
}

/** Decode a config chunk payload (same layout both directions). `data` is the fixed 128-byte padded array (mirrors Rust). */
export function decodeConfigChunk(payload) {
  requireLen(payload, CONFIG_CHUNK_HEADER_LEN);
  const offset = payload[0] | (payload[1] << 8);
  const dataLen = payload[2];
  if (dataLen === 0 || dataLen > MAX_CONFIG_CHUNK_DATA_LEN || payload.length < CONFIG_CHUNK_HEADER_LEN + dataLen) {
    throw new ProvError(dataLen === 0 || dataLen > MAX_CONFIG_CHUNK_DATA_LEN ? "ConfigChunkInvalid" : "TruncatedPayload");
  }
  const data = new Uint8Array(MAX_CONFIG_CHUNK_DATA_LEN);
  data.set(payload.subarray(CONFIG_CHUNK_HEADER_LEN, CONFIG_CHUNK_HEADER_LEN + dataLen));
  return { offset, data_len: dataLen, data };
}

/** Decode a `RspConfigChunk` payload (same layout as decodeConfigChunk). */
export function decodeRspConfigChunk(payload) {
  return decodeConfigChunk(payload);
}

/** Decode a `RspConfigDone` payload. */
export function decodeRspConfigDone(payload) {
  requireLen(payload, RSP_CONFIG_DONE_PAYLOAD_LEN);
  const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength);
  return {
    total_len: view.getUint16(0, true),
    crc32: view.getUint32(2, true),
    version: payload[6],
  };
}

/** Decode an `RspError` payload. Wire layout: `error_code(1) | msg_len(1) | msg(msg_len)` */
export function decodeRspError(payload) {
  requireLen(payload, 2);
  const errorCode = payload[0];
  const msgLen = payload[1];
  if (msgLen > MAX_ERR_MSG_LEN || payload.length < 2 + msgLen) {
    throw new ProvError("TruncatedPayload");
  }
  return {
    error_code: errorCode,
    msg: decodeUtf8(payload.subarray(2, 2 + msgLen)),
    msg_len: msgLen,
  };
}

/**
 * Approximate percent-domain analog of firmware-core's `battery_level_bucket`
 * (millivolt-domain), used ONLY by `decodeRspStatus`'s legacy-payload default
 * for `battery_level` — mirrors Rust's `legacy_percent_to_battery_level`
 * (`protocol::provisioning`) breakpoint-for-breakpoint. Returns the
 * `level_to_indicator_level` shape directly (`Charging=1`, `Low=2`,
 * `Partial=3`, `Full=4`).
 */
function legacyPercentToBatteryLevel(batteryPercent, batteryCharging) {
  if (batteryCharging) return 1; // Charging
  if (batteryPercent < 20) return 2; // Low
  if (batteryPercent < 85) return 3; // Partial
  return 4; // Full
}

/**
 * Decode an `RspStatus` payload.
 *
 * Accepts a legacy 55-byte payload (pre-`battery_raw_mv`), a 57-byte payload
 * (pre-`battery_held_raw_mv`), and a 59-byte payload
 * (pre-`battery_level`/`battery_confirmed`): `battery_raw_mv` /
 * `battery_held_raw_mv` each default to `0` when absent; `battery_level`
 * defaults to `legacyPercentToBatteryLevel`'s derivation from
 * `battery_percent`/`battery_charging` and `battery_confirmed` defaults to
 * `true` (a legacy firmware predates the settling gate entirely, so its one
 * reading is the only one there is) — mirroring `decode_rsp_status`'s
 * staged-rollout compatibility.
 */
export function decodeRspStatus(payload) {
  requireLen(payload, 55);
  const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength);
  const batteryPercent = payload[53];
  const batteryCharging = payload[54] !== 0;
  const batteryLevel =
    payload.length >= 61 ? payload[59] : legacyPercentToBatteryLevel(batteryPercent, batteryCharging);
  const batteryConfirmed = payload.length >= 61 ? payload[60] !== 0 : true;
  return {
    provisioned: payload[0] !== 0,
    pubkey: payload.slice(1, 33),
    contact_count: payload[33],
    channel_count: payload[34],
    gps_has_fix: payload[35] !== 0,
    gps_lat_e7: view.getInt32(36, true),
    gps_lon_e7: view.getInt32(40, true),
    gps_fix_age_secs: view.getUint32(44, true),
    gps_clock_synced: payload[48] !== 0,
    gps_clock_sync_age_secs: view.getUint32(49, true),
    battery_percent: batteryPercent,
    battery_charging: batteryCharging,
    battery_raw_mv: payload.length >= 57 ? view.getUint16(55, true) : 0,
    battery_held_raw_mv: payload.length >= 59 ? view.getUint16(57, true) : 0,
    battery_level: batteryLevel,
    battery_confirmed: batteryConfirmed,
  };
}

/** Decode an `RspIdentity` payload. Wire layout: `pubkey(32) | pub_hash(1) | name_len(1) | name(name_len)` */
export function decodeRspIdentity(payload) {
  requireLen(payload, 34);
  const nameLen = payload[33];
  if (nameLen > MAX_NAME_LEN) {
    throw new ProvError("NameTooLong");
  }
  requireLen(payload, 34 + nameLen);
  return {
    pubkey: payload.slice(0, 32),
    pub_hash: payload[32],
    device_name: decodeUtf8(payload.subarray(34, 34 + nameLen)),
    device_name_len: nameLen,
  };
}

/** Decode an `RspContact` payload. Wire layout: `index(1) | pubkey(32) | telemetry(1) | name_len(1) | name(name_len)` */
export function decodeRspContact(payload) {
  requireLen(payload, 35);
  const nameLen = payload[34];
  if (nameLen > MAX_NAME_LEN) {
    throw new ProvError("NameTooLong");
  }
  requireLen(payload, 35 + nameLen);
  return {
    index: payload[0],
    pubkey: payload.slice(1, 33),
    telemetry_enable: payload[33] !== 0,
    display_name: decodeUtf8(payload.subarray(35, 35 + nameLen)),
    display_name_len: nameLen,
  };
}

/** Decode an `RspChannel` payload. Wire layout: `index(1) | channel_hash(1) | key_len(1) | primary(1) | name_len(1) | name(name_len)` */
export function decodeRspChannel(payload) {
  requireLen(payload, 5);
  const nameLen = payload[4];
  if (nameLen > MAX_NAME_LEN) {
    throw new ProvError("NameTooLong");
  }
  requireLen(payload, 5 + nameLen);
  return {
    index: payload[0],
    channel_hash: payload[1],
    key_len: payload[2],
    primary: payload[3] !== 0,
    name: decodeUtf8(payload.subarray(5, 5 + nameLen)),
    name_len: nameLen,
  };
}

/**
 * Decode an `RspRoom` payload. Wire layout: `index(1) | pubkey(32) |
 * sync_since(4 LE) | permissions(1) | out_path_len(1) | out_path(P) |
 * name_len(1) | name(N)`. The guest password is never part of this payload —
 * see `FRAME_RSP_ROOM`'s doc comment.
 */
export function decodeRspRoom(payload) {
  requireLen(payload, 39);
  const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength);
  const outPathLen = payload[38];
  if (outPathLen > MAX_ROOM_PATH_LEN) {
    throw new ProvError("PathTooLong");
  }
  requireLen(payload, 39 + outPathLen);
  const nameOff = 39 + outPathLen;
  requireLen(payload, nameOff + 1);
  const nameLen = payload[nameOff];
  if (nameLen > MAX_NAME_LEN) {
    throw new ProvError("NameTooLong");
  }
  requireLen(payload, nameOff + 1 + nameLen);
  return {
    index: payload[0],
    pubkey: payload.slice(1, 33),
    sync_since: view.getUint32(33, true),
    permissions: payload[37],
    out_path: payload.slice(39, 39 + outPathLen),
    out_path_len: outPathLen,
    name: decodeUtf8(payload.subarray(nameOff + 1, nameOff + 1 + nameLen)),
    name_len: nameLen,
  };
}

/**
 * Decode a `FRAME_RSP_HISTORY_ENTRY` payload (`protocol::history::
 * decode_rsp_history_entry`). Wire layout: `index(1) | sender_hash(1) |
 * msg_type(1) | timestamp(4 LE) | text_len(1) | is_ours(1) | text(text_len)`.
 *
 * Mirrors the Rust function's `Option` return (not `Result`/throw): returns
 * `null` on a truncated payload or an unrecognised `msg_type` byte instead
 * of raising — there is no `ProvError` variant for this codec, since it
 * lives in `protocol::history`, not `protocol::provisioning`.
 */
export function decodeRspHistoryEntry(payload) {
  if (payload.length < 9) {
    return null;
  }
  const index = payload[0];
  const senderHash = payload[1];
  const msgType = payload[2];
  if (msgType !== HISTORY_MSG_TYPE_DM && msgType !== HISTORY_MSG_TYPE_GRP_TXT) {
    return null;
  }
  const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength);
  const timestamp = view.getUint32(3, true);
  const textLen = payload[7];
  const isOurs = payload[8] !== 0;
  if (payload.length < 9 + textLen || textLen > MAX_HISTORY_TEXT_LEN) {
    return null;
  }
  return {
    index,
    sender_hash: senderHash,
    msg_type: msgType,
    timestamp,
    text: decodeUtf8(payload.subarray(9, 9 + textLen)),
    text_len: textLen,
    is_ours: isOurs,
  };
}

// ── FRAME_RSP_ADVERT payload validation ──────────────────────────────────────
//
// Unlike every decoder above, this has no `protocol::provisioning::decode_*`
// counterpart: FRAME_RSP_ADVERT carries the device's signed self-advert
// "biz card" as its entire payload, verbatim, with no inner length field
// (see FRAME_RSP_ADVERT's doc comment). Nothing in `protocol::provisioning`
// parses it further — the structural sanity check below is host-CLI logic
// (`Session::query_advert`, `host/src/session.rs`), not part of the
// `ProvError` surface, so — mirroring that Rust function exactly — it
// throws a plain `Error` (not `ProvError`) on a malformed card.

const MIN_ADVERT_CARD_LEN = 102; // header(1)+path_len(1)+pubkey(32)+timestamp(4)+signature(64)
const ADVERT_HEADER_BYTE = 0x11; // VER 0 | PAYLOAD_TYPE_ADVERT<<2 | ROUTE_TYPE_FLOOD

function hex2(byte) {
  return byte.toString(16).toUpperCase().padStart(2, "0");
}

/**
 * Validate a `FRAME_RSP_ADVERT` payload and return the raw card bytes (a
 * fresh `Uint8Array`, not a struct — the card is opaque signed data; render
 * it with `contact-uri.js`'s `cardToUri`). Mirrors the structural sanity
 * check `Session::query_advert` performs before trusting the payload:
 * header(1) + path_len(1) + pubkey(32) + timestamp(4) + signature(64) = 102
 * bytes is the fixed prefix every card carries ahead of its variable-length
 * appdata, and the header byte must be the advert header (0x11 — see
 * `protocol::advert`'s wire-format doc comment).
 */
export function decodeRspAdvert(payload) {
  if (payload.length < MIN_ADVERT_CARD_LEN) {
    throw new Error(
      `RSP_ADVERT payload too short (${payload.length} bytes; need at least ${MIN_ADVERT_CARD_LEN} for a structurally valid card)`
    );
  }
  if (payload[0] !== ADVERT_HEADER_BYTE) {
    throw new Error(
      `RSP_ADVERT card has unexpected header byte 0x${hex2(payload[0])} (expected 0x${hex2(ADVERT_HEADER_BYTE)})`
    );
  }
  return payload.slice();
}
