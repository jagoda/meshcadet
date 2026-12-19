#!/usr/bin/env node
// config-backup.conformance.test.mjs — asserts config-backup.js reproduces
// every `.mcbk` golden vector emitted by `xtask --bin
// gen-config-backup-golden-vectors` from firmware_core::config_backup.
//
// Usage:
//   cargo run -q -p xtask --bin gen-config-backup-golden-vectors --locked > /tmp/config-backup-vectors.json
//   node site/provisioner/config-backup.conformance.test.mjs /tmp/config-backup-vectors.json
//
// With no argv path, generates the vectors itself (fails loud without cargo).
// Plain node, zero dependencies beyond Node built-ins.

import { strict as assert } from "node:assert";
import { readFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { dirname, resolve } from "node:path";

import * as cb from "./config-backup.js";
import * as codec from "./codec.js";

function generateVectors() {
  const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
  console.log("config-backup.conformance: no vectors path given — generating from the Rust codec…");
  return execFileSync(
    "cargo",
    ["run", "-q", "-p", "xtask", "--bin", "gen-config-backup-golden-vectors", "--locked"],
    { cwd: repoRoot, encoding: "utf-8", maxBuffer: 64 * 1024 * 1024 }
  );
}

const vectorsPath = process.argv[2];
const vectorsJson = vectorsPath ? readFileSync(vectorsPath, "utf-8") : generateVectors();
const vectors = JSON.parse(vectorsJson);
assert.ok(Array.isArray(vectors) && vectors.length > 0, "expected non-empty golden vector array");

const hexToBytes = (hex) => codec.hexToBytes(hex);
const bytesToHex = (bytes) => codec.bytesToHex(bytes);

function objectFromJson(j) {
  return {
    version: j.version,
    flags: j.flags,
    source_pubkey: hexToBytes(j.source_pubkey),
    device_name: hexToBytes(j.device_name),
    device_name_len: j.device_name_len,
    region_name: hexToBytes(j.region_name),
    region_name_len: j.region_name_len,
    settings: { ...j.settings },
    lock_pin: hexToBytes(j.lock_pin),
    lock_pin_len: j.lock_pin_len,
    admin_pin: hexToBytes(j.admin_pin),
    admin_pin_len: j.admin_pin_len,
    contacts: j.contacts.map((c) => ({
      pubkey: hexToBytes(c.pubkey),
      telemetry_enable: c.telemetry_enable,
      role: c.role,
      display_name: hexToBytes(c.display_name),
      display_name_len: c.display_name_len,
    })),
    channels: j.channels.map((c) => ({
      secret: hexToBytes(c.secret),
      key_len: c.key_len,
      primary: c.primary,
      name: hexToBytes(c.name),
      name_len: c.name_len,
    })),
    rooms: j.rooms.map((r) => ({
      pubkey: hexToBytes(r.pubkey),
      guest_password: hexToBytes(r.guest_password),
      guest_password_len: r.guest_password_len,
    })),
  };
}

function objectToHex(b) {
  return {
    version: b.version,
    flags: b.flags,
    source_pubkey: bytesToHex(b.source_pubkey),
    device_name: bytesToHex(b.device_name),
    device_name_len: b.device_name_len,
    region_name: bytesToHex(b.region_name),
    region_name_len: b.region_name_len,
    settings: b.settings,
    lock_pin: bytesToHex(b.lock_pin),
    lock_pin_len: b.lock_pin_len,
    admin_pin: bytesToHex(b.admin_pin),
    admin_pin_len: b.admin_pin_len,
    contacts: b.contacts.map((c) => ({
      pubkey: bytesToHex(c.pubkey),
      telemetry_enable: c.telemetry_enable,
      role: c.role,
      display_name: bytesToHex(c.display_name),
      display_name_len: c.display_name_len,
    })),
    channels: b.channels.map((c) => ({
      secret: bytesToHex(c.secret),
      key_len: c.key_len,
      primary: c.primary,
      name: bytesToHex(c.name),
      name_len: c.name_len,
    })),
    rooms: b.rooms.map((r) => ({
      pubkey: bytesToHex(r.pubkey),
      guest_password: bytesToHex(r.guest_password),
      guest_password_len: r.guest_password_len,
    })),
  };
}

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

check("crc32 known answer is 0xCBF43926 for \"123456789\"", () => {
  assert.equal(cb.crc32(new TextEncoder().encode("123456789")), 0xcbf43926);
  assert.equal(cb.crc32(new Uint8Array(0)), 0);
});

for (const vec of vectors) {
  check(`vector ${vec.name}: JS encode reproduces Rust bytes`, () => {
    const input = objectFromJson(vec.backup);
    const out = cb.encodeConfigBackup(input);
    assert.equal(bytesToHex(out), vec.backup_hex);
    assert.equal(out.length, vec.total_len);
    const contentCrc = cb.crc32(out.subarray(0, out.length - cb.BACKUP_CRC_LEN));
    assert.equal(contentCrc, vec.crc32);
  });

  check(`vector ${vec.name}: JS decode reproduces Rust fields`, () => {
    const decoded = cb.decodeConfigBackup(hexToBytes(vec.backup_hex));
    assert.deepEqual(objectToHex(decoded), objectToHex(objectFromJson(vec.backup)));
  });

  check(`vector ${vec.name}: JS summary matches Rust backup summary`, () => {
    const decoded = cb.decodeConfigBackup(hexToBytes(vec.backup_hex));
    const s = cb.summarizeConfigBackup(decoded);
    assert.equal(s.version, vec.summary.version);
    assert.equal(bytesToHex(s.source_pubkey), vec.summary.source_pubkey);
    assert.equal(bytesToHex(decoded.device_name), vec.summary.device_name);
    assert.equal(decoded.device_name_len, vec.summary.device_name_len);
    assert.equal(bytesToHex(decoded.region_name), vec.summary.region_name);
    assert.equal(decoded.region_name_len, vec.summary.region_name_len);
    assert.equal(s.contact_count, vec.summary.contact_count);
    assert.equal(s.channel_count, vec.summary.channel_count);
    assert.equal(s.room_count, vec.summary.room_count);
    assert.equal(s.lock_enabled, vec.summary.lock_enabled);
    assert.equal(s.lock_pin_set, vec.summary.lock_pin_set);
    assert.equal(s.lock_timeout_s, vec.summary.lock_timeout_s);
    assert.equal(s.admin_pin_set, vec.summary.admin_pin_set);
    assert.equal(s.notif_visual, vec.summary.notif_visual);
    assert.equal(s.notif_audible, vec.summary.notif_audible);
  });

  check(`vector ${vec.name}: JS chunker matches Rust 128-byte split`, () => {
    const bytes = hexToBytes(vec.backup_hex);
    const chunks = cb.chunkConfigBackup(bytes);
    assert.equal(chunks.length, vec.chunks.length);
    for (let i = 0; i < chunks.length; i++) {
      assert.equal(chunks[i].offset, vec.chunks[i].offset);
      assert.equal(bytesToHex(chunks[i].data), vec.chunks[i].data);
    }
  });
}

if (failures.length > 0) {
  console.error(`config-backup.conformance: ${failures.length}/${passed + failures.length} check(s) FAILED\n`);
  for (const { name, err } of failures) {
    console.error(`✗ ${name}`);
    console.error(`  ${err.message}\n`);
  }
  process.exit(1);
}
console.log(`config-backup.conformance: OK — ${passed} check(s) passed (${vectors.length} golden vectors).`);
