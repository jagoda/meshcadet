// command-pacing.test.mjs — host-side coverage for the provisioner's
// per-command timing policy.
//
// The decisions are pinned here, all pure and independent of a fake port:
//   * which frames are fast read-only queries, which are flash-bound, and
//     which are single-shot streams;
//   * the budget attached to each class (including the evidence-driven reason
//     read attempts now exceed the measured ~1 s device service time, and
//     flash-bound attempts are longer still);
//   * the busy-device wait and its `DEVICE busy:` notice;
//   * the between-command settle rule (known duplicate copies answered AND a
//     quiet window) over synthetic traffic;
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
  DEVICE_BUSY_WAIT_MS,
  DEVICE_INFO_ATTEMPT_MS,
  DEVICE_INFO_TOTAL_MS,
  FAST_ATTEMPT_MS,
  FAST_TOTAL_MS,
  FLASH_ATTEMPT_MS,
  FLASH_TOTAL_MS,
  MUTATING_BACKOFF_MS,
  SETTLE_MAX_WAIT_MS,
  SETTLE_OVERDUE,
  SETTLE_QUIET_MS,
  SETTLE_SETTLED,
  SETTLE_WAITING_DUPLICATES,
  SETTLE_WAITING_QUIET,
  STREAM_NO_REACTION,
  STREAM_POLL_MS,
  STREAM_REACTION_MS,
  STREAM_RUNNING,
  STREAM_TIMED_OUT,
  STREAM_TOTAL_MS,
  STREAM_WAITING,
  budgetForCommand,
  commandKind,
  decideLinkSettled,
  decideStreamWait,
  deviceBusyNotice,
  retryBackoffMs,
  retryWaitMs,
  settleMaxWaitMs,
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
  FRAME_UPDATE_CHANNEL,
  FRAME_UPDATE_CONTACT,
  FRAME_UPDATE_ROOM,
  FRAME_EXPORT_CONFIG,
  FRAME_IMPORT_CONFIG_BEGIN,
  FRAME_IMPORT_CONFIG_CHUNK,
  FRAME_IMPORT_CONFIG_COMMIT,
  FRAME_IMPORT_CONFIG_ABORT,
} from "./codec.js";

const READ_ONLY_FRAMES = [
  FRAME_QUERY_STATUS,
  FRAME_QUERY_CONTACTS,
  FRAME_QUERY_CHANNELS,
  FRAME_QUERY_ADVERT,
  FRAME_QUERY_ROOMS,
  FRAME_QUERY_REGION,
  FRAME_QUERY_DEVICE_INFO,
  FRAME_EXPORT_CONFIG,
  FRAME_IMPORT_CONFIG_BEGIN,
  FRAME_IMPORT_CONFIG_CHUNK,
  FRAME_IMPORT_CONFIG_ABORT,
];

