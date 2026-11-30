// validation.test.mjs — regression coverage for validation.js's
// `validatePubkeyHex`/`validateChannelSecretHex`/`validateDeviceName`/
// `validateChannelName`/`validateContactName`/`validatePin`.
//
// Plain `node`, zero dependencies (no package.json), matching
// contact-uri.test.mjs's build-step-free posture. Run directly:
//
//   node site/provisioner/validation.test.mjs

import assert from "node:assert/strict";
import {
  validatePubkeyHex,
  validateChannelSecretHex,
  validateDeviceName,
  validateChannelName,
  validateContactName,
  validatePin,
  validateRoomPassword,
  validateLockPin,
  validateLockTimeout,
} from "./validation.js";

let checks = 0;
function ok(cond, label) {
  assert.ok(cond, label);
  checks++;
}
function eq(actual, expected, label) {
  assert.equal(actual, expected, label);
  checks++;
}

// ── validatePubkeyHex ────────────────────────────────────────────────────

{
  const hex = "ab".repeat(32); // 64 hex chars
  const result = validatePubkeyHex(hex);
  ok(result.ok, "64-hex-char pubkey is valid");
  eq(result.bytes.length, 32, "decodes to 32 bytes");
  eq(result.bytes[0], 0xab, "first byte decodes correctly");
}

{
  const result = validatePubkeyHex("  " + "ab".repeat(32) + "  ");
  ok(result.ok, "surrounding whitespace is trimmed");
}

{
  const result = validatePubkeyHex("ab".repeat(31)); // 62 chars
  ok(!result.ok, "too-short pubkey is rejected");
  ok(/64 hex characters/.test(result.error), `error names the expected length: ${result.error}`);
}

{
  const result = validatePubkeyHex("ab".repeat(33)); // 66 chars
  ok(!result.ok, "too-long pubkey is rejected");
}

{
  const result = validatePubkeyHex("zz".repeat(32));
  ok(!result.ok, "non-hex characters are rejected");
  ok(/hex characters only/.test(result.error), `error explains hex-only: ${result.error}`);
}

{
  const result = validatePubkeyHex("");
  ok(!result.ok, "empty pubkey is rejected");
}

// ── validateChannelSecretHex ─────────────────────────────────────────────

{
  const hex = "cd".repeat(16); // 32 hex chars -> 128-bit
  const result = validateChannelSecretHex(hex);
  ok(result.ok, "32-hex-char (128-bit) secret is valid");
  eq(result.keyLen, 16, "key_len is 16 for a 128-bit secret");
  eq(result.bytes.length, 32, "secret is zero-padded to 32 bytes on the wire");
  eq(result.bytes[15], 0xcd, "last real byte preserved");
  eq(result.bytes[16], 0, "byte 16 is zero-padded");
  eq(result.bytes[31], 0, "byte 31 is zero-padded");
}

{
  const hex = "ef".repeat(32); // 64 hex chars -> 256-bit
  const result = validateChannelSecretHex(hex);
  ok(result.ok, "64-hex-char (256-bit) secret is valid");
  eq(result.keyLen, 32, "key_len is 32 for a 256-bit secret");
  eq(result.bytes.length, 32, "secret is exactly 32 bytes");
  eq(result.bytes[31], 0xef, "last byte is significant (not padded)");
}

{
  const result = validateChannelSecretHex("ab".repeat(20)); // 40 hex chars: neither 32 nor 64
  ok(!result.ok, "an in-between length is rejected");
  ok(/32 hex characters.*64 hex characters/.test(result.error), `error names both accepted lengths: ${result.error}`);
}

{
  const result = validateChannelSecretHex("zz".repeat(16));
  ok(!result.ok, "non-hex secret is rejected");
}

{
  const result = validateChannelSecretHex("");
  ok(!result.ok, "empty secret is rejected");
}

// ── validateDeviceName ───────────────────────────────────────────────────

