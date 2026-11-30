// link-health.js — pure decisions and wording for Web Serial link failures
// that `session.js` must detect without guessing.
//
// Kept separate from `session.js` so the two safety-critical decisions are
// host-testable with plain `node --test`, with no fake SerialPort and no
// timers:
//
//   1. `shouldSuspectReenumeration(...)` — after a command has been waiting
//      for its full detection window, has the device produced ZERO bytes and
//      ZERO frames since `port.open()`? If so, the USB handle is more likely
//      stale (the device re-enumerated) than merely slow, and the page must
//      stop retrying, close the port, and tell the user to unplug/replug
//      rather than loop open/close against a churning device.
//
//   2. `describeLinkSilence(...)` — the human-readable evidence for the two
//      genuinely different silence cases: "nothing at all arrived" (stale or
//      dead handle) versus "a boot banner arrived but no valid frame did"
//      (the chip is alive and reset, but the app is not answering — possibly
//      still in the ROM bootloader).
//
// No build step: plain ES module, loaded directly by the browser and by
// `node --test`.

/**
 * How long after a command starts the page waits for *any* evidence of life
 * (a received byte or a complete provisioning frame) before treating total
 * silence as re-enumeration/dead-handle rather than "slow but working".
 *
 * Deliberately much shorter than the transport's 10 s `RETRY_TOTAL_MS`: the
 * original 10 s budget only ever applied to a device that was at least
 * talking. Zero bytes across multiple retry attempts is the signature of a
 * stale handle, and waiting the full 10 s while re-opening/re-writing to a
 * churning device is the plausible host-USB-wedge amplifier — so this
 * window is what makes the page stop early and say so instead.
 */
export const REENUMERATION_WINDOW_MS = 3_000;

/**
 * Decide whether the current wait looks like re-enumeration rather than a
 * slow reply.
 *
 * All inputs are explicit (no `Date.now()` inside) so the decision is
 * deterministic and testable:
 * - `nowMs`                — current wall clock in ms.
 * - `connectedAtMs`        — when `port.open()` resolved; 0 if not connected.
 * - `commandStartedAtMs`   — when the current command first sent; 0 if no
 *                            command is in flight (a healthy idle session
 *                            must never be judged by this function).
 * - `bytesSinceConnect`    — raw bytes received since `port.open()`.
 * - `framesSinceConnect`   — complete, CRC-valid provisioning frames decoded
 *                            since `port.open()`.
 * - `windowMs`             — override for tests; defaults to
 *                            `REENUMERATION_WINDOW_MS`.
 *
 * Returns `true` only when a command has been waiting for the whole window,
 * the connection has existed for at least that long, and BOTH byte and frame
 * counts are still zero. A single byte (even boot-banner noise) disqualifies
 * re-enumeration: the handle demonstrably still delivers data, so the problem
 * is the device/firmware, not a stale USB claim.
 */
export function shouldSuspectReenumeration({
  nowMs,
  connectedAtMs,
  commandStartedAtMs,
  bytesSinceConnect,
  framesSinceConnect,
  windowMs = REENUMERATION_WINDOW_MS,
}) {
  if (!Number.isFinite(nowMs) || !Number.isFinite(connectedAtMs) || !Number.isFinite(commandStartedAtMs)) {
    return false;
  }
  if (connectedAtMs <= 0 || commandStartedAtMs <= 0) {
    return false;
  }
  if (bytesSinceConnect > 0 || framesSinceConnect > 0) {
    return false;
  }
  return nowMs - connectedAtMs >= windowMs && nowMs - commandStartedAtMs >= windowMs;
}

/**
 * One sentence naming what the silence actually looked like, for use in a
 * timeout/re-enumeration message. `elapsedMs` is the detection window (or
 * how long the read has been stalled).
 *
 * The two branches are deliberately distinct:
 * - zero bytes: nothing came back at all — stale/dead handle or a device
 *   that is not presenting its serial port.
 * - bytes but no frames: the chip is alive and talking, but the provisioning
 *   application is not answering — e.g. a ROM bootloader banner with the
 *   firmware never starting.
 */
export function describeLinkSilence({ bytesSinceConnect, framesSinceConnect, elapsedMs }) {
  if (bytesSinceConnect === 0 && framesSinceConnect === 0) {
    return `no serial data and no provisioning frame arrived in ${elapsedMs} ms`;
  }
  if (framesSinceConnect === 0) {
    return (
      `${bytesSinceConnect} byte(s) arrived but no valid provisioning frame did ` +
      `in ${elapsedMs} ms`
    );
  }
  return `${framesSinceConnect} provisioning frame(s) arrived in ${elapsedMs} ms`;
}
