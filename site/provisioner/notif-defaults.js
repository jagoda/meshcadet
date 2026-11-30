// notif-defaults.js — DOM-free resolution of the notification-defaults panel
// state from a `FRAME_QUERY_NOTIF_DEFAULTS` attempt.
//
// Split out of `provisioner.js` (which touches `document`/`navigator` at module
// scope and therefore cannot be imported by a plain `node` test) so the
// pre-check decision — the part that can be WRONG — is unit-testable under
// `node --test` the same way `codec.js`, `contact-uri.js` and `diag-flag.js`
// are. The DOM application stays in `provisioner.js`'s `renderNotifDefaults`.
//
// The gap this exists to close: `FRAME_SET_NOTIF_DEFAULTS` used to be the only
// notif frame, so the panel could only ever WRITE defaults and had to start
// with both checkboxes unchecked — which reads as "the device has both off"
// even when it does not. With `FRAME_QUERY_NOTIF_DEFAULTS` the panel can
// reflect the device instead. But the query is OPTIONAL for older firmware to
// answer (a provisioned device predating the frame emits no reply at all), and
// "no answer" must not degrade into the same two unchecked boxes as a
// genuinely-known `visual=false audible=false`. So every state here is
// explicit: KNOWN (reflect the pair) or UNKNOWN (say so, do not pretend).

/**
 * Panel state for a device that answered the query.
 * @typedef {{ known: true, visual: boolean, audible: boolean, message: string }} NotifDefaultsKnown
 */

/**
 * Panel state for a device that did not answer (older firmware, or a
 * transient read failure).
 * @typedef {{ known: false, visual: boolean, audible: boolean, message: string }} NotifDefaultsUnknown
 */

/**
 * Text shown in the panel when the device did not answer the query. Wording
 * deliberately mirrors the CLI's degraded board line
 * (`host/src/main.rs`'s `format_board`: "(unknown — firmware predates
 * device-info)") and the provisioner page's `DEVICE_INFO_UNKNOWN`: a parenthetical
 * naming the reason, never a plausible-looking value.
 */
export const NOTIF_DEFAULTS_UNKNOWN =
  "(unknown — this firmware predates the notification-defaults query)";

/**
 * Turn a query outcome into the panel state.
 *
 * @param {{ ok: true, visual: boolean, audible: boolean }
 *         | { ok: false, reason?: string }} outcome
 *   `ok: true` with the decoded pair, or `ok: false` for any rejection (no
 *   reply / timeout / decode error / device error). A falsy/absent outcome is
 *   treated as the unknown case rather than throwing: a page handler must never
 *   lose the whole status render to a mis-shaped probe result.
 * @returns {NotifDefaultsKnown | NotifDefaultsUnknown}
 */
export function resolveNotifDefaultsState(outcome) {
  if (outcome && outcome.ok === true) {
    const visual = outcome.visual === true;
    const audible = outcome.audible === true;
    return {
      known: true,
      visual,
      audible,
      message: `Current: visual=${visual ? "on" : "off"}, audible=${
        audible ? "on" : "off"
      }.`,
    };
  }
  // Both boxes stay UNCHECKED — the write path still works, so the form must
  // stay usable — but the panel says the state is unknown so nobody reads the
  // two empty boxes as the device's stored values.
  return {
    known: false,
    visual: false,
    audible: false,
    message: `Current ${NOTIF_DEFAULTS_UNKNOWN}. Saving still works; the boxes show what you are about to write, not what the device stores.`,
  };
}

/**
 * Apply a resolved state to plain checkbox-like objects and a status-like
 * object. Kept here (not in `provisioner.js`) so the "pre-check reflects the
 * device, and the unsupported path says so instead of leaving a silent blank"
 * contract is asserted by the same test that asserts the resolution.
 *
 * Deliberately structural — `{ checked }` and `{ textContent }` — so the test
 * can pass literals instead of dragging in a DOM.
 *
 * @param {{ checked: boolean }} visualBox
 * @param {{ checked: boolean }} audibleBox
 * @param {{ textContent: string }} statusEl
 * @param {NotifDefaultsKnown | NotifDefaultsUnknown} state
 */
export function applyNotifDefaultsState(visualBox, audibleBox, statusEl, state) {
  visualBox.checked = state.visual;
  audibleBox.checked = state.audible;
  statusEl.textContent = state.message;
}
