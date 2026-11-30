// diag-log.js — pure text formatting for the provisioner page's developer-only
// diagnostic log (enabled by the exact `#diagnostic_log` URL fragment; see
// diag-flag.js).
//
// Deliberately dependency-free and DOM-free: this module turns a timestamp,
// a direction/event label and (for received bytes) a `Uint8Array` into one
// line of human-readable text. `session.js` calls it from its transport
// hooks; `provisioner.js` calls it for the manual diagnostic actions. It is
// host-tested with plain `node --test` (diag-log.test.mjs) — no browser, no
// Web Serial, no DOM.
//
// Why both escaped text and hex: an ESP32 boot banner ("ESP-ROM:esp32s3-…",
// "rst:0x15 …", "I (26) boot: …") proves the chip reset and shows how far
// the firmware got. Escaped text makes that readable without a terminal
// mangling CR/LF; hex makes every other byte (binary frames, partial frames,
// non-ASCII log output) unambiguous. Neither alone is enough to tell "the
// app is up but silent" from "the chip is sitting in the ROM bootloader".
//
// No build step: plain ES module, loaded directly by the browser and by
// `node --test`.

/**
 * ISO-8601 UTC timestamp with millisecond precision, e.g.
 * `2026-09-24T12:34:56.789Z` — fixed-width and unambiguous in a log a user
 * is asked to copy/paste back. UTC rather than local time so a report from
 * another machine can be lined up with kernel logs.
 */
export function formatTimestamp(atMs) {
  return new Date(atMs).toISOString();
}

/**
 * Render bytes as a single-line escaped string: printable ASCII is kept
 * verbatim, CR/LF/TAB become the two-character escapes `\r`/`\n`/`\t` (so a
 * multi-line boot banner stays on one log line and is readable as text),
 * backslash becomes `\\`, and every other byte becomes `\xNN`.
 *
 * Latin-1-style byte-to-code-point mapping (one byte in, one code point
 * out), not `TextDecoder("utf-8")`: this is diagnostic output over a binary
 * protocol stream, so no byte sequence may be dropped or replaced, and a
 * UTF-8 decode of a partial multi-byte character must not shift the
 * following bytes.
 */
export function escapeText(bytes) {
  let out = "";
  for (const b of bytes) {
    if (b === 0x0d) out += "\\r";
    else if (b === 0x0a) out += "\\n";
    else if (b === 0x09) out += "\\t";
    else if (b === 0x5c) out += "\\\\";
    else if (b >= 0x20 && b <= 0x7e) out += String.fromCharCode(b);
    else out += `\\x${b.toString(16).padStart(2, "0")}`;
  }
  return out;
}

/** Render bytes as space-separated, lower-case, two-digit hex (`00 1f ff`). */
export function formatHex(bytes) {
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join(" ");
}

/**
 * One received chunk, as three lines:
 *
 *   [2026-09-24T12:34:56.789Z] RX 12 B
 *     text: ESP-ROM:esp32s3\r\n
 *     hex : 45 53 50 2d 52 4f 4d …
 *
 * `bytes` is the exact chunk a single `reader.read()` returned — not the
 * merged accumulation buffer — so chunk boundaries and arrival timing stay
 * visible.
 */
export function formatRxChunk(atMs, bytes) {
  return (
    `[${formatTimestamp(atMs)}] RX ${bytes.length} B\n` +
    `  text: ${escapeText(bytes)}\n` +
    `  hex : ${formatHex(bytes)}`
  );
}

/**
 * One frame written to the port. Logged before `writer.write()` settles, so
 * a write that never completes still shows up in the log as an attempted
 * send. `wireLength` is the encoded frame length (7-byte header/CRC plus
 * payload).
 */
export function formatTxFrame(atMs, { frameType, payloadLength }) {
  return (
    `[${formatTimestamp(atMs)}] TX frame 0x${frameType.toString(16).padStart(2, "0")} ` +
    `payload ${payloadLength} B (${payloadLength + 7} B on the wire)`
  );
}

/** One retry attempt for a command, with elapsed time since the command started. */
export function formatAttempt(atMs, { attempt, elapsedMs, frameType }) {
  return (
    `[${formatTimestamp(atMs)}] RETRY attempt ${attempt} for frame ` +
    `0x${frameType.toString(16).padStart(2, "0")} (${elapsedMs} ms elapsed)`
  );
}

const SIGNAL_LABELS = [
  ["dataTerminalReady", "DTR"],
  ["requestToSend", "RTS"],
  ["dataSetReady", "DSR"],
  ["clearToSend", "CTS"],
  ["dataCarrierDetect", "DCD"],
  ["ringIndicator", "RI"],
];

/**
 * Render a `SerialPort.getSignals()` result in a fixed, readable order.
 * Missing/undefined fields render as `?` rather than `false`, so "the
 * browser did not report this line" is distinguishable from a real low
 * line.
 */
export function formatSignals(signals) {
  return SIGNAL_LABELS.map(([key, label]) => {
    const value = signals ? signals[key] : undefined;
    return `${label}=${value === true ? "true" : value === false ? "false" : "?"}`;
  }).join(" ");
}

/**
 * Render only the keys present in a `setSignals()` request, e.g.
 * `DTR=false RTS=true` — omitting the four lines the caller did not touch
 * avoids implying this page changed them.
 */
export function formatSignalRequest(signals) {
  const parts = [];
  for (const [key, label] of SIGNAL_LABELS) {
    if (signals && Object.prototype.hasOwnProperty.call(signals, key)) {
      parts.push(`${label}=${signals[key] ? "true" : "false"}`);
    }
  }
  return parts.length === 0 ? "(no lines)" : parts.join(" ");
}

/** A `getSignals()` sample, labelled with the step it was taken after. */
export function formatSignalSample(atMs, phase, signals) {
  return `[${formatTimestamp(atMs)}] SIGNALS ${phase}: ${formatSignals(signals)}`;
}

/** A free-form event line: `[ts] ACTION <detail>`. */
export function formatEvent(atMs, event, detail) {
  return `[${formatTimestamp(atMs)}] ${event} ${detail}`;
}

/** An error line: `[ts] ERROR <context>: <message>`. */
export function formatError(atMs, context, err) {
  const message = err && typeof err.message === "string" ? err.message : String(err);
  return `[${formatTimestamp(atMs)}] ERROR ${context}: ${message}`;
}
