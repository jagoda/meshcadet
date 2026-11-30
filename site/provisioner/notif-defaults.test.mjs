// notif-defaults.test.mjs — pre-check logic for the provisioner's
// notification-defaults panel (`site/provisioner/notif-defaults.js`).
//
// The defect this guards: `FRAME_SET_NOTIF_DEFAULTS` was write-only, so the
// panel could only ever WRITE defaults and had to start with both checkboxes
// unchecked — which reads as "the device has both off" even when it does not.
// With `FRAME_QUERY_NOTIF_DEFAULTS` the panel reflects the device instead, but
// only if the boxes are actually pre-checked from the answer — and only if
// "the device did not answer" (older firmware predates the frame) is presented
// as an explicit unknown state rather than as the same two unchecked boxes.
//
// Plain `node`, zero dependencies (no package.json), same build-step-free
// posture as `codec.conformance.test.mjs` / `contact-uri.test.mjs`:
//
//   node site/provisioner/notif-defaults.test.mjs
//
// The module under test is deliberately DOM-free; `applyNotifDefaultsState`
// takes structural `{ checked }` / `{ textContent }` objects, so no DOM shim is
// needed here.

import assert from "node:assert/strict";
import {
  NOTIF_DEFAULTS_UNKNOWN,
  applyNotifDefaultsState,
  resolveNotifDefaultsState,
} from "./notif-defaults.js";

const tests = [];
function test(name, fn) {
  tests.push({ name, fn });
}

// ── Known: the device answered, so the boxes reflect the device ──────────────

test("a known visual-only pair pre-checks visual and leaves audible unchecked", () => {
  const state = resolveNotifDefaultsState({ ok: true, visual: true, audible: false });
  assert.equal(state.known, true);
  assert.equal(state.visual, true);
  assert.equal(state.audible, false);
  assert.match(state.message, /visual=on/);
  assert.match(state.message, /audible=off/);
});

test("a known audible-only pair pre-checks audible and leaves visual unchecked", () => {
  const state = resolveNotifDefaultsState({ ok: true, visual: false, audible: true });
  assert.equal(state.known, true);
  assert.equal(state.visual, false);
  assert.equal(state.audible, true);
});

test("a known both-on pair pre-checks both boxes", () => {
  const state = resolveNotifDefaultsState({ ok: true, visual: true, audible: true });
  assert.equal(state.known, true);
  assert.equal(state.visual, true);
  assert.equal(state.audible, true);
});

test("a known both-off pair is NOT the unknown state", () => {
  // The critical distinction: two unchecked boxes from a real answer must be
  // reported as known-off, never as "we don't know".
  const state = resolveNotifDefaultsState({ ok: true, visual: false, audible: false });
  assert.equal(state.known, true, "an answered query is always known, even when both are off");
  assert.doesNotMatch(state.message, /unknown/);
});

test("a known answer's message names both values", () => {
  const state = resolveNotifDefaultsState({ ok: true, visual: true, audible: true });
  assert.match(state.message, /visual=on/);
  assert.match(state.message, /audible=on/);
});

// ── Unsupported: older firmware answers nothing ──────────────────────────────

test("an unsupported query is the explicit unknown state, not two unchecked boxes", () => {
  const state = resolveNotifDefaultsState({ ok: false });
  assert.equal(state.known, false, "a missing answer must never read as a known 'both off'");
  assert.equal(state.visual, false);
  assert.equal(state.audible, false);
  assert.equal(state.message.includes(NOTIF_DEFAULTS_UNKNOWN), true);
});

test("the unknown message says the boxes are what will be written, not what is stored", () => {
  const state = resolveNotifDefaultsState({ ok: false });
  assert.match(state.message, /Saving still works/);
  assert.match(state.message, /not what the device stores/);
});

test("any rejection shape lands on the unknown state (never throws)", () => {
  // `renderNotifDefaults` passes `{ ok: false }`, but a mis-shaped probe result
  // must not lose the whole status render.
  for (const outcome of [undefined, null, {}, { ok: "yes" }]) {
    const state = resolveNotifDefaultsState(outcome);
    assert.equal(state.known, false);
    assert.equal(state.message.includes(NOTIF_DEFAULTS_UNKNOWN), true);
  }
});

// ── Applying the state to the panel ─────────────────────────────────────────

function fakeDom() {
  return {
    visual: { checked: true },
    audible: { checked: true },
    status: { textContent: "" },
  };
}

test("applying a known pair sets both boxes from the device, overriding stale checks", () => {
  const dom = fakeDom(); // starts with both boxes CHECKED (stale local state)
  applyNotifDefaultsState(
    dom.visual,
    dom.audible,
    dom.status,
    resolveNotifDefaultsState({ ok: true, visual: false, audible: true })
  );
  assert.equal(dom.visual.checked, false);
  assert.equal(dom.audible.checked, true);
  assert.match(dom.status.textContent, /visual=off/);
  assert.match(dom.status.textContent, /audible=on/);
});

test("applying the unknown state clears both boxes AND says why", () => {
  const dom = fakeDom();
  applyNotifDefaultsState(
    dom.visual,
    dom.audible,
    dom.status,
    resolveNotifDefaultsState({ ok: false })
  );
  assert.equal(dom.visual.checked, false);
  assert.equal(dom.audible.checked, false);
  assert.equal(
    dom.status.textContent.includes(NOTIF_DEFAULTS_UNKNOWN),
    true,
    "the panel must name the reason instead of showing two unexplained empty boxes"
  );
});

// ── Runner ──────────────────────────────────────────────────────────────────

let failed = 0;
for (const { name, fn } of tests) {
  try {
    fn();
    console.log(`ok   ${name}`);
  } catch (err) {
    failed += 1;
    console.error(`FAIL ${name}`);
    console.error(`     ${err.message}`);
  }
}

if (failed > 0) {
  console.error(`\nnotif-defaults: ${failed}/${tests.length} test(s) FAILED`);
  process.exit(1);
}
console.log(`\nnotif-defaults: OK — ${tests.length} tests passed.`);
