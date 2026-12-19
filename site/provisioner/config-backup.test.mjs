// config-backup.test.mjs — local format/validation/chunker/summary tests for
// the DOM-free `.mcbk` codec, plus static UI hygiene/CSP assertions for the
// backup & restore panel. (Golden-vector parity with Rust lives in
// config-backup.conformance.test.mjs.)
//
// Plain node, zero dependencies.

import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import {
  BACKUP_MAGIC,
  BACKUP_VERSION,
  BACKUP_CRC_LEN,
  MAX_BACKUP_LEN,
  MIN_BACKUP_LEN,
  MAX_BACKUP_CHANNELS,
  ConfigBackupError,
  chunkConfigBackup,
  crc32,
  decodeConfigBackup,
  encodeConfigBackup,
  scrubConfigBackup,
  summarizeConfigBackup,
} from "./config-backup.js";
import {
  LOCK_SCREEN_ENABLE,
  bytesToHex,
  hexToBytes,
} from "./codec.js";

function makeBackup(overrides = {}) {
  const b = {
    version: 1,
    flags: 0,
    source_pubkey: new Uint8Array(32).fill(0x11),
    device_name: new Uint8Array(32),
    device_name_len: 0,
    region_name: new Uint8Array(31),
    region_name_len: 0,
    settings: {
      notif_visual: true,
      notif_audible: true,
      lock_flags: 0,
      lock_timeout_s: 300,
      screen_sleep_timeout_s: 30,
      backlight_brightness: 100,
    },
    lock_pin: new Uint8Array(4),
    lock_pin_len: 0,
    admin_pin: new Uint8Array(16),
    admin_pin_len: 0,
    contacts: [],
    channels: [],
    rooms: [],
  };
  return Object.assign(b, overrides);
}

function withText(str, len) {
  const out = new Uint8Array(len);
  out.set(new TextEncoder().encode(str), 0);
  return out;
}

function typicalBackup() {
  const secret32 = new Uint8Array(32).fill(0x44);
  const secret16 = new Uint8Array(32);
  secret16.fill(0x55, 0, 16);
  const b = makeBackup();
  b.device_name = withText("T-Deck-01", 32);
  b.device_name_len = 9;
  b.region_name = withText("seattle", 31);
  b.region_name_len = 7;
  b.settings = {
    notif_visual: false,
    notif_audible: true,
    lock_flags: LOCK_SCREEN_ENABLE,
    lock_timeout_s: 900,
    screen_sleep_timeout_s: 45,
    backlight_brightness: 75,
  };
  b.lock_pin = new TextEncoder().encode("4821");
  b.lock_pin_len = 4;
  b.admin_pin = withText("1234", 16);
  b.admin_pin_len = 4;
  b.contacts = [
    {
      pubkey: new Uint8Array(32).fill(0x21),
      telemetry_enable: false,
      role: 0,
      display_name: withText("Alice", 32),
      display_name_len: 5,
    },
    {
      pubkey: new Uint8Array(32).fill(0x33),
      telemetry_enable: true,
      role: 3,
      display_name: withText("Lobby", 32),
      display_name_len: 5,
    },
  ];
  b.channels = [
    { secret: secret32, key_len: 32, primary: true, name: withText("family", 32), name_len: 6 },
    { secret: secret16, key_len: 16, primary: false, name: withText("ops", 32), name_len: 3 },
  ];
  b.rooms = [
    {
      pubkey: new Uint8Array(32).fill(0x33),
      guest_password: withText("hunter2", 16),
      guest_password_len: 7,
    },
  ];
  return b;
}

function maxBackup() {
  const b = makeBackup();
  b.source_pubkey = new Uint8Array(32).fill(0xab);
  b.device_name = new Uint8Array(32).fill(0x4e);
  b.device_name_len = 32;
  b.region_name = new Uint8Array(31).fill(0x52);
  b.region_name_len = 31;
  b.settings = {
    notif_visual: true,
    notif_audible: true,
    lock_flags: LOCK_SCREEN_ENABLE | 0x02,
    lock_timeout_s: 3600,
    screen_sleep_timeout_s: 120,
    backlight_brightness: 10,
  };
  b.lock_pin = new TextEncoder().encode("9876");
  b.lock_pin_len = 4;
  b.admin_pin = new Uint8Array(16).fill(0x58);
  b.admin_pin_len = 16;
  for (let i = 0; i < 16; i++) {
    b.contacts.push({
      pubkey: new Uint8Array(32).fill(0x10 + i),
      telemetry_enable: i % 2 === 0,
      role: 3,
      display_name: new Uint8Array(32).fill(0x43),
      display_name_len: 32,
    });
    b.rooms.push({
      pubkey: new Uint8Array(32).fill(0x10 + i),
      guest_password: new Uint8Array(16).fill(0x50),
      guest_password_len: 16,
    });
  }
  for (let i = 0; i < 8; i++) {
    const keyLen = i % 2 === 0 ? 32 : 16;
    const secret = new Uint8Array(32);
    secret.fill(0x60 + i, 0, keyLen);
    b.channels.push({
      secret,
      key_len: keyLen,
      primary: i === 0,
      name: new Uint8Array(32).fill(0x48),
      name_len: 32,
    });
  }
  return b;
}

