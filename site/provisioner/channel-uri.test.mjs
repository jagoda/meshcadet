// channel-uri.test.mjs — regression coverage for channel-uri.js's
// `buildChannelUri`/`parseChannelUri`, checked against the SAME fixtures as
// contact-uri.test.mjs and host/src/main.rs's own `#[cfg(test)]` module
// (`url_encode_passes_unreserved`, `url_encode_escapes_space_and_reserved`,
// `url_encode_escapes_utf8_multibyte`, `channel_uri_golden_string`,
// `channel_uri_round_trips_through_the_host_cli_parser`) — this is what
// makes the "reuses contact-uri.js's encoder" claim a checked fact rather
// than just an assertion in a comment.
//
// Plain `node`, zero dependencies (no package.json), matching
// contact-uri.test.mjs's build-step-free posture. Run directly:
//
//   node site/provisioner/channel-uri.test.mjs

import assert from "node:assert/strict";
import { buildChannelUri, parseChannelUri } from "./channel-uri.js";
import { urlEncode } from "./contact-uri.js";

let checks = 0;
function eq(actual, expected, label) {
  assert.equal(actual, expected, label);
  checks++;
}
function ok(cond, label) {
  assert.ok(cond, label);
  checks++;
}
function throws(fn, pattern, label) {
  assert.throws(fn, pattern, label);
  checks++;
}

// ── urlEncode fixture parity with contact-uri.test.mjs ────────────────────
//
// Same three fixtures, same expected strings — the channel URI's `name=`
// value is produced by the identical encoder, so if either side ever changes
// its unreserved set or escaping, both test files fail together.

// Mirrors url_encode_passes_unreserved (host/src/main.rs).
eq(urlEncode("MeshCadet-AB_1.2~3"), "MeshCadet-AB_1.2~3", "unreserved set passes through unchanged");

// Mirrors url_encode_escapes_space_and_reserved (host/src/main.rs).
eq(urlEncode("Mom & Dad"), "Mom%20%26%20Dad", "space and & escaped");
eq(urlEncode("a=b#c"), "a%3Db%23c", "= and # escaped");

// Mirrors url_encode_escapes_utf8_multibyte (host/src/main.rs): "é" is
// U+00E9 -> UTF-8 0xC3 0xA9, encoded byte-by-byte (not code-point-by-code-
// point) to match Rust's `s.as_bytes()` iteration.
eq(urlEncode("é"), "%C3%A9", "UTF-8 multibyte escaped byte-for-byte");

// ── buildChannelUri: golden strings ──────────────────────────────────────
//
// Byte-for-byte the fixtures host/src/main.rs's `channel_uri_golden_string`
// and `channel_uri_round_trips_through_the_host_cli_parser` pin, so the JS
// builder and the Rust builder cannot drift.

{
  const secret = "ab".repeat(32); // 64 hex chars -> 256-bit
  eq(
    buildChannelUri("Family", secret),
    `meshcadet://channel/add?name=Family&secret=${"ab".repeat(32)}`,
    "byte-identical to host_cli's channel_uri_golden_string"
  );
}

{
  const secret = "cd".repeat(16); // 32 hex chars -> 128-bit
  eq(
    buildChannelUri("Mom & Dad's Channel", secret),
    `meshcadet://channel/add?name=Mom%20%26%20Dad%27s%20Channel&secret=${"cd".repeat(16)}`,
    "byte-identical to host_cli's channel_uri_round_trips fixture"
  );
}

// Shape parity with contact-uri.js's buildRoomUri: same name encoding
// fragment (the SAME "Mom & Dad's Lobby" fixture contact-uri.test.mjs uses),
// only the scheme/path and parameter names differ.
{
  const roomFixtureName = "Mom & Dad's Lobby";
  const uri = buildChannelUri(roomFixtureName, "11".repeat(32));
  ok(
    uri.includes("name=Mom%20%26%20Dad%27s%20Lobby"),
    "channel URI reuses contact-uri.js's exact name encoding for the shared fixture"
  );
  eq(
    uri.slice("meshcadet://channel/add?name=".length).split("&")[0],
    urlEncode(roomFixtureName),
    "name= segment is exactly urlEncode(name)"
  );
}

// The scheme is meshcadet://, never meshcore:// — a MeshCore companion must
// not mistake a channel invite for its own contact/add URI (ADR-0019 §D9b).
{
  const uri = buildChannelUri("Family", "ab".repeat(32));
  ok(uri.startsWith("meshcadet://channel/add?"), "starts with meshcadet://channel/add?");
  ok(!uri.startsWith("meshcore://"), "deliberately not the meshcore:// scheme");
}

// Uppercase input is rendered lowercase: the URI format is lowercase hex.
{
  eq(
    buildChannelUri("Family", "AB".repeat(32)),
    `meshcadet://channel/add?name=Family&secret=${"ab".repeat(32)}`,
    "an uppercase secret is rendered lowercase in the URI"
  );
}

// An empty name is legal (channels may be unnamed) and round-trips.
{
  eq(parseChannelUri(buildChannelUri("", "ab".repeat(16))).name, "", "empty name round-trips");
}

// ── Round trips: build -> parse -> identical name and secret ─────────────
//
// Covers every character class the URI must survive: ASCII, spaces, `&`,
// `=`, `#`, `%`, `+`, multi-byte UTF-8 (2-, 3- and 4-byte sequences), and
// both secret widths.

