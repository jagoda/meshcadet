// ready-marker.js — the provisioner page's half of firmware-core's
// client-facing readiness contract.
//
// `firmware-core/src/serial_rx.rs`'s `HOST_RX_ARMED_MARKER` is emitted on the
// device log AFTER the boot-time USB-Serial-JTAG pre-driver RX drain and
// BEFORE the firmware can be expected to handle a host frame. A client that
// may write during boot (a browser `port.open()` resets the chip, and its
// first frame used to follow within milliseconds) must wait for that exact
// substring before sending its first frame; firmware that predates the
// marker gets a bounded fallback in which the page sends anyway, preserving
// the old behavior instead of hanging forever.
//
// The detection and the two DIAG-line wordings live here — pure, DOM-free and
// host-tested (`ready-marker.test.mjs`) — rather than inside session.js, so
// the exact substring and the fallback budget are pinned against the
// firmware source. `session.js` only performs the bounded wait.
//
// No build step: plain ES module, loaded directly by the browser and by
// `node --test`.

/**
 * Exact readiness marker emitted by firmware-core (`HOST_RX_ARMED_MARKER`,
 * shipped in PR #262 / firmware `3dc710c`). Deliberately the literal
 * substring, not a prefix or a case-insensitive match: the firmware module
 * documents this as a client-facing contract and says it must not be
 * reworded, re-cased, or have extra text appended to the same line.
 *
 * `ready-marker.test.mjs` reads `firmware-core/src/serial_rx.rs` and fails if
 * the two ever drift.
 */
export const HOST_RX_ARMED_MARKER = "serial: host RX armed";

/**
 * How long `connect()`'s caller waits for the marker before falling back.
 *
 * Four seconds is deliberately generous for a normal ESP32 boot (the marker
 * is emitted during USB-Serial-JTAG driver install, well under a second on
 * the Heltec V4) while staying short enough that a device running firmware
 * that predates the marker does not look hung: the fallback still sends the
 * first frame, exactly as the page did before this wait existed. It is also
 * below the transport's 5 s `READ_STALL_TIMEOUT_MS`, so the readiness wait
 * always reaches its own, descriptive fallback instead of being pre-empted by
 * the generic "read stalled" diagnosis.
 */
export const READY_MARKER_FALLBACK_MS = 4_000;

/**
 * Decode a received buffer as one code point per byte (Latin-1), the same
 * mapping `diag-log.js` uses for raw serial traffic. This is not a UTF-8
 * decode on purpose: the stream is log text interleaved with binary frames,
 * and no byte may be dropped or shifted while searching for an ASCII marker.
 *
 * Accepts a `Uint8Array` (the session's accumulation buffer) or a string (for
 * tests/callers that already have text).
 */
export function decodeLogText(bytesOrText) {
  if (typeof bytesOrText === "string") {
    return bytesOrText;
  }
  let out = "";
  for (const byte of bytesOrText) {
    out += String.fromCharCode(byte);
  }
  return out;
}

/**
 * Whether the received buffer already contains firmware's exact readiness
 * marker. The buffer may hold boot banner noise and binary frame bytes on
 * either side; only the literal substring matters.
 */
export function containsHostRxArmedMarker(bytesOrText) {
  return decodeLogText(bytesOrText).includes(HOST_RX_ARMED_MARKER);
}

/**
 * The one DIAG line for each readiness outcome. Both outcomes are logged (a
 * fallback is not silent), and the seen case names how long the wait took so
 * a hardware session can be lined up with the device's own boot log.
 */
export function describeReadyMarkerOutcome({ seen, waitedMs, fallbackMs = READY_MARKER_FALLBACK_MS }) {
  if (seen) {
    return `saw "${HOST_RX_ARMED_MARKER}" after ${waitedMs} ms — device RX is armed`;
  }
  return (
    `"${HOST_RX_ARMED_MARKER}" not seen within ${waitedMs} ms ` +
    `(fallback ${fallbackMs} ms; firmware may predate the marker) — sending the first frame anyway`
  );
}