function expectKind(fn, kind) {
  assert.throws(fn, (err) => err instanceof ConfigBackupError && err.kind === kind);
}

test("crc32 known answer and format constants match Rust budget", () => {
  assert.equal(crc32(new TextEncoder().encode("123456789")), 0xcbf43926);
  assert.equal(crc32(new Uint8Array(0)), 0);
  assert.equal(MIN_BACKUP_LEN, 141);
  assert.equal(MAX_BACKUP_LEN, 2533);
  assert.equal(MAX_BACKUP_LEN, 12 + 129 + 16 * 67 + 8 * 67 + 16 * 49);
  assert.equal(bytesToHex(BACKUP_MAGIC), "4d43424b");
  assert.equal(BACKUP_VERSION, 1);
});

test("empty, typical and max-size backups round-trip canonically", () => {
  for (const b of [makeBackup(), typicalBackup(), maxBackup()]) {
    const enc = encodeConfigBackup(b);
    if (b.contacts.length === 0) assert.equal(enc.length, MIN_BACKUP_LEN);
    if (b.contacts.length === 16) assert.equal(enc.length, MAX_BACKUP_LEN);
    const dec = decodeConfigBackup(enc);
    assert.deepEqual(dec.contacts.map((c) => bytesToHex(c.pubkey)), b.contacts.map((c) => bytesToHex(c.pubkey)));
    assert.equal(dec.device_name_len, b.device_name_len);
    assert.equal(dec.region_name_len, b.region_name_len);
    assert.deepEqual(dec.settings, b.settings);
    assert.equal(bytesToHex(dec.lock_pin), bytesToHex(b.lock_pin));
    assert.equal(bytesToHex(dec.admin_pin), bytesToHex(b.admin_pin));
    assert.equal(bytesToHex(encodeConfigBackup(dec)), bytesToHex(enc));
  }
});

test("decode rejects bad magic/version/flags/length/CRC/truncation/trailing strictly", () => {
  const enc = encodeConfigBackup(typicalBackup());
  expectKind(() => decodeConfigBackup(new Uint8Array(0)), "Empty");
  expectKind(() => decodeConfigBackup(enc.subarray(0, MIN_BACKUP_LEN - 1)), "TooShort");
  expectKind(() => decodeConfigBackup(new Uint8Array(MAX_BACKUP_LEN + 1)), "TooLong");
  const badMagic = enc.slice();
  badMagic[0] = 0;
  expectKind(() => decodeConfigBackup(badMagic), "BadMagic");
  const badVer = enc.slice();
  badVer[4] = 2;
  expectKind(() => decodeConfigBackup(badVer), "UnsupportedVersion");
  const badFlags = enc.slice();
  badFlags[5] = 1;
  expectKind(() => decodeConfigBackup(badFlags), "UnknownFlags");
  const badLen = enc.slice();
  new DataView(badLen.buffer).setUint16(6, enc.length + 1, true);
  expectKind(() => decodeConfigBackup(badLen), "LengthMismatch");
  const badCrc = enc.slice();
  badCrc[100] ^= 1;
  expectKind(() => decodeConfigBackup(badCrc), "CrcMismatch");
  expectKind(() => decodeConfigBackup(enc.subarray(0, enc.length - 1)), "LengthMismatch");

  // Trailing bytes with valid length+CRC still rejected.
  const trailing = new Uint8Array(enc.length + 1);
  trailing.set(enc);
  new DataView(trailing.buffer).setUint16(6, trailing.length, true);
  new DataView(trailing.buffer).setUint32(
    trailing.length - BACKUP_CRC_LEN,
    crc32(trailing.subarray(0, trailing.length - BACKUP_CRC_LEN)),
    true
  );
  expectKind(() => decodeConfigBackup(trailing), "TrailingBytes");

  // Recomputed CRC over semantically invalid bytes is still rejected.
  const corrupt = enc.slice();
  corrupt[40] = 33; // device_name_len > 32
  new DataView(corrupt.buffer).setUint32(
    corrupt.length - BACKUP_CRC_LEN,
    crc32(corrupt.subarray(0, corrupt.length - BACKUP_CRC_LEN)),
    true
  );
  expectKind(() => decodeConfigBackup(corrupt), "InvalidField");
});

