// command-pacing.js — pure per-command timing policy for the provisioner
// page's serial session.
//
// The device is a single-threaded admin server that answers every host frame
// on one thread, and several commands do flash I/O (NVS commits, history
// erase/export, config persists) before they can reply. A single 500 ms
// attempt window is fine for RAM-only queries but too aggressive for those
// flash-bound commands: on real hardware a `SET_NOTIF_DEFAULTS` took five
// 500 ms attempts (2.065 s) to be answered. Worse, every retry of a mutating
// frame can be applied again by the device, so flooding it with retries is not
// free — it is an extra flash write per repeat.
//
// This module centralises the resulting three policies, all pure and
// host-tested (`command-pacing.test.mjs`) instead of being buried in the
// session class:
//
//   1. Which command class a frame belongs to, and therefore which
//      per-attempt/overall budget it gets.
//   2. The backoff schedule between retries of mutating (flash-bound)
//      frames.
//   3. The liveness/timeout decision for a single-shot streaming command
//      (`EXPORT_HISTORY`), whose frame must never be re-sent.
//
// No build step: plain ES module, loaded directly by the browser and by
// `node --test`.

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
  FRAME_SET_DEVICE_NAME,
  FRAME_SET_LOCK_CONFIG,
  FRAME_SET_LOCK_PIN,
  FRAME_SET_NOTIF_DEFAULTS,
  FRAME_SET_PIN,
  FRAME_SET_REGION,
} from "./codec.js";

/** Read-only query: RAM-backed, cheap to retry, old fast budget. */
export const COMMAND_READ = "read";
/** Persisting/mutating command: flash I/O on the device's admin thread. */
export const COMMAND_FLASH = "flash";
/** Multi-frame stream: send exactly once, then wait with liveness evidence. */
export const COMMAND_STREAM = "stream";

/**
 * Read-only budget, unchanged from the session's original
 * `RETRY_ATTEMPT_MS`/`RETRY_TOTAL_MS` and from the host CLI's defaults.
 * Reads allocate nothing in flash, so an immediate retry is harmless and
 * keeps status/rendering as responsive as it was before this policy.
 */
export const FAST_ATTEMPT_MS = 500;
export const FAST_TOTAL_MS = 10_000;

/**
 * Flash-bound budget.
 *
 * Attempt: 3_000 ms. The observed worst case for a flash-bound command was
 * 2.065 s (`SET_NOTIF_DEFAULTS`, firmware 3dc710c: sent 28.291, answered
 * 30.356). A 3 s attempt covers that with ~45% headroom, which matters more
 * than it sounds: when the first attempt is long enough, the observed command
 * succeeds WITHOUT a retry, so the device does not get a duplicate mutating
 * frame and does not perform a second NVS commit.
 *
 * Total: 12_000 ms. With the 500 ms → 1 s → 2 s backoff below this permits at
 * most three sends (attempts start at ~0, 3.5 s and 7.5 s; a fourth would
 * start at ~12.5 s, past the deadline). That is a deliberate bound on
 * duplicate flash writes, versus roughly twenty 500 ms retries under the old
 * policy. It still rides out a genuinely slow NVS commit/search well past the
 * observed case.
 */
export const FLASH_ATTEMPT_MS = 3_000;
export const FLASH_TOTAL_MS = 12_000;

/**
 * Streaming (`EXPORT_HISTORY`) policy. The frame is sent exactly once; a
 * re-send re-enters the device's flash walk and can restart an export that is
 * already in progress.
 *
 * Reaction window: 4_000 ms of ZERO received bytes means the device never
 * reacted at all (the frame was lost or never handled) — report that and stop
 * without re-sending. Any received byte after the send (device log line or a
 * stream frame) proves the device is alive and working, so the wait continues.
 * 4 s is deliberately below the transport's 5 s `READ_STALL_TIMEOUT_MS`, so
 * this decision always wins over the generic dead-link diagnosis.
 *
 * Total window: 30_000 ms from the single send. A real export walks flash and
 * may be slow (the hardware session observed 21 s with no history frames while
 * earlier retries were restarting the walk), so 30 s gives that path headroom
 * while remaining a hard bound. A chatty but never-finishing device is cut off
 * here; a silent one is caught by the 4 s reaction window (or the read-stall
 * guard).
 */
export const STREAM_REACTION_MS = 4_000;
export const STREAM_TOTAL_MS = 30_000;

/**
 * How often a streaming wait re-evaluates its liveness/deadline decision.
 * Bounded so a device that keeps emitting log bytes forever cannot make the
 * page wait past `STREAM_TOTAL_MS` without checking. Capped by the reaction
 * window so tests can shorten both together.
 */
export const STREAM_POLL_MS = 1_000;

/**
 * Backoff before each retry of a mutating frame: 500 ms → 1 s → 2 s → 4 s,
 * then capped at 4 s. The first retry's 500 ms is the same scale as the old
 * fixed attempt, so a transient lost frame still recovers promptly; later
 * retries space out because the device's admin thread is busy doing exactly
 * the flash work this command queued. Read-only commands keep immediate
 * retries (schedule 0) and streaming commands are never retried at all.
 */
export const MUTATING_BACKOFF_MS = Object.freeze([500, 1_000, 2_000, 4_000]);

