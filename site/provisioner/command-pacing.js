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
// Measured on a T-Deck Plus (firmware v0.11.0), even a READ takes roughly one
// second — the admin server does an `EspNvs` open/read/drop per command — so a
// 500 ms read attempt retried every healthy command and built a queue the
// device could not drain. The read budget was raised above that service time,
// and commands are now gated so only one is ever in flight and the link must
// settle before the next is issued.
//
// This module centralises the resulting policies, all pure and host-tested
// (`command-pacing.test.mjs`) instead of being buried in the session class:
//
//   1. Which command class a frame belongs to, and therefore which
//      per-attempt/overall budget it gets (reads above the measured service
//      time, flash-bound longer still).
//   2. The backoff/busy wait between retries, and the exact notice logged when
//      a first attempt goes unanswered.
//   3. The between-command settle rule: every duplicate request copy answered
//      AND a quiet window with no new bytes.
//   4. The liveness/timeout decision for a single-shot streaming command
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
  FRAME_UPDATE_CHANNEL,
  FRAME_UPDATE_CONTACT,
  FRAME_UPDATE_ROOM,
  FRAME_IMPORT_CONFIG_BEGIN,
  FRAME_IMPORT_CONFIG_CHUNK,
  FRAME_IMPORT_CONFIG_COMMIT,
  FRAME_IMPORT_CONFIG_ABORT,
} from "./codec.js";

/** Read-only query: RAM-backed, cheap to retry, old fast budget. */
export const COMMAND_READ = "read";
/** Persisting/mutating command: flash I/O on the device's admin thread. */
export const COMMAND_FLASH = "flash";
/** Multi-frame stream: send exactly once, then wait with liveness evidence. */
export const COMMAND_STREAM = "stream";

/**
 * Read-only attempt budget.
 *
 * This is NO LONGER the host CLI's 500 ms default, and that is the point:
 * measured on a T-Deck Plus running firmware v0.11.0, the admin server
 * services roughly one command per second (`EspNvs` open/read/drop per
 * command). A 500 ms attempt therefore timed out on EVERY read of a healthy
 * device and re-sent it, so each connect command went out 2-3 times. Seven
 * connect commands (QUERY_STATUS, QUERY_REGION, QUERY_DEVICE_INFO,
 * QUERY_ADVERT, QUERY_CONTACTS, QUERY_CHANNELS, QUERY_ROOMS) then left a
 * growing queue of duplicate frames on the device: in one session the
 * answers arrived at 13:25:08.489, 09.547, 10.393, 11.494, 12.543, 13.591
 * and 14.639 — successive service gaps of 0.846 s to 1.101 s — while the
 * page was sending every 500 ms. An EXPORT_HISTORY sent once, correctly, at
 * 13:25:36.900 then had to wait behind a QUERY_ROOMS duplicate from
 * 13:25:14 before the device could even start it.
 *
 * 2_000 ms is ~1.8x the largest observed service gap (1.101 s) and ~2x the
 * roughly one-second nominal rate, so a healthy device is never retried.
 * The observed 1.101 s was itself measured UNDER a self-inflicted backlog,
 * which makes it a pessimistic upper bound for one queued command, not a
 * best case; 2 s still covers a device servicing two commands deep. Retrying
 * a read is not free here — every duplicate is another NVS-heavy handler run
 * that delays everything queued behind it — so the budget must sit above the
 * service time, not be tuned by retrying into it.
 */
export const FAST_ATTEMPT_MS = 2_000;
/**
 * Read-only overall budget. With the 2 s attempt above and the 1 s
 * busy-device wait below, this permits at most four sends (attempts start at
 * ~0, 3 s, 6 s and 9 s) — against roughly twenty 500 ms sends under the old
 * pair — and only after the device has already missed a full service quantum
 * four times.
 */
export const FAST_TOTAL_MS = 10_000;

