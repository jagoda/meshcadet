// validation.js — input validation for the provisioner page's write forms
// (add-contact / del-contact pubkey + name, add-channel / del-channel secret
// + name, identity --set-name device name).
//
// DOM-free (like contact-uri.js) so it's testable under plain `node` via
// validation.test.mjs — no `document`/`navigator` top-level side effects.
//
// Byte-length mirrors host/src/main.rs's `parse_32bytes_hex` /
// `parse_channel_secret_hex` / the Cmd::Identity `set_name` length check,
// adapted into `{ ok, ... }` result objects instead of `anyhow::bail!` (this
// is a form-validation surface, not a CLI arg parser — callers render
// `.error` as inline copy next to the offending field rather than exiting
// the process).
//
// No build step: plain ES module, loaded directly by the browser or by
// `node` for the test.

import {
  hexToBytes,
  MAX_NAME_LEN,
  MAX_PIN_LEN,
  MAX_ROOM_PASSWORD_LEN,
  REGION_NAME_MAX,
  LOCK_PIN_LEN,
  LOCK_TIMEOUT_MIN_S,
  LOCK_TIMEOUT_MAX_S,
} from "./codec.js";

const HEX_ONLY_RE = /^[0-9a-fA-F]*$/;

/**
 * Validate a contact Ed25519 public key entered as hex.
 * Mirrors `parse_32bytes_hex(s, "pubkey")` (host/src/main.rs): exactly 64
 * hex characters (32 bytes).
 *
 * Returns `{ ok: true, bytes: Uint8Array(32) }` or `{ ok: false, error }`.
 */
export function validatePubkeyHex(input) {
  const clean = (input ?? "").trim();
  if (clean.length === 0) {
    return { ok: false, error: "pubkey is required" };
  }
  if (!HEX_ONLY_RE.test(clean)) {
    return { ok: false, error: "pubkey must be hex characters only (0-9, a-f)" };
  }
  if (clean.length !== 64) {
    return { ok: false, error: `pubkey must be exactly 64 hex characters (32 bytes); got ${clean.length}` };
  }
  return { ok: true, bytes: hexToBytes(clean) };
}

/**
 * Validate a channel secret entered as hex.
 * Mirrors `parse_channel_secret_hex` (host/src/main.rs): accepts 32 hex
 * characters (16 bytes, 128-bit) or 64 hex characters (32 bytes, 256-bit).
 * A 128-bit secret is zero-padded into a 32-byte buffer — bytes `[16..32]`
 * are zero — exactly as the Rust parser does, so `encodeAddChannel`'s
 * `secret.subarray(0, 32)` sees the same bytes on both sides.
 *
 * Returns `{ ok: true, bytes: Uint8Array(32), keyLen: 16 | 32 }` or
 * `{ ok: false, error }`.
 */
export function validateChannelSecretHex(input) {
  const clean = (input ?? "").trim();
  if (clean.length === 0) {
    return { ok: false, error: "secret is required" };
  }
  if (!HEX_ONLY_RE.test(clean)) {
    return { ok: false, error: "secret must be hex characters only (0-9, a-f)" };
  }
  if (clean.length !== 32 && clean.length !== 64) {
    return {
      ok: false,
      error: `secret must be 32 hex characters (128-bit) or 64 hex characters (256-bit); got ${clean.length}`,
    };
  }
  const raw = hexToBytes(clean);
  if (raw.length === 16) {
    const padded = new Uint8Array(32);
    padded.set(raw, 0);
    return { ok: true, bytes: padded, keyLen: 16 };
  }
  return { ok: true, bytes: raw, keyLen: 32 };
}

/**
 * Validate a device display name.
 * Mirrors the `Cmd::Identity { set_name }` length check (host/src/main.rs):
 * at most `MAX_NAME_LEN` (32) bytes UTF-8 — note this is a BYTE length, not
 * a character count, so multi-byte UTF-8 names have a lower character
 * ceiling. An empty string is valid (clears the stored name).
 *
 * Returns `{ ok: true, name }` or `{ ok: false, error }`.
 */
export function validateDeviceName(input) {
  const name = input ?? "";
  const byteLen = new TextEncoder().encode(name).length;
  if (byteLen > MAX_NAME_LEN) {
    return { ok: false, error: `device name must be at most ${MAX_NAME_LEN} bytes (UTF-8); got ${byteLen} bytes` };
  }
  return { ok: true, name };
}