test("semantic validation mirrors Rust (counts, duplicates, linkage, primary, lock, ranges, UTF-8)", () => {
  expectKind(() => encodeConfigBackup(makeBackup({ settings: { ...makeBackup().settings, lock_flags: LOCK_SCREEN_ENABLE } })), "LockEnableRequiresPin");
  const b1 = typicalBackup();
  b1.settings.lock_timeout_s = 14;
  expectKind(() => encodeConfigBackup(b1), "SettingsRange");
  const b2 = typicalBackup();
  b2.settings.backlight_brightness = 9;
  expectKind(() => encodeConfigBackup(b2), "SettingsRange");
  const b3 = typicalBackup();
  b3.settings.lock_flags = 0x04;
  expectKind(() => encodeConfigBackup(b3), "SettingsRange");
  const b4 = typicalBackup();
  b4.admin_pin_len = 17;
  expectKind(() => encodeConfigBackup(b4), "AdminPinLength");
  const b5 = typicalBackup();
  b5.device_name[10] = 1;
  expectKind(() => encodeConfigBackup(b5), "NonZeroPadding");
  const b6 = typicalBackup();
  b6.device_name[0] = 0xff;
  expectKind(() => encodeConfigBackup(b6), "InvalidUtf8");
  const b7 = typicalBackup();
  b7.region_name[0] = 0x24; // '$' private
  expectKind(() => encodeConfigBackup(b7), "RegionInvalid");
  const b8 = typicalBackup();
  b8.contacts.push({ ...b8.contacts[0], pubkey: b8.contacts[0].pubkey.slice() });
  expectKind(() => encodeConfigBackup(b8), "DuplicateContact");
  const b9 = typicalBackup();
  b9.channels[1].key_len = 32;
  b9.channels[1].secret = b9.channels[0].secret.slice();
  expectKind(() => encodeConfigBackup(b9), "DuplicateChannel");
  const b10 = typicalBackup();
  b10.channels[0].primary = false;
  expectKind(() => encodeConfigBackup(b10), "PrimaryChannelCount");
  const b11 = typicalBackup();
  b11.channels[1].primary = true;
  expectKind(() => encodeConfigBackup(b11), "PrimaryChannelCount");
  const b12 = typicalBackup();
  b12.channels[1].secret[16] = 1;
  expectKind(() => encodeConfigBackup(b12), "NonZeroSecretPadding");
  const b13 = typicalBackup();
  b13.channels[0].key_len = 24;
  expectKind(() => encodeConfigBackup(b13), "InvalidKeyLen");
  const b14 = typicalBackup();
  b14.contacts[1].role = 1;
  expectKind(() => encodeConfigBackup(b14), "InvalidRole");
  const b15 = typicalBackup();
  b15.rooms[0].pubkey = new Uint8Array(32).fill(0x99);
  expectKind(() => encodeConfigBackup(b15), "RoomContactMissing");
  const b16 = typicalBackup();
  b16.rooms[0].pubkey = b16.contacts[0].pubkey;
  expectKind(() => encodeConfigBackup(b16), "RoomContactNotRoom");
  const b17 = typicalBackup();
  b17.rooms = [];
  expectKind(() => encodeConfigBackup(b17), "RoomMissingExtra");
  const b18 = typicalBackup();
  b18.rooms = Array.from({ length: 17 }, () => typicalBackup().rooms[0]);
  expectKind(() => encodeConfigBackup(b18), "InvalidField");
  const b19 = typicalBackup();
  b19.lock_pin = new TextEncoder().encode("12a4");
  expectKind(() => encodeConfigBackup(b19), "LockPinInvalid");
});

test("chunker splits into <=128-byte contiguous chunks and rejects bad input", () => {
  const enc = encodeConfigBackup(maxBackup());
  const chunks = chunkConfigBackup(enc);
  assert.equal(chunks.length, Math.ceil(enc.length / 128));
  let expectedOffset = 0;
  for (const ch of chunks) {
    assert.equal(ch.offset, expectedOffset);
    assert.ok(ch.data.length >= 1 && ch.data.length <= 128);
    expectedOffset += ch.data.length;
  }
  assert.equal(expectedOffset, enc.length);
  expectKind(() => chunkConfigBackup(new Uint8Array(0)), "ChunkInvalid");
  expectKind(() => chunkConfigBackup(new Uint8Array(MAX_BACKUP_LEN + 1)), "TooLong");
});

