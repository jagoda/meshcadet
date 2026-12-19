// config-backup.js — pure-JS `.mcbk` logical device-config backup codec,
// strict parser/validator, and import chunker, mirroring
// `firmware-core/src/config_backup.rs` (ADR-0020).
//
// DOM-free and dependency-free (only imports shared constants/helpers from
// codec.js) so it is testable under plain `node --test` and loaded directly
// by `session.js` / `provisioner.js` with no build step.
//
// SECURITY: a `.mcbk` backup is an UNENCRYPTED bearer secret (channel keys,
// room guest passwords, admin PIN, lock PIN). This module never logs,
// formats, or includes secret bytes in errors. Errors carry a non-secret
// `.kind`/message only. The identity seed/private key is never represented
// here at all — only the public source key as informational metadata.

import {
  MAX_NAME_LEN,
  REGION_NAME_MAX,
  MAX_PIN_LEN,
  MAX_ROOM_PASSWORD_LEN,
  LOCK_PIN_LEN,
  LOCK_SCREEN_ENABLE,
  LOCK_NO_DEVICE_DISABLE,
  LOCK_TIMEOUT_MIN_S,
  LOCK_TIMEOUT_MAX_S,
  MAX_CONFIG_CHUNK_DATA_LEN,
} from "./codec.js";

export const BACKUP_MAGIC = new Uint8Array([0x4d, 0x43, 0x42, 0x4b]); // "MCBK"
export const BACKUP_VERSION = 1;
export const BACKUP_FLAGS_V1 = 0;
export const BACKUP_HEADER_LEN = 8;
export const BACKUP_CRC_LEN = 4;
export const BACKUP_OVERHEAD_LEN = BACKUP_HEADER_LEN + BACKUP_CRC_LEN;
export const BACKUP_BODY_HEADER_LEN = 129;
export const CONTACT_ENTRY_LEN = 67;
export const CHANNEL_ENTRY_LEN = 67;
export const ROOM_ENTRY_LEN = 49;
export const MAX_BACKUP_CONTACTS = 16;
export const MAX_BACKUP_CHANNELS = 8;
export const MIN_BACKUP_LEN = BACKUP_OVERHEAD_LEN + BACKUP_BODY_HEADER_LEN; // 141
export const MAX_BACKUP_LEN =
  MIN_BACKUP_LEN +
  MAX_BACKUP_CONTACTS * CONTACT_ENTRY_LEN +
  MAX_BACKUP_CHANNELS * CHANNEL_ENTRY_LEN +
  MAX_BACKUP_CONTACTS * ROOM_ENTRY_LEN; // 2533
export const BACKLIGHT_BRIGHTNESS_MIN_PCT = 10;
export const BACKLIGHT_BRIGHTNESS_MAX_PCT = 100;
export const SCREEN_SLEEP_MAX_S = 120;

const LOCK_FLAGS_DEFINED_MASK = LOCK_SCREEN_ENABLE | LOCK_NO_DEVICE_DISABLE;
const textEncoder = new TextEncoder();
const strictDecoder = new TextDecoder("utf-8", { fatal: true });

export class ConfigBackupError extends Error {
  constructor(kind, detail = "") {
    super(detail ? `${kind}: ${detail}` : kind);
    this.name = "ConfigBackupError";
    this.kind = kind;
  }
}

function fail(kind, detail = "") {
  throw new ConfigBackupError(kind, detail);
}

/** IEEE CRC-32 (reflected 0xEDB88320, init/final XOR 0xFFFFFFFF). Known answer: "123456789" -> 0xCBF43926. */
export function crc32(bytes) {
  let crc = 0xffffffff;
  for (let i = 0; i < bytes.length; i++) {
    crc ^= bytes[i];
    for (let bit = 0; bit < 8; bit++) {
      if (crc & 1) {
        crc = ((crc >>> 1) ^ 0xedb88320) >>> 0;
      } else {
        crc = crc >>> 1;
      }
    }
  }
  return (crc ^ 0xffffffff) >>> 0;
}