/**
 * Validate a channel display name.
 *
 * `encodeAddChannel` clamps to `MAX_NAME_LEN` (32) bytes with
 * `.subarray(0, MAX_NAME_LEN)` and the wire encoder does the same
 * (`protocol::encode_add_channel`), so an over-long name used to be accepted
 * by the form and silently cut on the wire — the browser input even
 * advertised `maxlength="64"`, a CHARACTER cap at twice the real BYTE limit.
 * Refuse instead of truncate, mirroring `validateDeviceName` above and
 * `Cmd::Identity`'s own `MAX_NAME_LEN` check (`host/src/main.rs`): the wire
 * encoder's clamp stays in place as defence in depth, but it is never what
 * decides whether the name the operator sees is the name the device gets.
 *
 * A byte length, not a character count, so multi-byte UTF-8 names have a
 * lower character ceiling. Empty is valid (channels may be unnamed; the
 * device falls back to its own rendering).
 *
 * Returns `{ ok: true, name }` or `{ ok: false, error }`.
 */
export function validateChannelName(input) {
  return validateName(input, "channel");
}

/**
 * Validate a contact display name.
 *
 * Same defect, same fix as `validateChannelName`: `encodeAddContact`
 * (and `protocol::encode_add_contact`) silently clamps to 32 bytes while
 * the contact-name input advertised `maxlength="64"`. Refused, never
 * truncated, with the byte count in the error.
 *
 * Returns `{ ok: true, name }` or `{ ok: false, error }`.
 */
export function validateContactName(input) {
  return validateName(input, "contact");
}

// Shared body of validateChannelName/validateContactName — identical rule,
// different field name in the error copy.
function validateName(input, label) {
  const name = input ?? "";
  const byteLen = new TextEncoder().encode(name).length;
  if (byteLen > MAX_NAME_LEN) {
    return { ok: false, error: `${label} name must be at most ${MAX_NAME_LEN} bytes (UTF-8); got ${byteLen} bytes` };
  }
  return { ok: true, name };
}

/**
 * Validate a MeshCore region name.
 * Mirrors upstream `RegionMap::is_name_char` and the 31-byte
 * `RegionEntry::name` ceiling, plus the v1 private-region rejection: the
 * leading `$` form is refused because upstream's private keystore is
 * unimplemented, so such a name could never derive a key. Whitespace padding
 * is trimmed; every remaining byte must be `-`, `$`, `#`, an ASCII digit, or
 * `>= 'A'` (which includes lowercase and UTF-8 bytes >= 0x80).
 *
 * Empty is rejected here — clearing is an explicit action (the UI's Clear
 * region button / `set-region --clear`), so a blank save cannot silently
 * remove a region the operator forgot was configured.
 *
 * Returns `{ ok: true, name }` or `{ ok: false, error }`.
 */
export function validateRegionName(input) {
  const name = (input ?? "").trim();
  if (name.length === 0) {
    return { ok: false, error: "region name is required (use Clear region to remove it)" };
  }
  const bytes = new TextEncoder().encode(name);
  if (bytes.length > REGION_NAME_MAX) {
    return { ok: false, error: `region name must be at most ${REGION_NAME_MAX} bytes; got ${bytes.length}` };
  }
  if (bytes[0] === 0x24) {
    return {
      ok: false,
      error: "private regions ('$') are not supported by MeshCore yet; use a public region name",
    };
  }
  for (let i = 0; i < bytes.length; i++) {
    const b = bytes[i];
    const allowed = b === 0x2d || b === 0x24 || b === 0x23 || (b >= 0x30 && b <= 0x39) || b >= 0x41;
    if (!allowed) {
      return {
        ok: false,
        error: `region name has an invalid character at byte ${i}; allowed: '-', '$', '#', digits, and 'A' or above`,
      };
    }
  }
  return { ok: true, name };
}

/**
 * Validate an admin PIN.
 * Mirrors the device-side `MAX_PIN_LEN` (16) bound that `encode_set_pin`
 * enforces (`protocol/src/provisioning.rs`) — at most 16 bytes UTF-8 (a BYTE
 * length, not a character count). Rejects an empty PIN rather than silently
 * setting a blank one; rejects an over-length PIN rather than silently
 * truncating it (the wire encoder would truncate, which would set a PIN the
 * user didn't intend — safer to refuse here).
 *
 * Deliberately does NOT return or echo the PIN in the result (it's a secret):
 * on success it returns only `{ ok: true }`, leaving the caller's own `pin`
 * reference as the single copy to send and then drop.
 *
 * Returns `{ ok: true }` or `{ ok: false, error }`.
 */
export function validatePin(input) {
  const pin = input ?? "";
  const byteLen = new TextEncoder().encode(pin).length;
  if (byteLen === 0) {
    return { ok: false, error: "PIN is required" };
  }
  if (byteLen > MAX_PIN_LEN) {
    return { ok: false, error: `PIN must be at most ${MAX_PIN_LEN} bytes (UTF-8); got ${byteLen} bytes` };
  }
  return { ok: true };
}

