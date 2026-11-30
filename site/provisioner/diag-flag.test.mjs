// diag-flag.test.mjs — host-side coverage for the provisioner page's
// developer-only diagnostic-log switch.
//
// The switch is one pure decision (`isDiagnosticLogEnabled(hash)`) plus a
// one-shot `location.hash` read. This file pins the exact-match table — an
// accidental prefix/loose match would silently turn on a log that records
// every received byte — and statically constrains the URL surface of
// `diag-flag.js` to a read of `.hash`: no query string, no navigation, no
// history writes, so the ADR-0007 "secrets never go into the URL" invariant
// stays intact.
//
// Plain `node`, zero dependencies. Run directly (or via `node --test`):
//
//   node --test site/provisioner/diag-flag.test.mjs

import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import {
  DIAGNOSTIC_LOG_HASH,
  isDiagnosticLogEnabled,
  readDiagnosticLogHash,
} from "./diag-flag.js";

test("DIAGNOSTIC_LOG_HASH is the documented exact fragment", () => {
  assert.equal(DIAGNOSTIC_LOG_HASH, "#diagnostic_log");
});

// Table: [human label, value as the DOM reports it, expected decision].
// `undefined`/`null` stand in for "no location at all" in the wrapper; the
// parser itself receives the value verbatim and must fail closed on every
// non-exact value.
const HASH_CASES = [
  ["exact fragment enables", "#diagnostic_log", true],
  ["no fragment is off", "", false],
  ["undefined hash is off", undefined, false],
  ["null hash is off", null, false],
  ["near-miss #diagnostic is off", "#diagnostic", false],
  ["near-miss #diag is off", "#diag", false],
  ["wrong case #Diagnostic_Log is off", "#Diagnostic_Log", false],
  ["query-looking #diagnostic_log=1 is off", "#diagnostic_log=1", false],
  ["path-looking #diagnostic_log/extra is off", "#diagnostic_log/extra", false],
  ["leading # missing is off", "diagnostic_log", false],
  ["old query trigger ?diag=1 is off", "?diag=1", false],
  ["repeated # is off", "#diagnostic_log#again", false],
  ["leading whitespace is off", " #diagnostic_log", false],
  ["trailing whitespace is off", "#diagnostic_log ", false],
  ["uppercase fragment is off", "#DIAGNOSTIC_LOG", false],
];

for (const [label, hash, expected] of HASH_CASES) {
  test(`${label} (${JSON.stringify(hash)})`, () => {
    assert.equal(isDiagnosticLogEnabled(hash), expected);
  });
}

test("readDiagnosticLogHash returns the injected location's hash verbatim", () => {
  assert.equal(readDiagnosticLogHash({ hash: "#diagnostic_log" }), "#diagnostic_log");
  assert.equal(readDiagnosticLogHash({ hash: "" }), "");
  assert.equal(readDiagnosticLogHash({ hash: 42 }), "");
  assert.equal(readDiagnosticLogHash({}), "");
  assert.equal(readDiagnosticLogHash(null), "");
});

test("readDiagnosticLogHash defaults to globalThis.location and fails closed", () => {
  const original = Object.getOwnPropertyDescriptor(globalThis, "location");
  try {
    Object.defineProperty(globalThis, "location", {
      value: { hash: "#diagnostic_log" },
      configurable: true,
    });
    assert.equal(readDiagnosticLogHash(), "#diagnostic_log");
    assert.equal(isDiagnosticLogEnabled(readDiagnosticLogHash()), true);

    Object.defineProperty(globalThis, "location", {
      value: { hash: "#diagnostic" },
      configurable: true,
    });
    assert.equal(isDiagnosticLogEnabled(readDiagnosticLogHash()), false);

    Object.defineProperty(globalThis, "location", {
      value: undefined,
      configurable: true,
    });
    assert.equal(readDiagnosticLogHash(), "");
  } finally {
    if (original) {
      Object.defineProperty(globalThis, "location", original);
    } else {
      delete globalThis.location;
    }
  }
});

test("diag-flag.js's URL surface is a read of .hash only", () => {
  const source = readFileSync(new URL("./diag-flag.js", import.meta.url), "utf-8");
  // Strip line comments so prose explaining what is NOT read cannot satisfy
  // (or trip) the code-level assertions below.
  const code = source
    .split("\n")
    .map((line) => line.replace(/\/\/.*$/, ""))
    .join("\n");

  assert.match(code, /location\?\.\s*hash|location\.hash/);
  assert.doesNotMatch(code, /URLSearchParams/);
  assert.doesNotMatch(code, /history\s*\./);
  assert.doesNotMatch(code, /location\s*\.\s*(?:hash|href|search|pathname|assign|replace|reload)\s*=[^=]/);
  assert.doesNotMatch(code, /location\s*\.\s*(?:href|search|pathname|assign|replace|reload)\b/);
  assert.doesNotMatch(code, /(?:window|globalThis|document)\s*\.\s*location\s*=[^=]/);
});
