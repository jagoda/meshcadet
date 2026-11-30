// stray-frame.js — pure classification of a received response frame while a
// command is waiting for its own answer.
//
// The provisioning link is strictly request/response, but a real device can
// emit a WELL-FORMED reply to an EARLIER command late — most commonly when a
// retry's original attempt was answered after that command had already given
// up, so the duplicate is still draining over USB when the next command's read
// begins. Those frames are "strays": recognized response types that do not
// belong to the command currently waiting. They must be discarded, or they
// desync the next command (the one-command-behind cascade documented in
// session.js). An unrecognized frame type is NOT a stray — it is protocol
// corruption/version mismatch and must still fail loudly.
//
// The decision lived inline in session.js (twice: `#recvUntilExpected` and
// `exportHistory`). It lives here so the rule and its bound are host-testable
// (`stray-frame.test.mjs`), and session.js uses the same classifier for both
// the between-command frame-hygiene drain and the in-wait tolerance.
//
// No build step: plain ES module, loaded directly by the browser and by
// `node --test`.

import { FRAME_RSP_ERROR } from "./codec.js";

/**
 * Bound on stray leftover-frame tolerance. A genuinely stuck device or
 * corrupted stream must still surface as an error rather than spin silently,
 * however many well-formed frames it keeps replaying.
 */
export const MAX_STRAY_FRAMES = 64;

export const OUTCOME_EXPECTED = "expected";
export const OUTCOME_DEVICE_ERROR = "device-error";
export const OUTCOME_STRAY = "stray";
export const OUTCOME_TOO_MANY_STRAYS = "too-many-strays";
export const OUTCOME_UNRECOGNIZED = "unrecognized";

function hex2(n) {
  return n.toString(16).toUpperCase().padStart(2, "0");
}

/** Whether `frameType` is one of the protocol's recognized response types. */
export function isRecognizedResponseFrame(frameType, recognizedTypes) {
  return recognizedTypes instanceof Set
    ? recognizedTypes.has(frameType)
    : Array.from(recognizedTypes).includes(frameType);
}

/**
 * Classify one received frame against the current command's expectation.
 *
 * - `isExpected(frameType)` — the command's own reply predicate.
 * - `recognizedTypes` — every response type the protocol defines
 *   (`ALL_RSP_FRAME_TYPES` in session.js).
 * - `strayFramesSoFar` — how many strays this wait has already discarded.
 *
 * Outcomes:
 * - `expected`: return it to the caller.
 * - `device-error`: always return it; callers decode `RSP_ERROR` themselves.
 * - `stray`: a recognized reply to a different command — discard and keep
 *   waiting; `strayFrames` is the incremented count.
 * - `too-many-strays`: the discard bound tripped; `message` is the error text.
 * - `unrecognized`: not a response type this protocol knows; `message` is the
 *   error text. Never tolerated.
 */
export function classifyResponseFrame({
  frameType,
  isExpected,
  recognizedTypes,
  strayFramesSoFar = 0,
  maxStrayFrames = MAX_STRAY_FRAMES,
  label = "response",
}) {
  if (frameType === FRAME_RSP_ERROR) {
    return { outcome: OUTCOME_DEVICE_ERROR, frameType, strayFrames: strayFramesSoFar };
  }
  if (typeof isExpected === "function" && isExpected(frameType)) {
    return { outcome: OUTCOME_EXPECTED, frameType, strayFrames: strayFramesSoFar };
  }
  if (isRecognizedResponseFrame(frameType, recognizedTypes)) {
    const strayFrames = strayFramesSoFar + 1;
    if (strayFrames > maxStrayFrames) {
      return {
        outcome: OUTCOME_TOO_MANY_STRAYS,
        frameType,
        strayFrames,
        message: `too many stray frames (last: 0x${hex2(frameType)}) waiting for ${label}`,
      };
    }
    return { outcome: OUTCOME_STRAY, frameType, strayFrames };
  }
  return {
    outcome: OUTCOME_UNRECOGNIZED,
    frameType,
    strayFrames: strayFramesSoFar,
    message: `unexpected frame 0x${hex2(frameType)} (waiting for ${label})`,
  };
}
