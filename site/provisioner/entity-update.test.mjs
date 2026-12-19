// entity-update.test.mjs — static/source coverage for the web provisioner's
// in-place edit controls (`session.updateContact` / `updateChannel` /
// `updateRoom` and the provisioner.js handlers wiring them to the DOM).
//
// provisioner.js cannot be loaded under plain `node` (top-level
// `document.getElementById` calls — same constraint every other static
// provisioner test documents), so this asserts directly over the shipped
// source text that the controls exist, are wired to the update session
// methods, preserve the existing secret-hygiene discipline for the channel
// rename secret field, and that `clearFormStatuses` scrubs the new secret
// field on disconnect.
//
// Plain `node`, zero dependencies (no package.json). Run directly:
//
//   node site/provisioner/entity-update.test.mjs

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";
import { extractFunctionBody, countValueClears } from "./secret-hygiene-test-helpers.mjs";

let checks = 0;
function ok(cond, label) {
  assert.ok(cond, label);
  checks++;
}

const here = path.dirname(fileURLToPath(import.meta.url));
const siteDir = path.resolve(here, "..");
const provisionerJs = readFileSync(path.join(siteDir, "provisioner.js"), "utf-8");
const provisionerHtml = readFileSync(path.join(siteDir, "provisioner.html"), "utf-8");

// ── HTML controls ──────────────────────────────────────────────────────────

ok(/id="rename-channel-form"/.test(provisionerHtml), "provisioner.html declares the rename-channel form");
ok(/id="rename-channel-secret"/.test(provisionerHtml), "provisioner.html declares rename-channel-secret");
ok(/id="rename-channel-name"/.test(provisionerHtml), "provisioner.html declares rename-channel-name");
ok(/id="rename-channel-button"/.test(provisionerHtml), "provisioner.html declares the rename-channel button");
ok(/id="rename-channel-status"/.test(provisionerHtml), "provisioner.html declares rename-channel status");

const renameSecretTag = provisionerHtml.match(/<input[^>]*id="rename-channel-secret"[^>]*>/);
ok(renameSecretTag !== null, "found the rename-channel-secret input tag");
ok(/type="password"/.test(renameSecretTag[0]), "rename-channel-secret must be type=password");
ok(/autocomplete="off"/.test(renameSecretTag[0]), "rename-channel-secret must have autocomplete=off");
const renameFormTag = provisionerHtml.match(/<form[^>]*id="rename-channel-form"[^>]*>/);
ok(renameFormTag !== null && /autocomplete="off"/.test(renameFormTag[0]), "rename-channel-form must have autocomplete=off");

ok(/id="contacts-table-body"/.test(provisionerHtml), "contacts table remains present");
ok(/id="rooms-table-body"/.test(provisionerHtml), "rooms table remains present");

// ── JS handlers and wiring ─────────────────────────────────────────────────

for (const fn of [
  "handleContactTelemetryToggle",
  "handleRenameContact",
  "handleRenameChannel",
  "handleRenameRoom",
]) {
  ok(new RegExp(`(?:async\\s+)?function\\s+${fn}\\s*\\(`).test(provisionerJs), `provisioner.js defines ${fn}`);
}

ok(
  /renameChannelForm\.addEventListener\("submit",\s*\(event\)\s*=>\s*\{\s*event\.preventDefault\(\);\s*handleRenameChannel\(\);\s*\}\)/s.test(provisionerJs),
  "rename-channel form submit is wired to handleRenameChannel"
);

const renderContactsBody = extractFunctionBody(ok, provisionerJs, "renderContacts");
ok(/session\.updateContact/.test(extractFunctionBody(ok, provisionerJs, "handleContactTelemetryToggle")), "telemetry checkbox calls session.updateContact");
ok(/session\.updateContact/.test(extractFunctionBody(ok, provisionerJs, "handleRenameContact")), "contact Rename button calls session.updateContact");
ok(/session\.updateChannel/.test(extractFunctionBody(ok, provisionerJs, "handleRenameChannel")), "channel rename form calls session.updateChannel");
ok(/session\.updateRoom/.test(extractFunctionBody(ok, provisionerJs, "handleRenameRoom")), "room Rename button calls session.updateRoom");

ok(/document\.createElement\("input"\)/.test(renderContactsBody) && /type = "checkbox"/.test(renderContactsBody), "contact rows render a telemetry checkbox control");
ok(/handleContactTelemetryToggle/.test(renderContactsBody), "contact telemetry checkbox is wired to its handler");
ok(/handleRenameContact/.test(renderContactsBody), "contact rows have a rename control wired to its handler");

const renderRoomsBody = extractFunctionBody(ok, provisionerJs, "renderRooms");
ok(/handleRenameRoom/.test(renderRoomsBody), "room rows have a rename control wired to its handler");

// ── Secret scrubbing on every exit path for the rename-channel secret ────

const renameChannelBody = extractFunctionBody(ok, provisionerJs, "handleRenameChannel");
ok(/renameChannelForm\.reset\(\)/.test(renameChannelBody), "handleRenameChannel resets the form on success");
ok(
  countValueClears(renameChannelBody, "renameChannelSecret") >= 1,
  "handleRenameChannel clears renameChannelSecret.value on failure"
);
const clearStatusesBody = extractFunctionBody(ok, provisionerJs, "clearFormStatuses");
ok(
  countValueClears(clearStatusesBody, "renameChannelSecret") >= 1,
  "clearFormStatuses clears renameChannelSecret.value on disconnect"
);

console.log(`entity-update.test: OK — ${checks} check(s) passed.`);
