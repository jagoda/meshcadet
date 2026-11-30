// command-pacing.test.mjs — host-side coverage for the provisioner's
// per-command timing policy.
//
// Three decisions are pinned here, all pure and independent of a fake port:
//   * which frames are fast read-only queries, which are flash-bound, and
//     which are single-shot streams;
//   * the budget attached to each class (including the evidence-driven reason
//     flash-bound attempts are longer);
//   * the mutating-frame backoff schedule and the streaming liveness/deadline
//     verdicts.
//
// Run directly (or via `node --test`):
//
//   node --test site/provisioner/command-pacing.test.mjs

import test from "node:test";
import assert from "node:assert/strict";

import {
  COMMAND_FLASH,
  COMMAND_READ,
  COMMAND_STREAM,
  FAST_ATTEMPT_MS,
  FAST_TOTAL_MS,
  FLASH_ATTEMPT_MS,
  FLASH_TOTAL_MS,
  MUTATING_BACKOFF_MS,
  STREAM_NO_REACTION,
  STREAM_POLL_MS,
  STREAM_REACTION_MS,
  STREAM_RUNNING,
  STREAM_TIMED_OUT,
  STREAM_TOTAL_MS,
  STREAM_WAITING,
  budgetForCommand,
  commandKind,
  decideStreamWait,
  retryBackoffMs,
  streamPollMs,
} from "./command-pacing.js";
import {
  FRAME_ADD_CHANNEL,
  FRAME_ADD_CONTACT,
  FRAME_ADD_ROOM,
  FRAME_CLEAR_HISTORY,
  FRAME_COMMIT_PROVISIONING,
  FRAME_DEL_CHANNEL,
  FRAME_DEL_CONTACT,
  FRAME_DEL_ROOM,
  FRAME_EXPORT_HISTORY,
  FRAME_QUERY_ADVERT,
  FRAME_QUERY_CHANNELS,
  FRAME_QUERY_CONTACTS,
  FRAME_QUERY_DEVICE_INFO,
  FRAME_QUERY_REGION,
  FRAME_QUERY_ROOMS,
  FRAME_QUERY_STATUS,
  FRAME_SET_DEVICE_NAME,
  FRAME_SET_LOCK_CONFIG,
  FRAME_SET_LOCK_PIN,
  FRAME_SET_NOTIF_DEFAULTS,
  FRAME_SET_PIN,
  FRAME_SET_REGION,
} from "./codec.js";

const READ_ONLY_FRAMES = [
  FRAME_QUERY_STATUS,
  FRAME_QUERY_CONTACTS,
  FRAME_QUERY_CHANNELS,
  FRAME_QUERY_ADVERT,
  FRAME_QUERY_ROOMS,
  FRAME_QUERY_REGION,
  FRAME_QUERY_DEVICE_INFO,
];

const FLASH_BOUND_FRAMES = [
  FRAME_ADD_CONTACT,
  FRAME_DEL_CONTACT,
  FRAME_ADD_CHANNEL,
  FRAME_DEL_CHANNEL,
  FRAME_ADD_ROOM,
  FRAME_DEL_ROOM,
  FRAME_SET_NOTIF_DEFAULTS,
  FRAME_SET_PIN,
  FRAME_SET_DEVICE_NAME,
  FRAME_SET_LOCK_PIN,
  FRAME_SET_LOCK_CONFIG,
  FRAME_SET_REGION,
  FRAME_COMMIT_PROVISIONING,
  FRAME_CLEAR_HISTORY,
];

test("read-only queries keep the original fast class", () => {
  for (const frameType of READ_ONLY_FRAMES) {
    assert.equal(commandKind(frameType), COMMAND_READ, `frame 0x${frameType.toString(16)}`);
    assert.deepEqual(budgetForCommand(frameType), {
      kind: COMMAND_READ,
      attemptMs: FAST_ATTEMPT_MS,
      totalMs: FAST_TOTAL_MS,
    });
  }
});