{
  const result = validateDeviceName("Alex's MeshCadet");
  ok(result.ok, "an ordinary name is valid");
  eq(result.name, "Alex's MeshCadet");
}

{
  const result = validateDeviceName("");
  ok(result.ok, "an empty name is valid (clears the stored name)");
}

{
  const result = validateDeviceName("a".repeat(32));
  ok(result.ok, "exactly 32 ASCII bytes is valid (the boundary)");
}

{
  const result = validateDeviceName("a".repeat(33));
  ok(!result.ok, "33 ASCII bytes exceeds MAX_NAME_LEN");
  ok(/32 bytes/.test(result.error), `error names the byte ceiling: ${result.error}`);
}

{
  // "é" is 2 UTF-8 bytes; 20 of them is 40 bytes, over the 32-byte ceiling
  // despite being only 20 *characters* — the check must count bytes.
  const result = validateDeviceName("é".repeat(20));
  ok(!result.ok, "multi-byte UTF-8 name is measured in bytes, not characters");
}

{
  // 16 "é" characters = 32 bytes exactly: still valid at the boundary.
  const result = validateDeviceName("é".repeat(16));
  ok(result.ok, "16 two-byte UTF-8 characters (32 bytes) is valid at the boundary");
}

// ── validateChannelName / validateContactName ────────────────────────────
//
// The Stage D defect (ADR-0019 §D9 X-1): the browser advertised
// maxlength="64" (a character cap at twice the real value) while the wire
// encoder silently truncated to MAX_NAME_LEN = 32 BYTES. These validators
// refuse instead of truncating, and are byte-counted — exactly like
// validateDeviceName above.

for (const [label, validate] of [
  ["channel", validateChannelName],
  ["contact", validateContactName],
]) {
  {
    const result = validate("Family");
    ok(result.ok, `${label}: an ordinary name is valid`);
    eq(result.name, "Family", `${label}: the name is returned unchanged`);
  }

  {
    const result = validate("");
    ok(result.ok, `${label}: an empty name is valid (channels/contacts may be unnamed)`);
  }

  {
    const result = validate("a".repeat(32));
    ok(result.ok, `${label}: exactly 32 ASCII bytes is valid (the boundary)`);
  }

  {
    const result = validate("a".repeat(33));
    ok(!result.ok, `${label}: 33 ASCII bytes is REFUSED (never truncated)`);
    eq(
      result.error,
      `${label} name must be at most 32 bytes (UTF-8); got 33 bytes`,
      `${label}: the refusal names the byte ceiling and the actual byte count`
    );
    ok(!("name" in result), `${label}: a refused name is not returned for the caller to truncate`);
  }

  {
    // 16 "é" characters = 32 bytes exactly: valid at the boundary, even
    // though it is only half the character count.
    const result = validate("é".repeat(16));
    ok(result.ok, `${label}: 16 two-byte UTF-8 characters (32 bytes) is valid at the boundary`);
  }

  {
    // 17 "é" = 34 bytes, only 17 characters — over the byte ceiling.
    const result = validate("é".repeat(17));
    ok(!result.ok, `${label}: 17 two-byte UTF-8 characters (34 bytes) is refused`);
    ok(/got 34 bytes/.test(result.error), `${label}: refusal reports the byte count, not the character count: ${result.error}`);
  }

  {
    // Mixed multi-byte: 15 ASCII + one 3-byte character = 33 bytes.
    const result = validate("a".repeat(30) + "家");
    ok(!result.ok, `${label}: a 3-byte UTF-8 character pushes a 30-char name over 32 bytes`);
    ok(/got 33 bytes/.test(result.error), `${label}: exact byte count in the mixed-width case: ${result.error}`);
  }
}

// ── validatePin ──────────────────────────────────────────────────────────

{
  const result = validatePin("1234");
  ok(result.ok, "an ordinary numeric PIN is valid");
  eq(Object.prototype.hasOwnProperty.call(result, "pin"), false, "result never echoes the PIN back (it's a secret)");
}

