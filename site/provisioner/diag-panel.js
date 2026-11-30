// diag-panel.js — DOM construction for the provisioner page's developer-only
// diagnostic panel.
//
// The panel is built here, in JavaScript, rather than sitting hidden in
// `provisioner.html`. That is the whole point of the hash gate: with the flag
// off the document contains no diagnostic panel, no log <pre>, no action
// buttons, no enable/disable control, and no diagnostic placeholder text —
// `mountDiagnosticPanel` returns before it creates a single node. See
// `diag-flag.js` for the trigger and why it is read once at load.
//
// Keeping this out of `provisioner.js` also keeps the builder host-testable:
// it takes a `Document`-shaped object and an anchor element instead of reading
// globals, so `diag-panel.test.mjs` can drive it with a recording stub and
// assert that an off flag performs ZERO DOM calls. There is no browser DOM
// harness in this repository (no package.json/node_modules by design), so the
// stub plus the documented manual check in that test file is the coverage.
//
// No build step: plain ES module, loaded directly by the browser and by
// `node --test`.

import { isDiagnosticLogEnabled } from "./diag-flag.js";

function make(doc, tag, { id, className, text, attrs } = {}) {
  const node = doc.createElement(tag);
  if (id !== undefined) node.id = id;
  if (className !== undefined) node.className = className;
  if (text !== undefined) node.textContent = text;
  if (attrs !== undefined) {
    for (const [name, value] of Object.entries(attrs)) {
      node.setAttribute(name, value);
    }
  }
  return node;
}

function paragraph(doc, className, ...children) {
  const node = make(doc, "p", className === null ? {} : { className });
  for (const child of children) {
    node.appendChild(typeof child === "string" ? doc.createTextNode(child) : child);
  }
  return node;
}

/**
 * Build the diagnostic panel and return its wiring refs. Exported separately
 * from `mountDiagnosticPanel` so a caller that already decided to enable the
 * mode can own where the panel goes.
 */
export function createDiagnosticPanel(doc) {
  const panel = make(doc, "div", { id: "diag-panel", className: "flash-panel" });

  const heading = make(doc, "h2", { text: "Diagnostic log" });
  const intro = paragraph(
    doc,
    "muted",
    "Developer switch: this panel exists only when the page was loaded with the exact " +
      "#diagnostic_log fragment. Every received chunk is logged with a millisecond timestamp as " +
      "escaped text and hex, alongside every frame sent, every retry, and the modem-control lines " +
      "reported by getSignals(). This is evidence, not a fix: the default connect path is unchanged."
  );

  const warnBox = make(doc, "div", { className: "warn-box" });
  warnBox.appendChild(
    paragraph(
      doc,
      null,
      make(doc, "strong", { text: "Privacy:" }),
      " the log records every byte the device sends — including provisioning data, and private " +
        "message text if you export history while diagnostics are on. Do not export history in this " +
        "mode, and treat the copied log as private."
    )
  );

  const resetButton = make(doc, "button", {
    id: "diag-reset-button",
    className: "btn btn-ghost",
    text: "Reset into app",
  });
  resetButton.type = "button";
  resetButton.disabled = true;

  const releaseLinesButton = make(doc, "button", {
    id: "diag-release-lines-button",
    className: "btn btn-ghost",
    text: "Release lines only",
  });
  releaseLinesButton.type = "button";
  releaseLinesButton.disabled = true;

  const actions = make(doc, "div", { className: "cta-row" });
  actions.appendChild(resetButton);
  actions.appendChild(releaseLinesButton);

  const actionsNote = paragraph(
    doc,
    "muted footnote",
    make(doc, "strong", { text: "Reset into app" }),
    " holds the chip in reset with BOOT/IO0 high, releases it, waits 2 s, then sends one " +
      "QUERY_STATUS through the normal retry path. ",
    make(doc, "strong", { text: "Release lines only" }),
    " just sets DTR and RTS low; click Refresh status afterwards to retry. One click each, no " +
      "automatic retries."
  );

  const failureNote = paragraph(
    doc,
    "muted footnote",
    "If a link failure is detected, automatic retries stop. Diagnostic mode deliberately leaves the " +
      "port open so the actions above can run — click Disconnect (or close this tab) when you are done. " +
      "Nothing reconnects or retries on its own."
  );

  const log = make(doc, "pre", {
    id: "diag-log",
    className: "diag-log",
    attrs: { "aria-label": "Diagnostic log" },
  });

  const recoveryHeading = make(doc, "h3", { text: "If the device wedges the USB port" });
  const recoveryList = make(doc, "ol", { className: "muted footnote diag-recovery" });
  for (const item of [
    "Close this tab. The page closes the port on unload and on every error path, but a wedged USB stack can outlive it.",
    "Disconnect the USB cable at the device. Prefer a powered USB hub, so a wedged device can be unplugged without touching the host's own controller.",
    "Wait a few seconds, reconnect, then reload this page with #diagnostic_log still in the address bar.",
    "If the device's port never comes back, a host reboot is the last resort — not the first step.",
    "Do not click Connect repeatedly while the device is cycling: repeated open/close is what can amplify the wedge.",
  ]) {
    recoveryList.appendChild(make(doc, "li", { text: item }));
  }

  for (const child of [
    heading,
    intro,
    warnBox,
    actions,
    actionsNote,
    failureNote,
    log,
    recoveryHeading,
    recoveryList,
  ]) {
    panel.appendChild(child);
  }

  return { panel, log, resetButton, releaseLinesButton };
}

/**
 * Mount the diagnostic panel immediately before `anchor` — but only when
 * `hash` is the exact developer fragment. Off means no DOM: this function
 * returns `null` without calling `doc.createElement` even once, which is what
 * `diag-panel.test.mjs` asserts with a recording stub.
 */
export function mountDiagnosticPanel(doc, anchor, hash) {
  if (!isDiagnosticLogEnabled(hash)) {
    return null;
  }
  const ui = createDiagnosticPanel(doc);
  anchor.before(ui.panel);
  return ui;
}