test("every persisting command is classified flash-bound, not fast-read", () => {
  for (const frameType of FLASH_BOUND_FRAMES) {
    assert.equal(commandKind(frameType), COMMAND_FLASH, `frame 0x${frameType.toString(16)}`);
    assert.deepEqual(budgetForCommand(frameType), {
      kind: COMMAND_FLASH,
      attemptMs: FLASH_ATTEMPT_MS,
      totalMs: FLASH_TOTAL_MS,
    });
  }
});

test("EXPORT_HISTORY is the single-shot stream class and carries no attempt budget", () => {
  assert.equal(commandKind(FRAME_EXPORT_HISTORY), COMMAND_STREAM);
  assert.deepEqual(budgetForCommand(FRAME_EXPORT_HISTORY), {
    kind: COMMAND_STREAM,
    attemptMs: null,
    totalMs: STREAM_TOTAL_MS,
    reactionMs: STREAM_REACTION_MS,
  });
});

test("the flash attempt covers the observed 2.065 s SET_NOTIF_DEFAULTS reply with headroom", () => {
  const observedMs = 2_065; // sent 28.291, answered 30.356 on firmware 3dc710c
  const budget = budgetForCommand(FRAME_SET_NOTIF_DEFAULTS);
  assert.ok(
    budget.attemptMs >= observedMs,
    `a flash attempt must be at least the observed ${observedMs} ms, got ${budget.attemptMs}`
  );
  assert.ok(
    budget.attemptMs >= observedMs * 1.4,
    `flash attempt must retain meaningful headroom over the observed case, got ${budget.attemptMs}`
  );
  assert.ok(
    budget.attemptMs > FAST_ATTEMPT_MS,
    "flash-bound commands must not keep the old 500 ms attempt window"
  );
});

test("the flash total budget permits retries but bounds duplicate sends to a handful", () => {
  // Walk the exact timing the session uses: attempt, backoff, attempt, ...
  // A fourth send would begin after this loop ends, so count <= 3.
  let now = 0;
  let sends = 0;
  while (true) {
    sends += 1;
    now += FLASH_ATTEMPT_MS;
    const backoff = retryBackoffMs(COMMAND_FLASH, sends);
    if (now + backoff >= FLASH_TOTAL_MS) {
      break;
    }
    now += backoff;
  }
  assert.ok(sends >= 2, "the total budget must leave room for at least one retry");
  assert.ok(sends <= 3, `flash sends should be bounded to a handful, got ${sends}`);
});

test("mutating backoff is 500 ms -> 1 s -> 2 s -> 4 s, then capped", () => {
  assert.deepEqual(Array.from(MUTATING_BACKOFF_MS), [500, 1_000, 2_000, 4_000]);
  assert.equal(retryBackoffMs(COMMAND_FLASH, 1), 500);
  assert.equal(retryBackoffMs(COMMAND_FLASH, 2), 1_000);
  assert.equal(retryBackoffMs(COMMAND_FLASH, 3), 2_000);
  assert.equal(retryBackoffMs(COMMAND_FLASH, 4), 4_000);
  assert.equal(retryBackoffMs(COMMAND_FLASH, 5), 4_000);
  assert.equal(retryBackoffMs(COMMAND_FLASH, 99), 4_000);
});

test("read-only retries stay immediate and streams are never retried", () => {
  assert.equal(retryBackoffMs(COMMAND_READ, 1), 0);
  assert.equal(retryBackoffMs(COMMAND_READ, 7), 0);
  assert.equal(retryBackoffMs(COMMAND_STREAM, 1), 0);
  assert.equal(retryBackoffMs("not-a-class", 1), 0);
  assert.equal(retryBackoffMs(COMMAND_FLASH, 0), 0);
  assert.equal(retryBackoffMs(COMMAND_FLASH, -1), 0);
});

