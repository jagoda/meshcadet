// diag-panel.test.mjs — host-side coverage for the provisioner page's
// developer-only diagnostic panel construction.
//
// WHY A RECORDING STUB, NOT A REAL DOM: this repository deliberately has no
// package.json/node_modules and no browser DOM harness (site/README.md "no
// build step, on purpose"), and adding jsdom just for this one panel would be
// a heavyweight dependency for a developer-only surface. `diag-panel.js`
// therefore takes a Document-shaped object instead of reading globals, and
// this test drives it with a tiny recording stub:
//
//   * every off value (absent/empty/near-miss) must return null and perform
//     ZERO `createElement`/`createTextNode`/`before` calls — the executable
//     proof that the page creates no diagnostic DOM with the flag off;
//   * the exact `#diagnostic_log` value must build and mount the panel before
//     the given anchor, with the log <pre>, both action buttons, and the
//     "treat the copied log as private" warning present.
//
// The shipped provisioner.html is also statically asserted to contain no
// `id="diag-…"` elements and no diagnostic copy, so the no-DOM property does
// not depend on the stub alone.
//
// MANUAL BROWSER CHECK (documented because there is no DOM harness):
//   python3 -m http.server 8000 -d site
//   open http://localhost:8000/provisioner.html
//     DevTools console:
//       document.querySelectorAll('[id^="diag-"]').length === 0
//       document.body.innerText.includes("Diagnostic log") === false
//   then open http://localhost:8000/provisioner.html#diagnostic_log
//       document.getElementById("diag-panel") !== null
//       document.getElementById("diag-log") !== null
//
// Run directly (or via `node --test`):
//
//   node --test site/provisioner/diag-panel.test.mjs

import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { mountDiagnosticPanel } from "./diag-panel.js";

function makeFakeDocument() {
  const created = [];
  let textNodesCreated = 0;

  const doc = {
    createElement(tag) {
      const node = {
        tagName: tag.toUpperCase(),
        id: "",
        className: "",
        textContent: "",
        type: "",
        disabled: false,
        attrs: {},
        children: [],
        setAttribute(name, value) {
          this.attrs[name] = value;
        },
        appendChild(child) {
          this.children.push(child);
          return child;
        },
      };
      created.push(node);
      return node;
    },
    createTextNode(value) {
      textNodesCreated++;
      return { nodeType: 3, textContent: value };
    },
  };

  return {
    doc,
    created,
    textNodeCount: () => textNodesCreated,
  };
}

function makeAnchor() {
  return {
    insertedBefore: [],
    before(node) {
      this.insertedBefore.push(node);
    },
  };
}

function collectText(node) {
  if (node.nodeType === 3) {
    return node.textContent;
  }
  let out = node.textContent || "";
  for (const child of node.children || []) {
    out += collectText(child);
  }
  return out;
}

function byId(nodes, id) {
  return nodes.find((node) => node.id === id) ?? null;
}

const OFF_HASHES = [
  ["absent", ""],
  ["undefined", undefined],
  ["near-miss #diagnostic", "#diagnostic"],
  ["near-miss #diag", "#diag"],
  ["wrong case", "#Diagnostic_Log"],
  ["query-looking", "#diagnostic_log=1"],
  ["path-looking", "#diagnostic_log/extra"],
  ["missing leading #", "diagnostic_log"],
  ["old ?diag=1 query", "?diag=1"],
];

for (const [label, hash] of OFF_HASHES) {
  test(`off flag (${label}) builds and mounts NOTHING`, () => {
    const { doc, created, textNodeCount } = makeFakeDocument();
    const anchor = makeAnchor();

    assert.equal(mountDiagnosticPanel(doc, anchor, hash), null);
    assert.equal(created.length, 0, "no element may be created with the flag off");
    assert.equal(textNodeCount(), 0, "no text node may be created with the flag off");
    assert.equal(anchor.insertedBefore.length, 0, "nothing may be mounted with the flag off");
  });
}

test("exact #diagnostic_log builds and mounts the panel before the anchor", () => {
  const { doc, created } = makeFakeDocument();
  const anchor = makeAnchor();

  const ui = mountDiagnosticPanel(doc, anchor, "#diagnostic_log");
  assert.notEqual(ui, null);

  assert.equal(created.length > 0, true);
  assert.equal(anchor.insertedBefore.length, 1);
  assert.equal(anchor.insertedBefore[0], ui.panel);

  assert.equal(ui.panel.id, "diag-panel");
  assert.equal(ui.panel.className, "flash-panel");

  const heading = created.find((node) => node.tagName === "H2");
  assert.equal(heading?.textContent, "Diagnostic log");

  const log = byId(created, "diag-log");
  assert.notEqual(log, null);
  assert.equal(log.tagName, "PRE");
  assert.equal(log.className, "diag-log");
  assert.equal(log.attrs["aria-label"], "Diagnostic log");
  assert.equal(ui.log, log);

  const resetButton = byId(created, "diag-reset-button");
  const releaseLinesButton = byId(created, "diag-release-lines-button");
  assert.notEqual(resetButton, null);
  assert.notEqual(releaseLinesButton, null);
  assert.equal(resetButton.textContent, "Reset into app");
  assert.equal(releaseLinesButton.textContent, "Release lines only");
  assert.equal(resetButton.type, "button");
  assert.equal(releaseLinesButton.type, "button");
  assert.equal(resetButton.disabled, true);
  assert.equal(releaseLinesButton.disabled, true);
  assert.equal(ui.resetButton, resetButton);
  assert.equal(ui.releaseLinesButton, releaseLinesButton);

  const text = collectText(ui.panel);
  assert.match(text, /treat the copied log as private/);
  assert.match(text, /#diagnostic_log/);
  assert.doesNotMatch(text, /Enable diagnostic log/);

  // There is no enable/disable control in the panel or the built tree.
  assert.equal(created.some((node) => node.tagName === "INPUT"), false);
  assert.equal(byId(created, "diag-enabled-checkbox"), null);
});

test("provisioner.html ships no diagnostic elements or copy", () => {
  const html = readFileSync(new URL("../provisioner.html", import.meta.url), "utf-8");
  assert.doesNotMatch(html, /id="diag-/);
  assert.doesNotMatch(html, /Diagnostic log/);
  assert.doesNotMatch(html, /Enable diagnostic log/);
  assert.doesNotMatch(html, /\?diag=1/);
});

test("provisioner.js mounts the panel only through the hash-gated helper", () => {
  const js = readFileSync(new URL("../provisioner.js", import.meta.url), "utf-8");
  assert.match(js, /mountDiagnosticPanel\(document, statusPanel, readDiagnosticLogHash\(\)\)/);
  assert.match(js, /if \(ui === null\) \{\s*return;\s*\}/);
  assert.doesNotMatch(js, /getElementById\("diag-/);
  assert.doesNotMatch(js, /diag-enabled-checkbox/);
  assert.doesNotMatch(js, /\?diag=1/);
});