{
  const result = validatePin("p@ss-w0rd!");
  ok(result.ok, "a non-numeric UTF-8 PIN within 16 bytes is valid");
}

{
  const result = validatePin("");
  ok(!result.ok, "an empty PIN is rejected (won't silently set a blank PIN)");
  ok(/required/.test(result.error), `error explains it's required: ${result.error}`);
}

{
  const result = validatePin(null);
  ok(!result.ok, "a null/undefined PIN is rejected");
}

{
  const result = validatePin("a".repeat(16));
  ok(result.ok, "exactly 16 ASCII bytes is valid (the boundary)");
}

{
  const result = validatePin("a".repeat(17));
  ok(!result.ok, "17 ASCII bytes exceeds MAX_PIN_LEN");
  ok(/16 bytes/.test(result.error), `error names the byte ceiling: ${result.error}`);
}

{
  // "é" is 2 UTF-8 bytes; 8 of them is 16 bytes exactly — valid at the boundary.
  const result = validatePin("é".repeat(8));
  ok(result.ok, "8 two-byte UTF-8 characters (16 bytes) is valid at the boundary");
}

{
  // 9 "é" = 18 bytes: over the ceiling despite being only 9 characters — the
  // check must count bytes, not characters (a silently truncated PIN would
  // set one the user didn't intend).
  const result = validatePin("é".repeat(9));
  ok(!result.ok, "multi-byte UTF-8 PIN is measured in bytes, not characters");
}

// ── validateRoomPassword ─────────────────────────────────────────────────
//
// Mirrors resolve_guest_password/password_truncation_warning
// (host/src/main.rs): unlike validatePin, empty is fine and over-length
// warns rather than rejects (encodeAddRoom truncates, mirroring the device).
//
// The warning boundary is 15 bytes, not the 16-byte MAX_ROOM_PASSWORD_LEN
// wire constant (F6): the device's room-login codec always NUL-terminates
// the plaintext, so only 15 password bytes ever reach the wire on login —
// see validation.js's own doc comment on validateRoomPassword.

{
  const result = validateRoomPassword("hunter2");
  ok(result.ok, "an ordinary guest password is valid");
  eq(result.truncationWarning, null, "within-limit password has no truncation warning");
  eq(Object.prototype.hasOwnProperty.call(result, "password"), false, "result never echoes the password back (it's a secret)");
}

{
  const result = validateRoomPassword("");
  ok(result.ok, "an empty guest password is valid (\"leave empty for none\", mirroring the CLI prompt)");
  eq(result.truncationWarning, null);
}

{
  const result = validateRoomPassword(null);
  ok(result.ok, "a null/undefined guest password is treated as empty, not rejected");
}

{
  const result = validateRoomPassword("a".repeat(15));
  ok(result.ok, "exactly 15 ASCII bytes is valid with no truncation warning (the boundary)");
  eq(result.truncationWarning, null);
}

{
  // REGRESSION (F6): a password of exactly MAX_ROOM_PASSWORD_LEN (16) bytes
  // is one byte too long once the wire's NUL terminator is accounted for.
  // Before this fix the warning boundary was `> 16`, so this exact, common
  // length provisioned with no warning and silently operated as only its
  // first 15 characters.
  const result = validateRoomPassword("a".repeat(16));
  ok(result.ok, "over-length password is still accepted (truncated on the wire, not rejected)");
  ok(result.truncationWarning !== null, "16 ASCII bytes — exactly MAX_ROOM_PASSWORD_LEN — must warn");
  ok(/15/.test(result.truncationWarning), `warning names the effective 15-byte limit: ${result.truncationWarning}`);
}

{
  const result = validateRoomPassword("a".repeat(17));
  ok(result.ok, "over-length password is still accepted (truncated on the wire, not rejected)");
  ok(result.truncationWarning !== null, "17 ASCII bytes over the effective 15-byte limit warns");
  ok(/15/.test(result.truncationWarning), `warning names the effective limit: ${result.truncationWarning}`);
  ok(!/a{17}/.test(result.truncationWarning), "warning never embeds the password value itself");
}