const ROUND_TRIP_NAMES = [
  "Family",
  "Mom & Dad",
  "a=b#c",
  "100% + more",
  "Café",
  "家族", // 3-byte UTF-8 sequences
  "Scouts 🏕", // 4-byte UTF-8 sequence
];

for (const name of ROUND_TRIP_NAMES) {
  for (const secret of ["ab".repeat(16), "cd".repeat(32)]) {
    const uri = buildChannelUri(name, secret);
    const parsed = parseChannelUri(uri);
    eq(parsed.name, name, `round-trip preserves name ${JSON.stringify(name)}`);
    eq(parsed.secretHex, secret, `round-trip preserves ${secret.length / 2}-byte secret for ${JSON.stringify(name)}`);
    ok(!uri.includes(" "), `URI for ${JSON.stringify(name)} contains no raw spaces`);
  }
}

// ── Parsing: accepted shapes ─────────────────────────────────────────────

// Both 32-hex (128-bit) and 64-hex (256-bit) secrets are accepted.
{
  const short = parseChannelUri(`meshcadet://channel/add?name=x&secret=${"0f".repeat(16)}`);
  eq(short.secretHex.length, 32, "32-hex (128-bit) secret is accepted");
  const long = parseChannelUri(`meshcadet://channel/add?name=x&secret=${"0f".repeat(32)}`);
  eq(long.secretHex.length, 64, "64-hex (256-bit) secret is accepted");
}

// Query parameters may appear in any order; an unknown parameter is ignored
// (same tolerance policy as parse_contact_uri, host/src/main.rs).
{
  const parsed = parseChannelUri(`meshcadet://channel/add?secret=${"ab".repeat(32)}&extra=1&name=Z`);
  eq(parsed.name, "Z", "parameter order is tolerated");
  eq(parsed.secretHex, "ab".repeat(32), "the secret is found regardless of position");
}

// Percent-escapes decode case-insensitively, and `+` stays a literal plus
// (a URI query component is not an HTML form body).
{
  const parsed = parseChannelUri(`meshcadet://channel/add?name=A%2bb%c3%a9&secret=${"ab".repeat(32)}`);
  eq(parsed.name, "A+bé", "mixed-case percent escapes decode; + is literal");
}

// ── Parsing: rejections ──────────────────────────────────────────────────

// Uppercase hex is rejected (the format is explicitly lowercase).
{
  throws(
    () => parseChannelUri(`meshcadet://channel/add?name=x&secret=${"AB".repeat(32)}`),
    /lowercase hex/,
    "uppercase hex secret is rejected"
  );
  throws(
    () => parseChannelUri(`meshcadet://channel/add?name=x&secret=${"aB".repeat(32)}`),
    /lowercase hex/,
    "mixed-case hex secret is rejected"
  );
}

// Wrong scheme/path — including the upstream MeshCore contact URI.
{
  throws(
    () => parseChannelUri(`meshcore://channel/add?name=x&secret=${"ab".repeat(32)}`),
    /not a meshcadet:\/\/channel\/add URI/,
    "meshcore:// channel URI is rejected"
  );
  throws(
    () => parseChannelUri(`meshcadet://contact/add?name=x&secret=${"ab".repeat(32)}`),
    /not a meshcadet:\/\/channel\/add URI/,
    "meshcadet://contact/add URI is rejected"
  );
  throws(
    () => parseChannelUri(`meshcore://contact/add?name=x&public_key=${"ab".repeat(32)}&type=1`),
    /not a meshcadet:\/\/channel\/add URI/,
    "upstream meshcore://contact/add URI is rejected"
  );
}

// Missing required parameters.
{
  throws(() => parseChannelUri(`meshcadet://channel/add?secret=${"ab".repeat(32)}`), /missing name/, "missing name is rejected");
  throws(() => parseChannelUri("meshcadet://channel/add?name=x"), /missing secret/, "missing secret is rejected");
}

// A secret of the wrong length is not a channel secret at all.
{
  throws(
    () => parseChannelUri(`meshcadet://channel/add?name=x&secret=${"ab".repeat(15)}`),
    /32 hex characters/,
    "30-hex secret is rejected"
  );
  throws(
    () => parseChannelUri(`meshcadet://channel/add?name=x&secret=${"ab".repeat(33)}`),
    /32 hex characters/,
    "66-hex secret is rejected"
  );
}

// Malformed percent-encoding is refused, never silently passed through.
{
  throws(() => parseChannelUri(`meshcadet://channel/add?name=%zz&secret=${"ab".repeat(32)}`), /percent-escape/, "invalid percent-escape is rejected");
  throws(() => parseChannelUri(`meshcadet://channel/add?name=%4&secret=${"ab".repeat(32)}`), /percent-escape/, "truncated percent-escape is rejected");
  throws(() => parseChannelUri(`meshcadet://channel/add?name=café&secret=${"ab".repeat(32)}`), /percent-encoding/, "raw non-ASCII is rejected");
}

// No default/primary parameter is ever emitted: a share URI must not
// silently re-point the recipient's default channel.
{
  const uri = buildChannelUri("Family", "ab".repeat(32));
  ok(!uri.includes("primary"), "channel URI never carries a primary parameter");
  ok(!uri.includes("default"), "channel URI never carries a default parameter");
  ok(!uri.includes("bits"), "channel URI never carries a bits parameter");
}

console.log(`channel-uri.test: OK — ${checks} check(s) passed.`);
