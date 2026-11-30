// diag-flag.js — the provisioner page's developer-only diagnostic-log switch.
//
// Diagnostic mode is enabled by the EXACT page URL fragment
// `#diagnostic_log`, and by nothing else. It is a developer switch, not a
// product feature: the page contains no enable control, no query-parameter
// trigger, and no diagnostic markup at all until this flag is on (see
// `diag-panel.js`, which mounts the panel only through
// `mountDiagnosticPanel`). With the flag off the mode's code is still loaded
// as a module, but nothing is appended to the document.
//
// Exactness is deliberate. There is no in-repo precedent for accepting a
// path-ish suffix, and tolerating one would make `#diagnostic_log=1` or
// `#diagnostic_log/extra` silently turn on a log that records every received
// byte. If an address bar shows one of those, it is not this switch.
//
// Read ONCE at page load. `hashchange` is deliberately NOT handled: enabling
// mid-session would have to build the panel, install the session's diagnostic
// sink and wire its buttons after the fact; disabling would have to tear down
// a live sink. A half-applied state (panel visible, handlers missing) is worse
// than ignoring the edit. To change the switch, edit the hash and reload.
//
// The only URL surface this module touches is a read of `location.hash`. It
// never reads `location.search`, never assigns to or navigates `location`, and
// never touches `history` — secrets still never go into the URL (ADR-0007's
// security model), and the existing secret-hygiene tests keep their
// no-URL-handling assertion over `provisioner.js` / `provisioner.html`.
//
// No build step: plain ES module, loaded directly by the browser and by
// `node --test` (diag-flag.test.mjs).

/** The exact fragment that enables diagnostic mode. */
export const DIAGNOSTIC_LOG_HASH = "#diagnostic_log";

/**
 * Pure decision function for the flag. `hash` is the raw fragment as the DOM
 * reports it, including the leading `#` (or `""` when there is no fragment).
 * Only the exact string `#diagnostic_log` is true; every near miss fails
 * closed. Tested with a table of exact/absent/empty/near-miss values in
 * `diag-flag.test.mjs`.
 */
export function isDiagnosticLogEnabled(hash) {
  return hash === DIAGNOSTIC_LOG_HASH;
}

/**
 * Read the page fragment once at load and return it for the pure parser.
 * `location` is injectable so the parser/wrapper pair is testable under plain
 * `node` without a DOM; the page calls it with no argument. A missing or
 * malformed `location` degrades to "no fragment" — fail closed, never enable
 * the log by accident.
 */
export function readDiagnosticLogHash(location = globalThis.location) {
  return typeof location?.hash === "string" ? location.hash : "";
}