const FLASH_BOUND_FRAMES = [
  FRAME_ADD_CONTACT,
  FRAME_UPDATE_CONTACT,
  FRAME_DEL_CONTACT,
  FRAME_ADD_CHANNEL,
  FRAME_UPDATE_CHANNEL,
  FRAME_DEL_CHANNEL,
  FRAME_ADD_ROOM,
  FRAME_UPDATE_ROOM,
  FRAME_DEL_ROOM,
  FRAME_SET_NOTIF_DEFAULTS,
  FRAME_SET_PIN,
  FRAME_SET_DEVICE_NAME,
  FRAME_SET_LOCK_PIN,
  FRAME_SET_LOCK_CONFIG,
  FRAME_SET_REGION,
  FRAME_COMMIT_PROVISIONING,
  FRAME_CLEAR_HISTORY,
  FRAME_IMPORT_CONFIG_COMMIT,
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

// ── Read budget vs. the measured device service time ─────────────────────
//
// Firmware v0.11.0 on a T-Deck Plus answers admin commands at roughly one per
// second. These are the successive answer timestamps from the observed session
// quoted in `FAST_ATTEMPT_MS`'s doc comment (13:25:08.489 through
// 13:25:14.639); each gap is how long the device needed to service the command
// ahead of it WHILE the page was also flooding it with 500 ms retries, so they
// are a conservative upper bound for one queued command.
const OBSERVED_SERVICE_GAPS_MS = [1_058, 846, 1_101, 1_049, 1_048, 1_048];
const OBSERVED_MAX_SERVICE_MS = Math.max(...OBSERVED_SERVICE_GAPS_MS);

test("FAST_ATTEMPT_MS exceeds the measured device service time with headroom", () => {
  assert.equal(OBSERVED_MAX_SERVICE_MS, 1_101, "fixture must keep the measured worst case");
  assert.ok(
    FAST_ATTEMPT_MS > OBSERVED_MAX_SERVICE_MS,
    `a healthy device must never be retried: attempt ${FAST_ATTEMPT_MS} ms must exceed the ` +
      `observed worst-case service gap of ${OBSERVED_MAX_SERVICE_MS} ms`
  );
  // Meaningful headroom, not a hair above the sample: a device servicing two
  // queued commands is still covered by one attempt.
  assert.ok(
    FAST_ATTEMPT_MS >= OBSERVED_MAX_SERVICE_MS * 1.5,
    `read attempt ${FAST_ATTEMPT_MS} ms should keep >=1.5x headroom over ${OBSERVED_MAX_SERVICE_MS} ms`
  );
  // The old 500 ms budget is exactly what caused the duplicate storm.
  assert.ok(FAST_ATTEMPT_MS > 500 * 2, "the 500 ms budget that flooded the device must not return");
});

test("the device-info probe's one attempt also clears the measured service time", () => {
  assert.ok(
    DEVICE_INFO_ATTEMPT_MS > OBSERVED_MAX_SERVICE_MS,
    `DEVICE_INFO_ATTEMPT_MS ${DEVICE_INFO_ATTEMPT_MS} ms must exceed the observed ` +
      `${OBSERVED_MAX_SERVICE_MS} ms device-info reply gap`
  );
  // The optional probe must stay a SHORT bounded probe on firmware that does
  // not implement the frame, but must not fit two copies after one busy wait
  // (that is what let it queue duplicates).
  assert.ok(DEVICE_INFO_TOTAL_MS < 5_000, "the optional probe must stay short for older firmware");
  assert.ok(
    DEVICE_INFO_ATTEMPT_MS + DEVICE_BUSY_WAIT_MS >= DEVICE_INFO_TOTAL_MS,
    "the device-info total must not permit a duplicate after its first attempt + busy wait"
  );
});

test("a failed READ waits a full service quantum before another copy is sent", () => {
  assert.equal(DEVICE_BUSY_WAIT_MS, 1_000);
  assert.equal(retryWaitMs(COMMAND_READ, 0), DEVICE_BUSY_WAIT_MS);
  assert.equal(retryWaitMs(COMMAND_READ, 0, { busyWaitMs: 123 }), 123);
  // Flash-bound commands keep their own (longer-term) mutating schedule.
  assert.equal(retryWaitMs(COMMAND_FLASH, 500), 500);
  assert.equal(retryWaitMs(COMMAND_FLASH, 4_000), 4_000);
  // Streams never reach a retry path, and an unknown class is not inflated.
  assert.equal(retryWaitMs(COMMAND_STREAM, 0), 0);
  assert.equal(retryWaitMs("not-a-class", 250), 250);
});

test("the busy notice names the command and the budget it missed, exactly", () => {
  assert.equal(
    deviceBusyNotice({ command: "QUERY_STATUS's RSP_STATUS", attemptMs: FAST_ATTEMPT_MS }),
    `DEVICE busy: QUERY_STATUS's RSP_STATUS unanswered after ${FAST_ATTEMPT_MS} ms`
  );
  assert.equal(
    deviceBusyNotice({ command: "contact enumeration", attemptMs: 2_000 }),
    "DEVICE busy: contact enumeration unanswered after 2000 ms"
  );
});

// ── Settle rule: quiet window AND no outstanding duplicate copies ────────

const SETTLE_STARTED = 1_000_000;

test("a quiet line with no duplicate copies outstanding is settled", () => {
  assert.equal(
    decideLinkSettled({
      nowMs: SETTLE_STARTED + 10_000,
      lastTrafficAtMs: SETTLE_STARTED + 10_000 - SETTLE_QUIET_MS,
      pendingDuplicateReplies: 0,
      waitStartedAtMs: SETTLE_STARTED,
    }),
    SETTLE_SETTLED
  );
});

test("a byte newer than the quiet window keeps the link unsettled", () => {
  assert.equal(
    decideLinkSettled({
      nowMs: SETTLE_STARTED + 1_000,
      lastTrafficAtMs: SETTLE_STARTED + 1_000 - (SETTLE_QUIET_MS - 1),
      pendingDuplicateReplies: 0,
      waitStartedAtMs: SETTLE_STARTED,
    }),
    SETTLE_WAITING_QUIET
  );
});

test("known duplicate copies keep the link unsettled even after a long quiet gap", () => {
  // Synthetic traffic: the expected reply landed 5 s ago (so the line is
  // quiet), but the page sent two extra copies whose replies have not arrived.
  assert.equal(
    decideLinkSettled({
      nowMs: SETTLE_STARTED + 5_000,
      lastTrafficAtMs: SETTLE_STARTED,
      pendingDuplicateReplies: 2,
      waitStartedAtMs: SETTLE_STARTED + 2_000,
    }),
    SETTLE_WAITING_DUPLICATES
  );
});

test("once every duplicate copy is answered, only the quiet window remains", () => {
  // Both duplicate replies drained at +1_900; a new byte arrived at +1_950,
  // so the line is not quiet yet.
  assert.equal(
    decideLinkSettled({
      nowMs: SETTLE_STARTED + 2_000,
      lastTrafficAtMs: SETTLE_STARTED + 1_950,
      pendingDuplicateReplies: 0,
      waitStartedAtMs: SETTLE_STARTED,
    }),
    SETTLE_WAITING_QUIET
  );
  assert.equal(
    decideLinkSettled({
      nowMs: SETTLE_STARTED + 2_200,
      lastTrafficAtMs: SETTLE_STARTED + 1_950,
      pendingDuplicateReplies: 0,
      waitStartedAtMs: SETTLE_STARTED,
    }),
    SETTLE_SETTLED
  );
});

test("a dropped duplicate cannot stall the page forever: the bound returns overdue", () => {
  assert.equal(
    decideLinkSettled({
      nowMs: SETTLE_STARTED + SETTLE_MAX_WAIT_MS,
      lastTrafficAtMs: SETTLE_STARTED,
      pendingDuplicateReplies: 1,
      waitStartedAtMs: SETTLE_STARTED,
      maxWaitMs: SETTLE_MAX_WAIT_MS,
    }),
    SETTLE_OVERDUE
  );
  // Criteria met exactly AT the deadline wins over "overdue".
  assert.equal(
    decideLinkSettled({
      nowMs: SETTLE_STARTED + SETTLE_MAX_WAIT_MS,
      lastTrafficAtMs: SETTLE_STARTED,
      pendingDuplicateReplies: 0,
      waitStartedAtMs: SETTLE_STARTED,
      maxWaitMs: SETTLE_MAX_WAIT_MS,
    }),
    SETTLE_SETTLED
  );
});

test("the settle quiet window is far below the service time it follows", () => {
  assert.ok(SETTLE_QUIET_MS < OBSERVED_MAX_SERVICE_MS);
  assert.ok(SETTLE_QUIET_MS < SETTLE_MAX_WAIT_MS);
  assert.ok(SETTLE_MAX_WAIT_MS < 5_000, "a settle wait must stay under the transport read-stall bound");
});

test("the settle bound scales with outstanding copies and never exceeds its cap", () => {
  assert.equal(settleMaxWaitMs({ pendingDuplicateReplies: 0 }), SETTLE_QUIET_MS);
  assert.equal(
    settleMaxWaitMs({ pendingDuplicateReplies: 1 }),
    Math.min(SETTLE_MAX_WAIT_MS, SETTLE_QUIET_MS + DEVICE_BUSY_WAIT_MS + SETTLE_QUIET_MS)
  );
  assert.equal(settleMaxWaitMs({ pendingDuplicateReplies: 99 }), SETTLE_MAX_WAIT_MS);
  assert.equal(
    settleMaxWaitMs({ pendingDuplicateReplies: 2, quietMs: 50, busyWaitMs: 100, capMs: 1_000 }),
    50 + 2 * (100 + 50)
  );
});