function asFixedBytes(value, expectedLen, field) {
  let bytes;
  if (value instanceof Uint8Array) {
    bytes = value;
  } else if (Array.isArray(value)) {
    bytes = new Uint8Array(value);
  } else {
    fail("InvalidField", `${field} must be a byte array`);
  }
  if (bytes.length !== expectedLen) {
    fail("InvalidField", `${field} must be exactly ${expectedLen} bytes`);
  }
  return bytes;
}

function checkBool(value, field) {
  if (typeof value !== "boolean") {
    fail("InvalidBool", field);
  }
}

function checkInt(value, field, min, max) {
  if (!Number.isInteger(value) || value < min || value > max) {
    fail("SettingsRange", field);
  }
}

function checkTextPadding(bytes, len, field) {
  if (!Number.isInteger(len) || len < 0 || len > bytes.length) {
    fail("InvalidField", `${field} length`);
  }
  for (let i = len; i < bytes.length; i++) {
    if (bytes[i] !== 0) {
      fail("NonZeroPadding", field);
    }
  }
  let text;
  try {
    text = strictDecoder.decode(bytes.subarray(0, len));
  } catch {
    fail("InvalidUtf8", field);
  }
  return text;
}

function isRegionNameByte(byte) {
  return (
    byte === 0x2d ||
    byte === 0x24 ||
    byte === 0x23 ||
    (byte >= 0x30 && byte <= 0x39) ||
    byte >= 0x41
  );
}

function validateRegionBytes(bytes, len) {
  if (!Number.isInteger(len) || len < 0 || len > REGION_NAME_MAX) {
    fail("InvalidField", "region_name length");
  }
  for (let i = len; i < bytes.length; i++) {
    if (bytes[i] !== 0) {
      fail("NonZeroPadding", "region_name");
    }
  }
  try {
    strictDecoder.decode(bytes.subarray(0, len));
  } catch {
    fail("InvalidUtf8", "region_name");
  }
  if (len === 0) return;
  if (bytes[0] === 0x24) fail("RegionInvalid");
  for (let i = 0; i < len; i++) {
    if (!isRegionNameByte(bytes[i])) fail("RegionInvalid");
  }
}