/**
 * How long to wait before re-sending a READ whose attempt was not answered
 * inside `FAST_ATTEMPT_MS`. This is the device's measured service quantum
 * (~1 s): one command is already mid-NVS-operation when the timeout fires, so
 * the next copy must wait for that work to finish instead of arriving on top
 * of it. Requirement 3 of this fix: log the busy device and WAIT; never
 * shorten the next command's budget to compensate.
 */
export const DEVICE_BUSY_WAIT_MS = 1_000;

/**
 * Quiet window that closes the gap between two commands.
 *
 * The page already knows how many duplicate copies of the previous request it
 * sent (`sends - 1`), and waits for that many extra recognized replies. The
 * quiet window is the second, independent half of the settle rule: no BYTE at
 * all may arrive for this long before the next frame goes out. 250 ms is far
 * above USB/CDC chunk-boundary jitter (the frames of one reply arrive within
 * milliseconds of each other) and far below the ~1 s device service interval,
 * so it costs at most ~0.25 s per command (~1.75 s across the seven-command
 * connect sequence) while still proving no stale frame is trickling in.
 */
export const SETTLE_QUIET_MS = 250;
/**
 * Hard bound on the settle wait. A duplicate copy that the device accepted
 * always produces its reply within about one service interval, so a few
 * seconds is ample; if the device has dropped it entirely, proceeding after
 * this bound (with a DIAG line) is better than stalling the page. Kept below
 * the 5 s read-stall guard so a settle wait is never misdiagnosed as a dead
 * link.
 */
export const SETTLE_MAX_WAIT_MS = 4_000;
/** Re-evaluation slice while waiting on known outstanding duplicates. */
export const SETTLE_POLL_MS = 100;