{
  // "é" is 2 UTF-8 bytes; 8 of them is 16 bytes — over the effective
  // 15-byte limit despite being only 8 *characters* — the check must count
  // bytes.
  const result = validateRoomPassword("é".repeat(8));
  ok(result.ok, "over-length is still accepted");
  ok(result.truncationWarning !== null, "multi-byte UTF-8 password is measured in bytes, not characters");
}

// ── validateLockPin ──────────────────────────────────────────────────────
//
// Unlike validatePin (the admin PIN — a byte-length ceiling, any content),
// the lock PIN must be EXACTLY 4 ASCII digits — mirrors the device's
// decode-path rejection (`decode_set_lock_pin`) and `encodeSetLockPin`'s own
// throw condition.

{
  const result = validateLockPin("1234");
  ok(result.ok, "a well-formed 4-digit lock PIN is valid");
  eq(Object.prototype.hasOwnProperty.call(result, "pin"), false, "result never echoes the PIN back (it's a secret)");
}

{
  const result = validateLockPin("0000");
  ok(result.ok, "an all-zero 4-digit PIN is valid");
}

{
  const result = validateLockPin("123");
  ok(!result.ok, "a 3-digit PIN is rejected");
  ok(/exactly 4 digits/.test(result.error), `error names the exact length: ${result.error}`);
}

{
  const result = validateLockPin("12345");
  ok(!result.ok, "a 5-digit PIN is rejected");
}

{
  const result = validateLockPin("12a4");
  ok(!result.ok, "a non-digit character is rejected");
}

{
  const result = validateLockPin("");
  ok(!result.ok, "an empty PIN is rejected");
}

{
  const result = validateLockPin(null);
  ok(!result.ok, "a null/undefined PIN is rejected");
}

// ── validateLockTimeout ──────────────────────────────────────────────────
//
// Mirrors LOCK_TIMEOUT_MIN_S..=LOCK_TIMEOUT_MAX_S (15..=3600) — reject
// rather than clamp, matching validatePin's posture.

{
  const result = validateLockTimeout("300");
  ok(result.ok, "an ordinary in-range timeout string is valid");
  eq(result.timeoutS, 300, "parses to a number");
}

{
  const result = validateLockTimeout(300);
  ok(result.ok, "a numeric timeout is valid too");
  eq(result.timeoutS, 300);
}

{
  const result = validateLockTimeout("15");
  ok(result.ok, "the minimum bound (15) is valid");
}

{
  const result = validateLockTimeout("3600");
  ok(result.ok, "the maximum bound (3600) is valid");
}

{
  const result = validateLockTimeout("14");
  ok(!result.ok, "one below the minimum bound is rejected");
  ok(/15/.test(result.error) && /3600/.test(result.error), `error names both bounds: ${result.error}`);
}

{
  const result = validateLockTimeout("3601");
  ok(!result.ok, "one above the maximum bound is rejected");
}

{
  const result = validateLockTimeout("0");
  ok(!result.ok, "zero is rejected (no zero-sentinel; enable/disable is a separate flag)");
}

{
  const result = validateLockTimeout("-5");
  ok(!result.ok, "a negative timeout is rejected");
}

{
  const result = validateLockTimeout("300.5");
  ok(!result.ok, "a non-integer timeout is rejected");
}

{
  const result = validateLockTimeout("abc");
  ok(!result.ok, "a non-numeric timeout is rejected");
}

{
  const result = validateLockTimeout("");
  ok(!result.ok, "an empty timeout is rejected");
  ok(/required/.test(result.error), `error explains it's required: ${result.error}`);
}

{
  const result = validateLockTimeout(null);
  ok(!result.ok, "a null/undefined timeout is rejected");
}

console.log(`validation.test: OK — ${checks} check(s) passed.`);
