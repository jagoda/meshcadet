// link-health.test.mjs — host-side coverage for the provisioner's two
// re-enumeration/dead-handle decisions. Pure functions only: no fake port,
// no timers, no DOM. These guard the safety-critical behavior that stops the
// page retrying against a device that has stopped answering entirely (the
// "host needed a reboot" failure mode), so every branch is pinned here.
//
// Run directly (or via `node --test`):
//
//   node --test site/provisioner/link-health.test.mjs

import test from "node:test";
import assert from "node:assert/strict";

import {
  REENUMERATION_WINDOW_MS,
  describeLinkSilence,
  shouldSuspectReenumeration,
} from "./link-health.js";

const CONNECTED = 1_000_000;
const WINDOW = 3_000;

test("suspects re-enumeration only after a command has been silent for the whole window", () => {
  assert.equal(
    shouldSuspectReenumeration({
      nowMs: CONNECTED + WINDOW,
      connectedAtMs: CONNECTED,
      commandStartedAtMs: CONNECTED,
      bytesSinceConnect: 0,
      framesSinceConnect: 0,
      windowMs: WINDOW,
    }),
    true
  );
});

test("does not suspect re-enumeration before the window has elapsed", () => {
  assert.equal(
    shouldSuspectReenumeration({
      nowMs: CONNECTED + WINDOW - 1,
      connectedAtMs: CONNECTED,
      commandStartedAtMs: CONNECTED,
      bytesSinceConnect: 0,
      framesSinceConnect: 0,
      windowMs: WINDOW,
    }),
    false
  );
});

test("a single received byte disqualifies re-enumeration — the handle still delivers", () => {
  assert.equal(
    shouldSuspectReenumeration({
      nowMs: CONNECTED + 10_000,
      connectedAtMs: CONNECTED,
      commandStartedAtMs: CONNECTED,
      bytesSinceConnect: 1,
      framesSinceConnect: 0,
      windowMs: WINDOW,
    }),
    false
  );
});

test("a decoded provisioning frame disqualifies re-enumeration", () => {
  assert.equal(
    shouldSuspectReenumeration({
      nowMs: CONNECTED + 10_000,
      connectedAtMs: CONNECTED,
      commandStartedAtMs: CONNECTED,
      bytesSinceConnect: 1,
      framesSinceConnect: 1,
      windowMs: WINDOW,
    }),
    false
  );
});

test("a healthy idle session is never judged: no command in flight means no suspicion", () => {
  assert.equal(
    shouldSuspectReenumeration({
      nowMs: CONNECTED + 600_000,
      connectedAtMs: CONNECTED,
      commandStartedAtMs: 0,
      bytesSinceConnect: 0,
      framesSinceConnect: 0,
      windowMs: WINDOW,
    }),
    false
  );
});

test("no connection (or non-finite inputs) means no suspicion", () => {
  const base = {
    nowMs: CONNECTED + 10_000,
    connectedAtMs: CONNECTED,
    commandStartedAtMs: CONNECTED,
    bytesSinceConnect: 0,
    framesSinceConnect: 0,
    windowMs: WINDOW,
  };
  assert.equal(shouldSuspectReenumeration({ ...base, connectedAtMs: 0 }), false);
  assert.equal(shouldSuspectReenumeration({ ...base, nowMs: NaN }), false);
  assert.equal(shouldSuspectReenumeration({ ...base, connectedAtMs: 0, commandStartedAtMs: 0 }), false);
});

test("the default window is the short 3 s detection window used in production", () => {
  assert.equal(REENUMERATION_WINDOW_MS, 3_000);
});

test("describeLinkSilence names the two genuinely different silence cases", () => {
  assert.equal(
    describeLinkSilence({ bytesSinceConnect: 0, framesSinceConnect: 0, elapsedMs: 3000 }),
    "no serial data and no provisioning frame arrived in 3000 ms"
  );
  assert.equal(
    describeLinkSilence({ bytesSinceConnect: 512, framesSinceConnect: 0, elapsedMs: 3000 }),
    "512 byte(s) arrived but no valid provisioning frame did in 3000 ms"
  );
  assert.equal(
    describeLinkSilence({ bytesSinceConnect: 512, framesSinceConnect: 2, elapsedMs: 3000 }),
    "2 provisioning frame(s) arrived in 3000 ms"
  );
});
