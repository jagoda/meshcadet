// ready-marker.test.mjs — host-side coverage for the provisioner's readiness
// marker contract.
//
// The exact substring is a firmware-defined, client-facing contract
// (`firmware-core/src/serial_rx.rs`'s `HOST_RX_ARMED_MARKER`): the web
// provisioner must wait for it before sending its first frame, and the
// fallback for firmware that predates it must stay bounded (≤ 4 s) and still
// send. These are pure detection/wording decisions — no fake port, no timers,
// no DOM — so every branch (and the firmware string itself) is pinned here.
//
// Run directly (or via `node --test`):
//
//   node --test site/provisioner/ready-marker.test.mjs

import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import {
  HOST_RX_ARMED_MARKER,
  READY_MARKER_FALLBACK_MS,
  containsHostRxArmedMarker,
  decodeLogText,
  describeReadyMarkerOutcome,
} from "./ready-marker.js";

const encoder = new TextEncoder();

test("the marker is firmware-core's exact HOST_RX_ARMED_MARKER substring", () => {
  const firmwareSource = readFileSync(
    new URL("../../firmware-core/src/serial_rx.rs", import.meta.url),
    "utf8"
  );
  assert.match(
    firmwareSource,
    /pub const HOST_RX_ARMED_MARKER: &str = "serial: host RX armed";/,
    "firmware-core's client-facing marker constant changed — update ready-marker.js in lockstep"
  );
  assert.equal(HOST_RX_ARMED_MARKER, "serial: host RX armed");
});

test("the firmware fallback budget is bounded at 4 s and non-zero", () => {
  assert.ok(READY_MARKER_FALLBACK_MS > 0);
  assert.ok(READY_MARKER_FALLBACK_MS <= 4_000, `fallback must be <= 4 s, got ${READY_MARKER_FALLBACK_MS}`);
});

test("decodeLogText maps one byte to one code point, losslessly", () => {
  assert.equal(decodeLogText(Uint8Array.from([0x4f, 0x4b, 0x0d, 0x0a, 0xff])), "OK\r\n\u00ff");
  assert.equal(decodeLogText("already text"), "already text");
});

test("detects the exact marker inside a normal ESP-IDF log prefix and suffix", () => {
  const bytes = encoder.encode(
    "I (412) boot: ESP-IDF v5.2\nI (904) meshcadet: serial: host RX armed\nI (905) next line\n"
  );
  assert.equal(containsHostRxArmedMarker(bytes), true);
});

test("detects the marker when the buffer is the exact marker alone", () => {
  assert.equal(containsHostRxArmedMarker(encoder.encode(HOST_RX_ARMED_MARKER)), true);
  assert.equal(containsHostRxArmedMarker(HOST_RX_ARMED_MARKER), true);
});

test("does not accept near-misses, other casing, or a partial marker", () => {
  const nearMisses = [
    "serial: host rx armed",
    "SERIAL: host RX armed",
    "serial: host RX arm",
    "serial:host RX armed",
    "device ready",
  ];
  for (const text of nearMisses) {
    assert.equal(containsHostRxArmedMarker(text), false, `must not match ${JSON.stringify(text)}`);
  }
});

test("a longer log line that contains the exact substring is still a match", () => {
  assert.equal(containsHostRxArmedMarker("serial: host RX armed\n"), true);
  assert.equal(containsHostRxArmedMarker(`I (9) app: ${HOST_RX_ARMED_MARKER} extra`), true);
});

test("a marker split across concatenated chunks is detected once the buffer is joined", () => {
  const full = `I (900) boot: ${HOST_RX_ARMED_MARKER}`;
  const split = 17;
  const joined = encoder.encode(full.slice(0, split));
  const tail = encoder.encode(full.slice(split));
  assert.equal(containsHostRxArmedMarker(joined), false);
  const merged = new Uint8Array(joined.length + tail.length);
  merged.set(joined, 0);
  merged.set(tail, joined.length);
  assert.equal(containsHostRxArmedMarker(merged), true);
});

test("the seen outcome names the marker and the elapsed wait", () => {
  const line = describeReadyMarkerOutcome({ seen: true, waitedMs: 812 });
  assert.match(line, /serial: host RX armed/);
  assert.match(line, /after 812 ms/);
  assert.match(line, /RX is armed/);
});

test("the fallback outcome says it is still sending and why", () => {
  const line = describeReadyMarkerOutcome({ seen: false, waitedMs: 4_000, fallbackMs: 4_000 });
  assert.match(line, /serial: host RX armed/);
  assert.match(line, /not seen within 4000 ms/);
  assert.match(line, /fallback 4000 ms/);
  assert.match(line, /sending the first frame anyway/);
});