test("budgets can be overridden for tests and the override does not change the class", () => {
  assert.deepEqual(
    budgetForCommand(FRAME_QUERY_STATUS, { fastAttemptMs: 20, fastTotalMs: 70 }),
    { kind: COMMAND_READ, attemptMs: 20, totalMs: 70 }
  );
  assert.deepEqual(
    budgetForCommand(FRAME_SET_NOTIF_DEFAULTS, { flashAttemptMs: 30, flashTotalMs: 800 }),
    { kind: COMMAND_FLASH, attemptMs: 30, totalMs: 800 }
  );
  assert.deepEqual(
    budgetForCommand(FRAME_EXPORT_HISTORY, { streamReactionMs: 50, streamTotalMs: 500 }),
    { kind: COMMAND_STREAM, attemptMs: null, totalMs: 500, reactionMs: 50 }
  );
});

test("an unknown frame defaults to the fast read budget", () => {
  assert.equal(commandKind(0x7e), COMMAND_READ);
  assert.deepEqual(budgetForCommand(0x7e), {
    kind: COMMAND_READ,
    attemptMs: FAST_ATTEMPT_MS,
    totalMs: FAST_TOTAL_MS,
  });
});

// ── Streaming wait decisions ─────────────────────────────────────────────

const STARTED = 1_000_000;
const DEADLINE = STARTED + STREAM_TOTAL_MS;

test("a stream that has heard nothing yet is still waiting", () => {
  assert.equal(
    decideStreamWait({
      nowMs: STARTED + 1_000,
      startedAtMs: STARTED,
      deadlineMs: DEADLINE,
      streamBytes: 0,
      streamFrames: 0,
    }),
    STREAM_WAITING
  );
});

test("zero bytes for the whole reaction window means the device never reacted", () => {
  assert.equal(
    decideStreamWait({
      nowMs: STARTED + STREAM_REACTION_MS,
      startedAtMs: STARTED,
      deadlineMs: DEADLINE,
      streamBytes: 0,
      streamFrames: 0,
    }),
    STREAM_NO_REACTION
  );
});

test("one device log byte is liveness — the stream keeps running, not 'no reaction'", () => {
  assert.equal(
    decideStreamWait({
      nowMs: STARTED + STREAM_REACTION_MS * 3,
      startedAtMs: STARTED,
      deadlineMs: DEADLINE,
      streamBytes: 1,
      streamFrames: 0,
    }),
    STREAM_RUNNING
  );
});

test("a stream frame is liveness even with no bytes counted separately", () => {
  assert.equal(
    decideStreamWait({
      nowMs: STARTED + STREAM_REACTION_MS * 2,
      startedAtMs: STARTED,
      deadlineMs: DEADLINE,
      streamBytes: 0,
      streamFrames: 3,
    }),
    STREAM_RUNNING
  );
});

test("the total deadline wins over liveness — a chatty stream is still cut off", () => {
  assert.equal(
    decideStreamWait({
      nowMs: DEADLINE,
      startedAtMs: STARTED,
      deadlineMs: DEADLINE,
      streamBytes: 10_000,
      streamFrames: 20,
    }),
    STREAM_TIMED_OUT
  );
  assert.equal(
    decideStreamWait({
      nowMs: DEADLINE + 1,
      startedAtMs: STARTED,
      deadlineMs: DEADLINE,
      streamBytes: 0,
      streamFrames: 0,
    }),
    STREAM_TIMED_OUT
  );
});

test("the reaction window is below the transport read-stall bound", () => {
  // session.js's READ_STALL_TIMEOUT_MS is 5_000; the streaming no-reaction
  // decision must be reached first so the page can name the real cause.
  assert.ok(STREAM_REACTION_MS < 5_000);
  assert.ok(STREAM_TOTAL_MS > STREAM_REACTION_MS);
});

test("poll slices are bounded by both the reaction window and the poll cap", () => {
  assert.equal(streamPollMs(), Math.min(STREAM_REACTION_MS, STREAM_POLL_MS));
  assert.equal(streamPollMs({ reactionMs: 50 }), 50);
  assert.equal(streamPollMs({ reactionMs: 10_000, pollMs: 250 }), 250);
  assert.equal(streamPollMs({ reactionMs: 0 }), 1);
});
