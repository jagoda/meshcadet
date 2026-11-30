// channel-uri.js — MeshCadet channel share URI construction and parsing.
//
// A channel share URI is:
//
//   meshcadet://channel/add?name=<pct-encoded>&secret=<32-or-64-lowercase-hex>
//
// It reuses contact-uri.js's `urlEncode` (itself a byte-for-byte port of
// `url_encode` in host/src/main.rs) and the same `build*`/`parse*` module
// shape as the contact/room share code, so all three encoders/decoders agree
// byte-for-byte. Unlike a contact/room URI it carries a SECRET: a channel
// secret is the membership token itself (128/256 bits, unspeakable), so it
// can only be shared as the artifact — see ADR-0019 §D9b for why this is a
// deliberate departure from ADR-0002 §7's no-password-in-room-URI rule.
//
// Scheme: deliberately `meshcadet://`, not `meshcore://`. A MeshCore
// companion must never mistake a MeshCadet channel invite for one of its own
// `contact/add` URIs; an unknown scheme is ignored rather than mis-parsed,
// and `meshcore://contact/add` stays untouched (ADR-0019 §D9b).
//
// No `bits` parameter: the hex length already encodes 128 vs 256 bit. No
// `primary`/`default` parameter: the default channel is a local policy
// choice on each device, and a share URI must not silently re-point the
// recipient's default.
//
// DOM-free (like contact-uri.js) so it is importable — and testable — in
// plain `node` without a browser (see channel-uri.test.mjs).
//
// No build step: plain ES module, loaded directly by the browser or by
// `node` for the test.

import { urlEncode } from "./contact-uri.js";

const CHANNEL_URI_PREFIX = "meshcadet://channel/add?";

// 32 hex chars = 16-byte (128-bit) secret; 64 hex chars = 32-byte (256-bit)
// secret. Lowercase only — this is the URI format's stated shape, and a
// parser that accepted uppercase too would make one channel shareable in two
// byte-different strings.
const SECRET_HEX_RE = /^[0-9a-f]+$/;
const SECRET_HEX_LENGTHS = new Set([32, 64]);

/**
 * Build the `meshcadet://channel/add?name=&secret=` share URI for a channel.
 * Mirrors `build_room_add_uri` (`host/src/main.rs`): same argument order
 * (name first), same percent-encoded name, same plain concatenation — only
 * the scheme/path and the `secret` parameter differ. The secret is rendered
 * lowercase, which is the format both parsers require; an empty name is
 * legal (channels may be unnamed) and renders as `name=`.
 */
export function buildChannelUri(name, secretHex) {
  return `${CHANNEL_URI_PREFIX}name=${urlEncode(name ?? "")}&secret=${String(secretHex ?? "").toLowerCase()}`;
}

/**
 * Parse a `meshcadet://channel/add?name=&secret=` URI — the exact inverse of
 * `buildChannelUri`. Query parameters may appear in any order; an
 * unrecognized parameter is silently ignored rather than erroring (the same
 * tolerance policy `parse_contact_uri` applies, host/src/main.rs).
 *
 * Rejects, rather than normalizing: a wrong scheme/path (`meshcore://...`
 * included — that is a different, upstream format), a missing `name` or
 * `secret`, a secret that is not lowercase hex, and a secret whose length is
 * neither 32 nor 64 hex characters. The secret length is what encodes
 * 128 vs 256 bit, so a value outside {32, 64} is not a secret either consumer
 * could provision.
 *
 * Returns `{ name, secretHex }`. Throws a plain `Error` on any rejection.
 */
export function parseChannelUri(uri) {
  if (typeof uri !== "string" || !uri.startsWith(CHANNEL_URI_PREFIX)) {
    throw new Error(`not a meshcadet://channel/add URI: ${uri}`);
  }
  let name = null;
  let secretHex = null;
  for (const pair of uri.slice(CHANNEL_URI_PREFIX.length).split("&")) {
    if (pair === "") {
      continue;
    }
    const eq = pair.indexOf("=");
    if (eq === -1) {
      throw new Error(`malformed query parameter: ${pair}`);
    }
    const key = pair.slice(0, eq);
    const value = pair.slice(eq + 1);
    if (key === "name") {
      name = urlDecode(value);
    } else if (key === "secret") {
      secretHex = value;
    }
    // Unrecognized parameter — ignored, not an error.
  }
  if (name === null) {
    throw new Error("missing name parameter");
  }
  if (secretHex === null) {
    throw new Error("missing secret parameter");
  }
  if (!SECRET_HEX_RE.test(secretHex)) {
    throw new Error(`secret must be lowercase hex characters only (0-9, a-f); got ${JSON.stringify(secretHex)}`);
  }
  if (!SECRET_HEX_LENGTHS.has(secretHex.length)) {
    throw new Error(
      `secret must be 32 hex characters (128-bit) or 64 hex characters (256-bit); got ${secretHex.length}`
    );
  }
  return { name, secretHex };
}

const PERCENT_RE = /^[0-9a-fA-F]{2}$/;

/**
 * Percent-decode a URI query-component value — the inverse of
 * `contact-uri.js`'s `urlEncode`, mirroring `url_decode` in
 * host/src/main.rs. `+` is NOT treated as a space (this is a URI query
 * component, not an HTML form body; `urlEncode` renders a literal `+` as
 * `%2B`, so the two directions stay symmetric). Percent-escapes must be
 * `%` followed by exactly two hex digits (either case — `urlEncode` emits
 * uppercase, but decoding is permitted to be lenient about case, exactly as
 * Rust's `u8::from_str_radix` is). The decoded bytes must be valid UTF-8.
 */
function urlDecode(str) {
  const bytes = [];
  for (let i = 0; i < str.length; i++) {
    const ch = str[i];
    if (ch === "%") {
      const hex = str.slice(i + 1, i + 3);
      if (!PERCENT_RE.test(hex)) {
        throw new Error(`urlDecode: invalid percent-escape %${hex}`);
      }
      bytes.push(parseInt(hex, 16));
      i += 2;
    } else {
      // `urlEncode` only ever emits ASCII for unescaped bytes, so any
      // literal non-`%` character here is a single UTF-16 code unit of an
      // ASCII byte. A raw non-ASCII character would not have been produced
      // by the encoder; reject it via the UTF-8 round-trip below rather than
      // silently passing UTF-16 through.
      const code = str.charCodeAt(i);
      if (code > 0x7f) {
        throw new Error(`urlDecode: raw non-ASCII character at index ${i}; expected percent-encoding`);
      }
      bytes.push(code);
    }
  }
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(Uint8Array.from(bytes));
  } catch (err) {
    throw new Error(`urlDecode: decoded bytes are not valid UTF-8: ${err.message}`);
  }
}
