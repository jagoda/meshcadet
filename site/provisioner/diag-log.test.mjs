// diag-log.test.mjs — host-side coverage for the provisioner page's pure
// diagnostic formatter. No DOM, no Web Serial, no browser: this file only
// checks that timestamps, escaped text, hex and the fixed event shapes stay
// stable, since a user is asked to copy the produced log back verbatim.
//
// Run directly (or via `node --test`):
//
//   node --test site/provisioner/diag-log.test.mjs

import test from "node:test";
import assert from "node:assert/strict";

import {
  escapeText,
  formatAttempt,
  formatError,
  formatEvent,
  formatHex,
  formatRxChunk,
  formatSignalRequest,
  formatSignals,
  formatSignalSample,
  formatTimestamp,
  formatTxFrame,
} from "./diag-log.js";

const AT = 1700000000123; // 2023-11-14T22:13:20.123Z

test("formatTimestamp is fixed-width UTC with milliseconds", () => {
  assert.equal(formatTimestamp(AT), "2023-11-14T22:13:20.123Z");
  assert.equal(formatTimestamp(0), "1970-01-01T00:00:00.000Z");
});

test("escapeText keeps printable ASCII and escapes CR/LF/TAB/backslash", () => {
  const bytes = Uint8Array.from([...new TextEncoder().encode("ESP-ROM:esp32s3"), 0x0d, 0x0a]);
  assert.equal(escapeText(bytes), "ESP-ROM:esp32s3\\r\\n");
  assert.equal(escapeText(Uint8Array.from([0x09])), "\\t");
  assert.equal(escapeText(Uint8Array.from([0x5c])), "\\\\");
  assert.equal(escapeText(Uint8Array.from([0x22, 0x27])), "\"'");
});

test("escapeText renders non-printable and high bytes as \\xNN, never drops them", () => {
  assert.equal(
    escapeText(Uint8Array.from([0x00, 0x1f, 0x7f, 0x80, 0xff])),
    "\\x00\\x1f\\x7f\\x80\\xff"
  );
});

test("formatHex is space-separated lower-case two-digit hex", () => {
  assert.equal(formatHex(Uint8Array.from([0x00, 0x0f, 0xa5, 0xff])), "00 0f a5 ff");
  assert.equal(formatHex(new Uint8Array(0)), "");
});

test("formatRxChunk shows byte count, escaped text and hex on separate lines", () => {
  const bytes = Uint8Array.from([0x4f, 0x4b, 0x0d, 0x0a]);
  assert.equal(
    formatRxChunk(AT, bytes),
    "[2023-11-14T22:13:20.123Z] RX 4 B\n" + "  text: OK\\r\\n\n" + "  hex : 4f 4b 0d 0a"
  );
});

test("formatTxFrame names the frame type, payload length and wire length", () => {
  assert.equal(
    formatTxFrame(AT, { frameType: 0x01, payloadLength: 0 }),
    "[2023-11-14T22:13:20.123Z] TX frame 0x01 payload 0 B (7 B on the wire)"
  );
  assert.equal(
    formatTxFrame(AT, { frameType: 0xab, payloadLength: 32 }),
    "[2023-11-14T22:13:20.123Z] TX frame 0xab payload 32 B (39 B on the wire)"
  );
});

test("formatAttempt carries attempt number and elapsed milliseconds", () => {
  assert.equal(
    formatAttempt(AT, { attempt: 7, elapsedMs: 3012, frameType: 0x01 }),
    "[2023-11-14T22:13:20.123Z] RETRY attempt 7 for frame 0x01 (3012 ms elapsed)"
  );
});

test("formatSignals reports every line in a fixed order and distinguishes unknown from false", () => {
  assert.equal(
    formatSignals({
      dataTerminalReady: true,
      requestToSend: false,
      dataSetReady: true,
      clearToSend: false,
      dataCarrierDetect: true,
      ringIndicator: false,
    }),
    "DTR=true RTS=false DSR=true CTS=false DCD=true RI=false"
  );
  assert.equal(formatSignals({ dataTerminalReady: false }), "DTR=false RTS=? DSR=? CTS=? DCD=? RI=?");
  assert.equal(formatSignals(null), "DTR=? RTS=? DSR=? CTS=? DCD=? RI=?");
});

test("formatSignalRequest lists only the lines the caller actually changed", () => {
  assert.equal(
    formatSignalRequest({ dataTerminalReady: false, requestToSend: true }),
    "DTR=false RTS=true"
  );
  assert.equal(formatSignalRequest({}), "(no lines)");
  assert.equal(formatSignalRequest(null), "(no lines)");
});

test("formatSignalSample labels the phase the sample was taken after", () => {
  assert.equal(
    formatSignalSample(AT, "immediately after open()", {
      dataTerminalReady: true,
      requestToSend: true,
      dataSetReady: false,
      clearToSend: false,
      dataCarrierDetect: false,
      ringIndicator: false,
    }),
    "[2023-11-14T22:13:20.123Z] SIGNALS immediately after open(): " +
      "DTR=true RTS=true DSR=false CTS=false DCD=false RI=false"
  );
});

test("formatEvent and formatError keep log lines one-line and copy-pasteable", () => {
  assert.equal(
    formatEvent(AT, "ACTION", "release reset"),
    "[2023-11-14T22:13:20.123Z] ACTION release reset"
  );
  assert.equal(
    formatError(AT, "QUERY_STATUS", new Error("timeout waiting for response frame")),
    "[2023-11-14T22:13:20.123Z] ERROR QUERY_STATUS: timeout waiting for response frame"
  );
  assert.equal(
    formatError(AT, "QUERY_STATUS", "plain string"),
    "[2023-11-14T22:13:20.123Z] ERROR QUERY_STATUS: plain string"
  );
});