test("summary contains only non-secret metadata and scrub zeroes secrets", () => {
  const backup = typicalBackup();
  const summary = summarizeConfigBackup(backup);
  assert.equal(summary.version, 1);
  assert.equal(summary.contact_count, 2);
  assert.equal(summary.channel_count, 2);
  assert.equal(summary.room_count, 1);
  assert.equal(summary.lock_enabled, true);
  assert.equal(summary.lock_pin_set, true);
  assert.equal(summary.admin_pin_set, true);
  assert.equal(summary.device_name, "T-Deck-01");
  const summaryText = JSON.stringify(summary);
  assert.ok(!summaryText.includes("4821"));
  assert.ok(!summaryText.includes("1234"));
  assert.ok(!summaryText.includes("hunter2"));
  assert.ok(!summaryText.includes("44444444"));
  scrubConfigBackup(backup);
  assert.ok(backup.lock_pin.every((x) => x === 0));
  assert.ok(backup.admin_pin.every((x) => x === 0));
  assert.ok(backup.channels[0].secret.every((x) => x === 0));
  assert.ok(backup.rooms[0].guest_password.every((x) => x === 0));
});

test("distinctive 32-byte seed is never representable/emitted in a backup", () => {
  const seed = Uint8Array.from([
    0xde, 0xad, 0xbe, 0xef, 0x13, 0x37, 0xc0, 0xde, 0x5e, 0xed, 0xfa, 0xce, 0xba, 0xbe,
    0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
    0xee, 0xff, 0x01, 0x02,
  ]);
  // The schema has no seed/private-key field at all; encoding a backup whose
  // public metadata is unrelated to the seed cannot contain the seed bytes.
  const b = makeBackup({ source_pubkey: new Uint8Array(32).fill(0x77) });
  const enc = encodeConfigBackup(b);
  outer: for (let i = 0; i + seed.length <= enc.length; i++) {
    for (let j = 0; j < seed.length; j++) {
      if (enc[i + j] !== seed[j]) continue outer;
    }
    assert.fail("identity seed bytes appeared in encoded backup");
  }
  for (const key of Object.keys(b)) {
    assert.ok(!/seed|private/i.test(key), `backup schema must not expose ${key}`);
  }
});

test("UI panel static hygiene: warnings, no auto-download, confirm gate, scrubbing, CSP imports", () => {
  const html = readFileSync(new URL("../provisioner.html", import.meta.url), "utf8");
  const js = readFileSync(new URL("../provisioner.js", import.meta.url), "utf8");
  const panelStart = html.indexOf('id="config-backup-panel"');
  assert.ok(panelStart > 0, "config-backup-panel must exist");
  const panel = html.slice(panelStart);
  const warningEnd = panel.indexOf("<h3>Export backup</h3>");
  const warning = panel.slice(0, warningEnd);
  for (const term of [
    "NOT encrypted",
    "channel secret",
    "room guest password",
    "admin PIN",
    "lock PIN",
    "Ed25519 identity",
    "NOT",
    "Conversation history",
  ]) {
    assert.ok(warning.includes(term), `warning must mention ${term}`);
  }
  for (const id of [
    "config-export-read-button",
    "config-export-download-button",
    "config-export-cancel-button",
    "config-import-file",
    "config-import-confirm",
    "config-import-ack",
    "config-import-button",
    "config-import-cancel-button",
  ]) {
    assert.ok(html.includes(`id="${id}"`), `missing ${id}`);
  }
  // No auto-download: download button is hidden until explicit read+click.
  assert.ok(/id="config-export-download-button"[^>]*\bhidden\b/.test(html));
  // Explicit native confirm for whole-config replacement.
  assert.ok(js.includes("window.confirm("));
  // Raw backup byte buffers are scrubbed on cancel/disconnect.
  assert.ok(js.includes(".fill(0)"));
  assert.ok(js.includes("scrubPendingExportBackup"));
  assert.ok(js.includes("scrubPendingImportBackup"));
  // No browser storage or secret console logging added to the panel code.
  const tail = js.slice(js.indexOf("// ── Backup & restore device config"));
  assert.ok(!/localStorage|sessionStorage/.test(tail));
  assert.ok(!/console\.(log|debug|info|warn|error)\([^)]*(pendingBackup|pendingImport|bytes)/.test(tail));
  // CSP stays the tightest policy and module imports are all relative.
  assert.match(
    html,
    /<meta http-equiv="Content-Security-Policy" content="default-src 'self'; connect-src 'none'; base-uri 'self'; object-src 'none'; form-action 'self'" \/>/
  );
  const moduleImports = [...js.matchAll(/from\s+["']([^"']+)["']/g)].map((m) => m[1]);
  for (const spec of moduleImports) {
    assert.ok(spec.startsWith("./") || spec.startsWith("../"), `import ${spec} must be relative`);
  }
});