/**
 * Validate a room-server guest password.
 * Mirrors `resolve_guest_password`/`password_truncation_warning`
 * (`host/src/main.rs`): unlike `validatePin`, an EMPTY password is valid
 * ("leave empty for none" — the CLI's own interactive-prompt copy), and an
 * over-length password is not rejected outright, only flagged — `encodeAddRoom`
 * silently truncates to `MAX_ROOM_PASSWORD_LEN` (16) bytes for the
 * provisioning payload, matching the wire format's own byte budget.
 *
 * The WARNING boundary is one less than that, though:
 * `MAX_ROOM_PASSWORD_LEN` bytes is the provisioning-payload ceiling, but the
 * device's own room-login codec (`encode_anon_req_login`, `protocol/src/room.rs`)
 * always NUL-terminates the plaintext, so only `MAX_ROOM_PASSWORD_LEN - 1`
 * (15) password bytes ever reach the wire on login. Warning at
 * `> MAX_ROOM_PASSWORD_LEN` let a password of exactly 16 bytes provision
 * with no warning while silently operating as only its first 15 characters.
 *
 * Deliberately does NOT return or echo the password in the result (it's a
 * secret, same discipline as `validatePin`): on success it returns only
 * `{ ok: true, truncationWarning }`, leaving the caller's own `password`
 * reference as the single copy to send and then drop. `truncationWarning`
 * names only the byte counts, never the password value — same guarantee
 * `password_truncation_warning`'s doc comment makes.
 *
 * Returns `{ ok: true, truncationWarning: string | null }` (never `{ ok: false }`
 * — there is no rejectable input here, matching the CLI's own permissiveness).
 */
export function validateRoomPassword(input) {
  const password = input ?? "";
  const byteLen = new TextEncoder().encode(password).length;
  const effectiveLimit = MAX_ROOM_PASSWORD_LEN - 1;
  const truncationWarning =
    byteLen > effectiveLimit
      ? `guest password is ${byteLen} bytes; the device only uses the first ${effectiveLimit} and will truncate it`
      : null;
  return { ok: true, truncationWarning };
}

/**
 * Validate a screen-lock PIN.
 * Mirrors the device's decode-path rejection (`decode_set_lock_pin`,
 * `protocol::provisioning`) and `encodeSetLockPin`'s own caller contract
 * (`codec.js`): unlike the admin PIN (`validatePin`, which only enforces a
 * byte-length ceiling), the lock PIN must be **exactly** `LOCK_PIN_LEN` (4)
 * ASCII digits — not shorter, not longer, digits only. Rejects rather than
 * padding or truncating, so this is the client-side check that runs before
 * `encodeSetLockPin` would otherwise throw on the same input.
 *
 * Deliberately does NOT return or echo the PIN in the result (it's a
 * secret, same discipline as `validatePin`): on success it returns only
 * `{ ok: true }`, leaving the caller's own `pin` reference as the single
 * copy to send and then drop.
 *
 * Returns `{ ok: true }` or `{ ok: false, error }`.
 */
export function validateLockPin(input) {
  const pin = input ?? "";
  if (pin.length !== LOCK_PIN_LEN || !/^[0-9]+$/.test(pin)) {
    return { ok: false, error: `lock PIN must be exactly ${LOCK_PIN_LEN} digits (0-9)` };
  }
  return { ok: true };
}

/**
 * Validate a screen-lock idle timeout, in whole seconds.
 * Mirrors `LOCK_TIMEOUT_MIN_S..=LOCK_TIMEOUT_MAX_S` (`codec.js`, itself
 * mirroring `protocol::provisioning`'s screen-lock constants) — rejects
 * rather than clamping, matching `validatePin`'s reject-rather-than-coerce
 * posture: a value outside the bound is refused with the bound named, never
 * silently clamped into range.
 *
 * `input` may be a string (straight from an `<input>` field's `.value`) or
 * a number; anything that isn't a whole number, or is outside the bound, is
 * rejected.
 *
 * Returns `{ ok: true, timeoutS }` or `{ ok: false, error }`.
 */
export function validateLockTimeout(input) {
  const raw = typeof input === "string" ? input.trim() : input;
  if (raw === "" || raw === null || raw === undefined) {
    return { ok: false, error: "timeout is required" };
  }
  const timeoutS = Number(raw);
  if (!Number.isInteger(timeoutS)) {
    return { ok: false, error: `timeout must be a whole number of seconds; got ${JSON.stringify(input)}` };
  }
  if (timeoutS < LOCK_TIMEOUT_MIN_S || timeoutS > LOCK_TIMEOUT_MAX_S) {
    return {
      ok: false,
      error: `timeout must be between ${LOCK_TIMEOUT_MIN_S} and ${LOCK_TIMEOUT_MAX_S} seconds; got ${timeoutS}`,
    };
  }
  return { ok: true, timeoutS };
}
