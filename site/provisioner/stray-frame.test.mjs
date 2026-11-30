// stray-frame.test.mjs — host-side coverage for the provisioner's response
// classification rule.
//
// A recognized-but-unexpected reply is a late stray from an earlier command
// and must be discarded (bounded); an unrecognized frame type is protocol
// corruption and must fail immediately; RSP_ERROR always reaches the caller;
// the expected reply terminates the wait. The same rule is used by the
// between-command frame-hygiene drain and by in-wait tolerance, so these are
// the invariants that keep a late duplicate from desyncing the next command.
//
// Run directly (or via `node --test`):
//
//   node --test site/provisioner/stray-frame.test.mjs

import test from "node:test";
import assert from "node:assert/strict";

import {
  MAX_STRAY_FRAMES,
  OUTCOME_DEVICE_ERROR,
  OUTCOME_EXPECTED,
  OUTCOME_STRAY,
  OUTCOME_TOO_MANY_STRAYS,
  OUTCOME_UNRECOGNIZED,
  classifyResponseFrame,
  isRecognizedResponseFrame,
} from "./stray-frame.js";
import {
  FRAME_RSP_ADVERT,
  FRAME_RSP_ERROR,
  FRAME_RSP_OK,
  FRAME_RSP_STATUS,
} from "./codec.js";

const RECOGNIZED = new Set([FRAME_RSP_OK, FRAME_RSP_STATUS, FRAME_RSP_ADVERT, FRAME_RSP_ERROR]);
const expectOk = (ft) => ft === FRAME_RSP_OK;

test("the expected reply is returned to the caller", () => {
  const result = classifyResponseFrame({
    frameType: FRAME_RSP_OK,
    isExpected: expectOk,
    recognizedTypes: RECOGNIZED,
  });
  assert.equal(result.outcome, OUTCOME_EXPECTED);
  assert.equal(result.frameType, FRAME_RSP_OK);
});

test("RSP_ERROR always reaches the caller, even when it is not the expected type", () => {
  const result = classifyResponseFrame({
    frameType: FRAME_RSP_ERROR,
    isExpected: expectOk,
    recognizedTypes: RECOGNIZED,
  });
  assert.equal(result.outcome, OUTCOME_DEVICE_ERROR);
});

test("a recognized reply to another command is a stray and increments the count", () => {
  const first = classifyResponseFrame({
    frameType: FRAME_RSP_STATUS,
    isExpected: expectOk,
    recognizedTypes: RECOGNIZED,
    strayFramesSoFar: 0,
  });
  assert.equal(first.outcome, OUTCOME_STRAY);
  assert.equal(first.strayFrames, 1);

  const second = classifyResponseFrame({
    frameType: FRAME_RSP_ADVERT,
    isExpected: expectOk,
    recognizedTypes: RECOGNIZED,
    strayFramesSoFar: first.strayFrames,
  });
  assert.equal(second.outcome, OUTCOME_STRAY);
  assert.equal(second.strayFrames, 2);
});

test("an unrecognized frame type is never tolerated as a stray", () => {
  const result = classifyResponseFrame({
    frameType: 0x99,
    isExpected: expectOk,
    recognizedTypes: RECOGNIZED,
    label: "QUERY_ADVERT's RSP_ADVERT",
  });
  assert.equal(result.outcome, OUTCOME_UNRECOGNIZED);
  assert.match(result.message, /unexpected frame 0x99/);
  assert.match(result.message, /QUERY_ADVERT's RSP_ADVERT/);
});

test("the stray tolerance is bounded: the 65th stray trips the limit", () => {
  assert.equal(MAX_STRAY_FRAMES, 64);
  const atLimit = classifyResponseFrame({
    frameType: FRAME_RSP_STATUS,
    isExpected: expectOk,
    recognizedTypes: RECOGNIZED,
    strayFramesSoFar: MAX_STRAY_FRAMES - 1,
  });
  assert.equal(atLimit.outcome, OUTCOME_STRAY);
  assert.equal(atLimit.strayFrames, MAX_STRAY_FRAMES);

  const overLimit = classifyResponseFrame({
    frameType: FRAME_RSP_STATUS,
    isExpected: expectOk,
    recognizedTypes: RECOGNIZED,
    strayFramesSoFar: MAX_STRAY_FRAMES,
    label: "RSP_OK",
  });
  assert.equal(overLimit.outcome, OUTCOME_TOO_MANY_STRAYS);
  assert.equal(overLimit.strayFrames, MAX_STRAY_FRAMES + 1);
  assert.match(overLimit.message, /too many stray frames/);
  assert.match(overLimit.message, /0x82/);
  assert.match(overLimit.message, /RSP_OK/);
});

test("a custom stray bound is honoured", () => {
  const result = classifyResponseFrame({
    frameType: FRAME_RSP_STATUS,
    isExpected: expectOk,
    recognizedTypes: RECOGNIZED,
    strayFramesSoFar: 2,
    maxStrayFrames: 2,
  });
  assert.equal(result.outcome, OUTCOME_TOO_MANY_STRAYS);
});

test("isRecognizedResponseFrame accepts a Set or any iterable of types", () => {
  assert.equal(isRecognizedResponseFrame(FRAME_RSP_STATUS, RECOGNIZED), true);
  assert.equal(isRecognizedResponseFrame(0x99, RECOGNIZED), false);
  assert.equal(isRecognizedResponseFrame(FRAME_RSP_OK, [FRAME_RSP_OK]), true);
  assert.equal(isRecognizedResponseFrame(FRAME_RSP_STATUS, [FRAME_RSP_OK]), false);
});

test("frame type formatting is upper-case two-digit hex", () => {
  const result = classifyResponseFrame({
    frameType: 0x0a,
    isExpected: expectOk,
    recognizedTypes: RECOGNIZED,
  });
  assert.match(result.message, /0x0A/);
});