/** Settle verdicts (see `decideLinkSettled`). */
export const SETTLE_SETTLED = "settled";
export const SETTLE_WAITING_QUIET = "waiting-quiet";
export const SETTLE_WAITING_DUPLICATES = "waiting-duplicates";
export const SETTLE_OVERDUE = "overdue";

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
 * `QUERY_DEVICE_INFO`'s own budget — deliberately short overall because
 * firmware that predates the frame answers SILENCE once provisioned
 * (`admin_server`'s unknown-frame arm emits no reply), so a full read budget
 * would make every status refresh against an older device look hung.
 *
 * Measured on the same v0.11.0 session as the reads above, QUERY_DEVICE_INFO
 * was answered 0.846 s after its send (13:25:09.547 -> 13:25:10.393) while
 * logging "3 attempts": the old 400 ms attempt was below the device's service
 * time and queued 2-3 copies like every other read. One 2 s attempt covers
 * that measured reply with 2.4x headroom; the 2.5 s total leaves no room for a
 * second copy after the 1 s busy wait, so the optional probe is effectively
 * single-shot against a busy device while still failing in 2 s on firmware
 * that does not implement it.
 */
export const DEVICE_INFO_ATTEMPT_MS = 2_000;
export const DEVICE_INFO_TOTAL_MS = 2_500;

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
 * the flash work this command queued. Read-only commands have no backoff of
 * their own (schedule 0) but `retryWaitMs` adds `DEVICE_BUSY_WAIT_MS` to them,
 * so they do not retry into a busy device either; streaming commands are never
 * retried at all.
 */
export const MUTATING_BACKOFF_MS = Object.freeze([500, 1_000, 2_000, 4_000]);

/**
 * Every command this module knows to be flash-bound. All of these persist to
 * NVS / the identity store / the history store on the device's single admin
 * thread (`firmware/src/admin_server.rs`):
 *
 *   - ADD/DEL/UPDATE CONTACT/CHANNEL/ROOM and SET_NOTIF_DEFAULTS / SET_PIN /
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
  // Config import COMMIT writes the NVS journal commit point (NVS flash I/O
  // before replying and rebooting). BEGIN/CHUNK/ABORT stay in the fast class
  // because they only touch RAM staging (COMMIT is the sole flash write).
  FRAME_IMPORT_CONFIG_COMMIT,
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
 * Only mutating/flash-bound frames have their own backoff; read-only commands
 * return 0 here (their actual retry delay is `retryWaitMs`'s busy-service
 * quantum) and streaming commands return 0 because they must never reach a
 * retry path at all. The schedule is capped, so a command with a long total
 * budget cannot grow an unbounded sleep.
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

/**
 * Actual wait before the next send, given the class's backoff. Reads add the
 * busy-device wait to their (otherwise zero) backoff, so a timed-out read
 * waits a full service quantum instead of immediately adding another
 * NVS-heavy handler run to the device's queue. Flash-bound frames already
 * back off and are never made to wait LESS than their schedule; streaming
 * frames never reach a retry path at all.
 */
export function retryWaitMs(kind, backoffMs, { busyWaitMs = DEVICE_BUSY_WAIT_MS } = {}) {
  if (kind !== COMMAND_READ) {
    return backoffMs;
  }
  return Math.max(backoffMs, busyWaitMs);
}

/**
 * One-line notice for a command whose FIRST attempt went unanswered. The
 * session prefixes this with a timestamp via its DIAG event hook, producing
 * the exact `DEVICE busy: <command> unanswered after N ms` line operators
 * are told to look for.
 */
export function deviceBusyNotice({ command, attemptMs }) {
  return `DEVICE busy: ${command} unanswered after ${attemptMs} ms`;
}

/**
 * How long the settle wait may last for a given number of outstanding duplicate
 * copies: one quiet close-out window for the final copy, plus one service
 * quantum and one quiet window for every copy that still has to arrive, capped
 * by `SETTLE_MAX_WAIT_MS`. With no duplicates, only the one quiet window is
 * needed — a device that keeps emitting unrelated log bytes cannot be waited
 * out anyway, so proceeding after the window is better than burning the full
 * cap.
 */
export function settleMaxWaitMs({
  pendingDuplicateReplies = 0,
  quietMs = SETTLE_QUIET_MS,
  busyWaitMs = DEVICE_BUSY_WAIT_MS,
  capMs = SETTLE_MAX_WAIT_MS,
} = {}) {
  if (pendingDuplicateReplies <= 0) {
    return quietMs;
  }
  return Math.min(capMs, quietMs + pendingDuplicateReplies * (busyWaitMs + quietMs));
}

/**
 * Decide whether the link between two commands has settled.
 *
 * Traffic-only inputs, deliberately: the session knows (a) when a byte last
 * arrived (`lastTrafficAtMs`), and (b) how many duplicate request copies the
 * just-finished command sent beyond the one whose reply it consumed
 * (`pendingDuplicateReplies`). The rule is both halves, as required:
 *
 *   settled  <=>  every known duplicate has produced a recognized reply
 *                 AND no byte has arrived for `quietMs`.
 *
 * The quiet window alone is not enough right after a busy command: a
 * duplicate the device has queued behind the current one may still be a full
 * service interval away. Counting the copies the page transmitted is what
 * makes "the device has caught up" observable without any device-side
 * signal. `"overdue"` bounds the wait when the device dropped a copy
 * entirely; the caller logs it and proceeds rather than stalling.
 */
export function decideLinkSettled({
  nowMs,
  lastTrafficAtMs,
  pendingDuplicateReplies = 0,
  quietMs = SETTLE_QUIET_MS,
  waitStartedAtMs = nowMs,
  maxWaitMs = SETTLE_MAX_WAIT_MS,
}) {
  const quietElapsed = nowMs - lastTrafficAtMs;
  if (pendingDuplicateReplies <= 0 && quietElapsed >= quietMs) {
    return SETTLE_SETTLED;
  }
  if (nowMs - waitStartedAtMs >= maxWaitMs) {
    return SETTLE_OVERDUE;
  }
  if (pendingDuplicateReplies > 0) {
    return SETTLE_WAITING_DUPLICATES;
  }
  return SETTLE_WAITING_QUIET;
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