/**
 * Every command this module knows to be flash-bound. All of these persist to
 * NVS / the identity store / the history store on the device's single admin
 * thread (`firmware/src/admin_server.rs`):
 *
 *   - ADD/DEL CONTACT/CHANNEL/ROOM and SET_NOTIF_DEFAULTS / SET_PIN /
 *     SET_DEVICE_NAME / SET_REGION / SET_LOCK_PIN each persist before replying;
 *   - COMMIT_PROVISIONING re-persists the live config;
 *   - CLEAR_HISTORY erases every conversation sector;
 *   - SET_LOCK_CONFIG is forwarded to the UI thread, which is the sole writer
 *     of that store, and can block behind its NVS write; treating it as
 *     flash-bound is the conservative choice even though this thread replies
 *     "accepted", not "persisted".
 *
 * QUERY_* frames (status/identity/contacts/channels/rooms/region/advert) are
 * RAM-backed reads and keep the fast budget. `QUERY_DEVICE_INFO` also keeps a
 * deliberately SHORT explicit probe budget at its call site (firmware that
 * predates the frame answers silence) — it is a read and must not inherit the
 * flash budget.
 */
const FLASH_FRAME_TYPES = new Set([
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
]);

const STREAM_FRAME_TYPES = new Set([FRAME_EXPORT_HISTORY]);

/** Classify one outbound command frame: `"read"`, `"flash"` or `"stream"`. */
export function commandKind(frameType) {
  if (STREAM_FRAME_TYPES.has(frameType)) {
    return COMMAND_STREAM;
  }
  if (FLASH_FRAME_TYPES.has(frameType)) {
    return COMMAND_FLASH;
  }
  return COMMAND_READ;
}

/**
 * The budget for one command frame. An unknown query frame defaults to the
 * fast read budget, which is the safe choice: it is the existing behavior and
 * a too-short window can only cause a retry, never a missed side effect.
 *
 * Overrides exist for two reasons: tests need real timeouts on a millisecond
 * scale, and the session's constructor already exposes retry parameters for
 * exactly that. Production (`provisioner.js`) passes none and gets the
 * constants above.
 */
export function budgetForCommand(
  frameType,
  {
    fastAttemptMs = FAST_ATTEMPT_MS,
    fastTotalMs = FAST_TOTAL_MS,
    flashAttemptMs = FLASH_ATTEMPT_MS,
    flashTotalMs = FLASH_TOTAL_MS,
    streamReactionMs = STREAM_REACTION_MS,
    streamTotalMs = STREAM_TOTAL_MS,
  } = {}
) {
  const kind = commandKind(frameType);
  if (kind === COMMAND_STREAM) {
    return {
      kind,
      attemptMs: null,
      totalMs: streamTotalMs,
      reactionMs: streamReactionMs,
    };
  }
  if (kind === COMMAND_FLASH) {
    return { kind, attemptMs: flashAttemptMs, totalMs: flashTotalMs };
  }
  return { kind, attemptMs: fastAttemptMs, totalMs: fastTotalMs };
}

/**
 * Backoff before retrying after `failedAttempt` (1-based) failed.
 *
 * Only mutating/flash-bound frames back off; read-only commands return 0
 * (immediate retry, unchanged) and streaming commands return 0 because they
 * must never reach a retry path at all. The schedule is capped, so a command
 * with a long total budget cannot grow an unbounded sleep.
 */
export function retryBackoffMs(kind, failedAttempt) {
  if (kind !== COMMAND_FLASH) {
    return 0;
  }
  if (!Number.isInteger(failedAttempt) || failedAttempt < 1) {
    return 0;
  }
  const index = Math.min(failedAttempt - 1, MUTATING_BACKOFF_MS.length - 1);
  return MUTATING_BACKOFF_MS[index];
}

/** Streaming-wait verdicts (see `decideStreamWait`). */
export const STREAM_WAITING = "waiting";
export const STREAM_RUNNING = "running";
export const STREAM_NO_REACTION = "no-reaction";
export const STREAM_TIMED_OUT = "timed-out";

/**
 * Decide what a single-shot streaming wait should do next.
 *
 * Inputs are explicit so the decision is deterministic and host-testable:
 * - `nowMs`/`startedAtMs`/`deadlineMs` — the bounded window, anchored at the
 *   one and only send.
 * - `streamBytes` — raw bytes received since that send, log lines included.
 * - `streamFrames` — complete protocol frames decoded since that send.
 * - `reactionMs` — how long zero bytes may persist before "the device never
 *   got it" is concluded.
 *
 * `"timed-out"` wins over everything (hard bound). `"no-reaction"` applies
 * only when NOTHING at all arrived within the reaction window. A single byte
 * — even an unrelated device log line — is evidence the device saw/processed
 * the request and is still working, so the caller keeps waiting until the
 * total deadline. The caller never re-sends in any branch.
 */
export function decideStreamWait({
  nowMs,
  startedAtMs,
  deadlineMs,
  streamBytes = 0,
  streamFrames = 0,
  reactionMs = STREAM_REACTION_MS,
}) {
  if (nowMs >= deadlineMs) {
    return STREAM_TIMED_OUT;
  }
  const heardAnything = streamBytes > 0 || streamFrames > 0;
  if (!heardAnything && nowMs - startedAtMs >= reactionMs) {
    return STREAM_NO_REACTION;
  }
  if (heardAnything) {
    return STREAM_RUNNING;
  }
  return STREAM_WAITING;
}

/** The bounded slice length for one streaming poll. */
export function streamPollMs({ reactionMs = STREAM_REACTION_MS, pollMs = STREAM_POLL_MS } = {}) {
  return Math.max(1, Math.min(reactionMs, pollMs));
}