function bytesEqual(a, b) {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function bytesHexEqual(a, b) {
  return bytesEqual(a, b);
}

/**
 * Validate every schema/semantic invariant of a decoded/constructed backup
 * object. Throws ConfigBackupError (non-secret). Returns the normalized object.
 */
export function validateConfigBackup(backup) {
  if (!backup || typeof backup !== "object") fail("InvalidField", "backup");
  if (backup.version !== undefined && backup.version !== BACKUP_VERSION) {
    fail("UnsupportedVersion", `version ${backup.version}`);
  }
  if (backup.flags !== undefined && (backup.flags & ~BACKUP_FLAGS_V1) !== 0) {
    fail("UnknownFlags", `flags 0x${backup.flags.toString(16)}`);
  }
  const sourcePubkey = asFixedBytes(backup.source_pubkey, 32, "source_pubkey");
  const deviceName = asFixedBytes(backup.device_name, MAX_NAME_LEN, "device_name");
  const regionName = asFixedBytes(backup.region_name, REGION_NAME_MAX, "region_name");
  checkTextPadding(deviceName, backup.device_name_len, "device_name");
  validateRegionBytes(regionName, backup.region_name_len);

  const st = backup.settings;
  if (!st || typeof st !== "object") fail("InvalidField", "settings");
  checkBool(st.notif_visual, "notif_visual");
  checkBool(st.notif_audible, "notif_audible");
  if (!Number.isInteger(st.lock_flags) || (st.lock_flags & ~LOCK_FLAGS_DEFINED_MASK) !== 0) {
    fail("SettingsRange", "lock_flags");
  }
  checkInt(st.lock_timeout_s, "lock_timeout_s", LOCK_TIMEOUT_MIN_S, LOCK_TIMEOUT_MAX_S);
  checkInt(st.screen_sleep_timeout_s, "screen_sleep_timeout_s", 0, SCREEN_SLEEP_MAX_S);
  checkInt(
    st.backlight_brightness,
    "backlight_brightness",
    BACKLIGHT_BRIGHTNESS_MIN_PCT,
    BACKLIGHT_BRIGHTNESS_MAX_PCT
  );

  const lockPin = asFixedBytes(backup.lock_pin, LOCK_PIN_LEN, "lock_pin");
  const lockPinLen = backup.lock_pin_len;
  if (lockPinLen === 0) {
    if (!lockPin.every((b) => b === 0)) fail("NonZeroPadding", "lock_pin");
  } else if (lockPinLen === LOCK_PIN_LEN) {
    if (!lockPin.every((b) => b >= 0x30 && b <= 0x39)) fail("LockPinInvalid");
  } else {
    fail("LockPinInvalid");
  }
  if ((st.lock_flags & LOCK_SCREEN_ENABLE) !== 0 && lockPinLen !== LOCK_PIN_LEN) {
    fail("LockEnableRequiresPin");
  }

  const adminPin = asFixedBytes(backup.admin_pin, MAX_PIN_LEN, "admin_pin");
  if (!Number.isInteger(backup.admin_pin_len) || backup.admin_pin_len < 0 || backup.admin_pin_len > MAX_PIN_LEN) {
    fail("AdminPinLength");
  }
  checkTextPadding(adminPin, backup.admin_pin_len, "admin_pin");

  if (!Array.isArray(backup.contacts) || backup.contacts.length > MAX_BACKUP_CONTACTS) {
    fail("InvalidField", "contacts count");
  }
  if (!Array.isArray(backup.channels) || backup.channels.length > MAX_BACKUP_CHANNELS) {
    fail("InvalidField", "channels count");
  }
  if (!Array.isArray(backup.rooms) || backup.rooms.length > MAX_BACKUP_CONTACTS) {
    fail("InvalidField", "rooms count");
  }
  if (backup.rooms.length > backup.contacts.length) {
    fail("RoomsExceedContacts");
  }

  const contactPubkeys = [];
  for (let i = 0; i < backup.contacts.length; i++) {
    const c = backup.contacts[i];
    if (!c || typeof c !== "object") fail("InvalidField", `contacts[${i}]`);
    const pubkey = asFixedBytes(c.pubkey, 32, `contacts[${i}].pubkey`);
    checkBool(c.telemetry_enable, "telemetry_enable");
    if (c.role !== 0 && c.role !== 3) fail("InvalidRole", `contacts[${i}]`);
    const name = asFixedBytes(c.display_name, MAX_NAME_LEN, `contacts[${i}].display_name`);
    checkTextPadding(name, c.display_name_len, "contact_name");
    for (let j = 0; j < contactPubkeys.length; j++) {
      if (bytesHexEqual(contactPubkeys[j], pubkey)) fail("DuplicateContact", `contacts[${i}]`);
    }
    contactPubkeys.push(pubkey);
  }

  let primaries = 0;
  const channelSecrets = [];
  for (let i = 0; i < backup.channels.length; i++) {
    const ch = backup.channels[i];
    if (!ch || typeof ch !== "object") fail("InvalidField", `channels[${i}]`);
    const secret = asFixedBytes(ch.secret, 32, `channels[${i}].secret`);
    if (ch.key_len !== 16 && ch.key_len !== 32) fail("InvalidKeyLen", `channels[${i}]`);
    if (ch.key_len === 16) {
      for (let j = 16; j < 32; j++) {
        if (secret[j] !== 0) fail("NonZeroSecretPadding", `channels[${i}]`);
      }
    }
    checkBool(ch.primary, "primary");
    if (ch.primary) primaries++;
    const name = asFixedBytes(ch.name, MAX_NAME_LEN, `channels[${i}].name`);
    checkTextPadding(name, ch.name_len, "channel_name");
    for (let j = 0; j < channelSecrets.length; j++) {
      if (bytesEqual(channelSecrets[j], secret)) fail("DuplicateChannel", `channels[${i}]`);
    }
    channelSecrets.push(secret);
  }
  if (backup.channels.length > 0 && primaries !== 1) {
    fail("PrimaryChannelCount", `count ${primaries}`);
  }

  const roomPubkeys = [];
  for (let i = 0; i < backup.rooms.length; i++) {
    const r = backup.rooms[i];
    if (!r || typeof r !== "object") fail("InvalidField", `rooms[${i}]`);
    const pubkey = asFixedBytes(r.pubkey, 32, `rooms[${i}].pubkey`);
    const pw = asFixedBytes(r.guest_password, MAX_ROOM_PASSWORD_LEN, `rooms[${i}].guest_password`);
    checkTextPadding(pw, r.guest_password_len, "guest_password");
    for (let j = 0; j < roomPubkeys.length; j++) {
      if (bytesEqual(roomPubkeys[j], pubkey)) fail("DuplicateRoom", `rooms[${i}]`);
    }
    roomPubkeys.push(pubkey);
    let matched = false;
    let notRoom = false;
    for (let j = 0; j < backup.contacts.length; j++) {
      if (bytesEqual(backup.contacts[j].pubkey, pubkey)) {
        matched = true;
        if (backup.contacts[j].role !== 3) notRoom = true;
        break;
      }
    }
    if (!matched) fail("RoomContactMissing", `rooms[${i}]`);
    if (notRoom) fail("RoomContactNotRoom", `rooms[${i}]`);
  }
  for (let i = 0; i < backup.contacts.length; i++) {
    if (backup.contacts[i].role === 3) {
      const found = backup.rooms.some((r) => bytesEqual(r.pubkey, backup.contacts[i].pubkey));
      if (!found) fail("RoomMissingExtra", `contacts[${i}]`);
    }
  }
  return backup;
}

/** Counts derived from the arrays (backup object does not store separate counts). */
export function backupCounts(backup) {
  return {
    contact_count: backup.contacts.length,
    channel_count: backup.channels.length,
    room_count: backup.rooms.length,
  };
}

/**
 * Encode a canonical `.mcbk` backup. Validates strictly first; throws
 * ConfigBackupError on any semantic/schema issue.
 */
export function encodeConfigBackup(backup) {
  validateConfigBackup(backup);
  const cc = backup.contacts.length;
  const chc = backup.channels.length;
  const rc = backup.rooms.length;
  const totalLen =
    MIN_BACKUP_LEN + cc * CONTACT_ENTRY_LEN + chc * CHANNEL_ENTRY_LEN + rc * ROOM_ENTRY_LEN;
  if (totalLen > MAX_BACKUP_LEN || totalLen > 0xffff) fail("TooLong");
  const out = new Uint8Array(totalLen);
  out.set(BACKUP_MAGIC, 0);
  out[4] = BACKUP_VERSION;
  out[5] = BACKUP_FLAGS_V1;
  const view = new DataView(out.buffer);
  view.setUint16(6, totalLen, true);
  let o = BACKUP_HEADER_LEN;
  out.set(backup.source_pubkey, o);
  o += 32;
  out[o++] = backup.device_name_len;
  out.set(backup.device_name, o);
  o += MAX_NAME_LEN;
  out[o++] = backup.region_name_len;
  out.set(backup.region_name, o);
  o += REGION_NAME_MAX;
  out[o++] = backup.settings.notif_visual ? 1 : 0;
  out[o++] = backup.settings.notif_audible ? 1 : 0;
  out[o++] = backup.settings.lock_flags & 0xff;
  view.setUint16(o, backup.settings.lock_timeout_s, true);
  o += 2;
  out[o++] = backup.settings.screen_sleep_timeout_s & 0xff;
  out[o++] = backup.settings.backlight_brightness & 0xff;
  out[o++] = backup.lock_pin_len & 0xff;
  out.set(backup.lock_pin, o);
  o += LOCK_PIN_LEN;
  out[o++] = backup.admin_pin_len & 0xff;
  out.set(backup.admin_pin, o);
  o += MAX_PIN_LEN;
  out[o++] = cc;
  out[o++] = chc;
  out[o++] = rc;
  if (o !== BACKUP_HEADER_LEN + BACKUP_BODY_HEADER_LEN) fail("NonCanonical");

  for (const c of backup.contacts) {
    out.set(c.pubkey, o);
    o += 32;
    out[o++] = c.telemetry_enable ? 1 : 0;
    out[o++] = c.role & 0xff;
    out[o++] = c.display_name_len & 0xff;
    out.set(c.display_name, o);
    o += MAX_NAME_LEN;
  }
  for (const ch of backup.channels) {
    out.set(ch.secret, o);
    o += 32;
    out[o++] = ch.key_len & 0xff;
    out[o++] = ch.primary ? 1 : 0;
    out[o++] = ch.name_len & 0xff;
    out.set(ch.name, o);
    o += MAX_NAME_LEN;
  }
  for (const r of backup.rooms) {
    out.set(r.pubkey, o);
    o += 32;
    out[o++] = r.guest_password_len & 0xff;
    out.set(r.guest_password, o);
    o += MAX_ROOM_PASSWORD_LEN;
  }
  if (o !== totalLen - BACKUP_CRC_LEN) fail("NonCanonical");
  const crc = crc32(out.subarray(0, o));
  view.setUint32(o, crc, true);
  return out;
}

/**
 * Strictly decode and validate `.mcbk` bytes. Rejects unknown magic/version/
 * flags/selectors, length/CRC mismatches, truncation, trailing bytes,
 * non-canonical padding, invalid UTF-8/region, duplicate keys, broken room
 * linkage, primary-channel mismatch, lock contradictions and out-of-range
 * settings. Returns the fixed-array object mirroring Rust's `ConfigBackup`.
 */
export function decodeConfigBackup(bytes) {
  if (!(bytes instanceof Uint8Array)) {
    fail("InvalidField", "backup bytes");
  }
  if (bytes.length === 0) fail("Empty");
  if (bytes.length < MIN_BACKUP_LEN) fail("TooShort");
  if (bytes.length > MAX_BACKUP_LEN) fail("TooLong");
  for (let i = 0; i < BACKUP_MAGIC.length; i++) {
    if (bytes[i] !== BACKUP_MAGIC[i]) fail("BadMagic");
  }
  if (bytes[4] !== BACKUP_VERSION) fail("UnsupportedVersion", `version ${bytes[4]}`);
  if ((bytes[5] & ~BACKUP_FLAGS_V1) !== 0) fail("UnknownFlags", `flags 0x${bytes[5].toString(16)}`);
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const declared = view.getUint16(6, true);
  if (declared !== bytes.length) {
    if (declared < MIN_BACKUP_LEN || declared > MAX_BACKUP_LEN) fail("LengthOutOfRange");
    fail("LengthMismatch", `declared ${declared}, actual ${bytes.length}`);
  }
  const expectedCrc = view.getUint32(bytes.length - BACKUP_CRC_LEN, true);
  const actualCrc = crc32(bytes.subarray(0, bytes.length - BACKUP_CRC_LEN));
  if (actualCrc !== expectedCrc) fail("CrcMismatch");

  let o = BACKUP_HEADER_LEN;
  const bodyEnd = bytes.length - BACKUP_CRC_LEN;
  const need = (n) => {
    if (o + n > bodyEnd) fail("Truncated");
  };
  need(BACKUP_BODY_HEADER_LEN);
  const source_pubkey = bytes.slice(o, o + 32);
  o += 32;
  const device_name_len = bytes[o++];
  const device_name = bytes.slice(o, o + MAX_NAME_LEN);
  o += MAX_NAME_LEN;
  const region_name_len = bytes[o++];
  const region_name = bytes.slice(o, o + REGION_NAME_MAX);
  o += REGION_NAME_MAX;
  const notifRaw = bytes[o++];
  const audRaw = bytes[o++];
  if (notifRaw > 1) fail("InvalidBool", "notif_visual");
  if (audRaw > 1) fail("InvalidBool", "notif_audible");
  const lock_flags = bytes[o++];
  const lock_timeout_s = view.getUint16(o, true);
  o += 2;
  const screen_sleep_timeout_s = bytes[o++];
  const backlight_brightness = bytes[o++];
  const lock_pin_len = bytes[o++];
  const lock_pin = bytes.slice(o, o + LOCK_PIN_LEN);
  o += LOCK_PIN_LEN;
  const admin_pin_len = bytes[o++];
  const admin_pin = bytes.slice(o, o + MAX_PIN_LEN);
  o += MAX_PIN_LEN;
  const contact_count = bytes[o++];
  const channel_count = bytes[o++];
  const room_count = bytes[o++];
  if (o !== BACKUP_HEADER_LEN + BACKUP_BODY_HEADER_LEN) fail("NonCanonical");
  if (contact_count > MAX_BACKUP_CONTACTS) fail("InvalidField", "contacts count");
  if (channel_count > MAX_BACKUP_CHANNELS) fail("InvalidField", "channels count");
  if (room_count > MAX_BACKUP_CONTACTS) fail("InvalidField", "rooms count");
  if (room_count > contact_count) fail("RoomsExceedContacts");
  const expectedBody =
    BACKUP_BODY_HEADER_LEN +
    contact_count * CONTACT_ENTRY_LEN +
    channel_count * CHANNEL_ENTRY_LEN +
    room_count * ROOM_ENTRY_LEN;
  const actualBody = bodyEnd - BACKUP_HEADER_LEN;
  if (actualBody < expectedBody) fail("Truncated");
  if (actualBody > expectedBody) fail("TrailingBytes");

  const contacts = [];
  for (let i = 0; i < contact_count; i++) {
    need(CONTACT_ENTRY_LEN);
    const pubkey = bytes.slice(o, o + 32);
    o += 32;
    const telRaw = bytes[o++];
    if (telRaw > 1) fail("InvalidBool", "telemetry_enable");
    const role = bytes[o++];
    if (role !== 0 && role !== 3) fail("InvalidRole", `contacts[${i}]`);
    const display_name_len = bytes[o++];
    if (display_name_len > MAX_NAME_LEN) fail("InvalidField", "contact_name length");
    const display_name = bytes.slice(o, o + MAX_NAME_LEN);
    o += MAX_NAME_LEN;
    contacts.push({
      pubkey,
      telemetry_enable: telRaw !== 0,
      role,
      display_name,
      display_name_len,
    });
  }
  const channels = [];
  for (let i = 0; i < channel_count; i++) {
    need(CHANNEL_ENTRY_LEN);
    const secret = bytes.slice(o, o + 32);
    o += 32;
    const key_len = bytes[o++];
    if (key_len !== 16 && key_len !== 32) fail("InvalidKeyLen", `channels[${i}]`);
    const primaryRaw = bytes[o++];
    if (primaryRaw > 1) fail("InvalidBool", "primary");
    const name_len = bytes[o++];
    if (name_len > MAX_NAME_LEN) fail("InvalidField", "channel_name length");
    const name = bytes.slice(o, o + MAX_NAME_LEN);
    o += MAX_NAME_LEN;
    channels.push({ secret, key_len, primary: primaryRaw !== 0, name, name_len });
  }
  const rooms = [];
  for (let i = 0; i < room_count; i++) {
    need(ROOM_ENTRY_LEN);
    const pubkey = bytes.slice(o, o + 32);
    o += 32;
    const guest_password_len = bytes[o++];
    if (guest_password_len > MAX_ROOM_PASSWORD_LEN) fail("InvalidField", "guest_password length");
    const guest_password = bytes.slice(o, o + MAX_ROOM_PASSWORD_LEN);
    o += MAX_ROOM_PASSWORD_LEN;
    rooms.push({ pubkey, guest_password, guest_password_len });
  }
  if (o !== bodyEnd) fail("TrailingBytes");

  const backup = {
    version: BACKUP_VERSION,
    flags: BACKUP_FLAGS_V1,
    source_pubkey,
    device_name,
    device_name_len,
    region_name,
    region_name_len,
    settings: {
      notif_visual: notifRaw !== 0,
      notif_audible: audRaw !== 0,
      lock_flags,
      lock_timeout_s,
      screen_sleep_timeout_s,
      backlight_brightness,
    },
    lock_pin,
    lock_pin_len,
    admin_pin,
    admin_pin_len,
    contacts,
    channels,
    rooms,
  };
  validateConfigBackup(backup);
  const canonical = encodeConfigBackup(backup);
  if (!bytesEqual(canonical, bytes)) fail("NonCanonical");
  return backup;
}

/** Split backup bytes into <=128-byte import chunks `{ offset, data }`. */
export function chunkConfigBackup(bytes) {
  if (!(bytes instanceof Uint8Array)) fail("InvalidField", "backup bytes");
  if (bytes.length === 0) fail("ChunkInvalid");
  if (bytes.length > MAX_BACKUP_LEN) fail("TooLong");
  const chunks = [];
  for (let offset = 0; offset < bytes.length; offset += MAX_CONFIG_CHUNK_DATA_LEN) {
    chunks.push({
      offset,
      data: bytes.slice(offset, Math.min(bytes.length, offset + MAX_CONFIG_CHUNK_DATA_LEN)),
    });
  }
  return chunks;
}

/** Non-secret summary for CLI/UI display (mirrors Rust `BackupSummary`). */
export function summarizeConfigBackup(backup) {
  validateConfigBackup(backup);
  const deviceName = strictDecoder.decode(
    backup.device_name.subarray(0, backup.device_name_len)
  );
  const regionName = strictDecoder.decode(
    backup.region_name.subarray(0, backup.region_name_len)
  );
  return {
    version: BACKUP_VERSION,
    source_pubkey: backup.source_pubkey.slice(),
    source_pubkey_hex: Array.from(backup.source_pubkey, (b) =>
      b.toString(16).padStart(2, "0")
    ).join(""),
    device_name: deviceName,
    region_name: regionName,
    contact_count: backup.contacts.length,
    channel_count: backup.channels.length,
    room_count: backup.rooms.length,
    lock_enabled: (backup.settings.lock_flags & LOCK_SCREEN_ENABLE) !== 0,
    lock_pin_set: backup.lock_pin_len !== 0,
    lock_timeout_s: backup.settings.lock_timeout_s,
    admin_pin_set: backup.admin_pin_len !== 0,
    notif_visual: backup.settings.notif_visual,
    notif_audible: backup.settings.notif_audible,
  };
}

/** Zero secret-bearing arrays in a decoded backup object before dropping it. */
export function scrubConfigBackup(backup) {
  if (!backup || typeof backup !== "object") return;
  if (backup.lock_pin instanceof Uint8Array) backup.lock_pin.fill(0);
  if (backup.admin_pin instanceof Uint8Array) backup.admin_pin.fill(0);
  if (Array.isArray(backup.channels)) {
    for (const ch of backup.channels) {
      if (ch && ch.secret instanceof Uint8Array) ch.secret.fill(0);
    }
  }
  if (Array.isArray(backup.rooms)) {
    for (const r of backup.rooms) {
      if (r && r.guest_password instanceof Uint8Array) r.guest_password.fill(0);
    }
  }
}

/** Helper for tests/UI: encode from plain text helpers is intentionally not provided; fixed-array shape mirrors Rust. */
export function textToFixedBytes(text, len) {
  const bytes = new Uint8Array(len);
  const enc = textEncoder.encode(text ?? "");
  if (enc.length > len) fail("InvalidField", "text too long");
  bytes.set(enc, 0);
  return bytes;
}
