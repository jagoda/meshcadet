// provisioner.js — UI glue for provisioner.html: Web Serial connect ->
// status/identity + MeshCore contact QR (M1), the M2 non-sensitive
// provisioning **writes** (contact/channel list+add/remove, notification
// defaults, device-name set, commit), the M2 **sensitive-data** surface:
// admin-PIN set/reset, history export (local download), and history clear,
// and (meshcadet-room-web-provisioner) room-server provisioning: room
// list/add/remove plus its `type=3` QR/URI (see the "Rooms" section below),
// and (meshcadet-lock-web-provisioner) the screen-lock surface: a 4-digit
// lock PIN distinct from the admin PIN, plus enable/timeout controls (see
// the "Screen lock" section below and docs/adr/0013-screen-lock-policy-layer.md).
//
// No build step (site/README.md convention): plain ES module, loaded
// directly by the browser. The QR library is VENDORED locally at
// ./vendor/qrcode.js (a pre-bundled build of the "qrcode" npm package —
// soldair/node-qrcode, pure JS, no native deps) rather than imported from a
// CDN — this is the one page on the site that handles secrets (channel
// secret, admin PIN, room guest password — see below), so it does not load
// ANY third-party script origin (meshcadet-channel-secret-leak-security-
// audit finding B3; see vendor/qrcode.js's own header for why, and for
// upgrade instructions). Contrast flash.html, which has no secrets to
// protect and still CDN-imports esp-web-tools/esptool-js.
//
// Client-side security model (docs/adr/0007-provisioner-codec.md): no
// analytics/telemetry, nothing sent to a server (GitHub Pages is fully
// static). Every secret this page touches — a generated channel secret, the
// admin PIN, the screen-lock PIN (docs/adr/0013-screen-lock-policy-layer.md),
// a room's guest password (ADR-0002 §4/ADR-0001 §4), and exported
// private-message history — is created/handled only in this page and either
// sent to the device over the already-open serial connection or offered to
// the user as an explicit local download; it is never logged, never placed
// in the URL, and never written to `localStorage`/`sessionStorage`.
// Specifically: the PIN and guest-password fields are cleared the instant
// they're sent (and `session.setPin`/`session.setLockPin`/`session.addRoom`
// each scrub their own buffer), and history text is written to disk only on
// an explicit "Download transcript" click, never auto-downloaded and never
// console-logged.
//
// One explicit, developer-only exception exists for the connect-wedge
// investigation: the exact `#diagnostic_log` page fragment enables an
// on-page diagnostic log that records every raw RECEIVED chunk (text + hex)
// to a <pre>. It records no outgoing payload, so PINs, guest passwords and
// channel secrets are still never logged; it CAN capture exported history
// text, so the page warns against using it during a history export. The flag
// is read once at load; see provisioner/diag-flag.js.

import {
  ProvisionerSession,
  DeviceError,
  LinkStalledError,
  ReenumerationSuspectedError,
} from "./provisioner/session.js";
import { formatError, formatEvent } from "./provisioner/diag-log.js";
import { readDiagnosticLogHash } from "./provisioner/diag-flag.js";
import { mountDiagnosticPanel } from "./provisioner/diag-panel.js";
import { bytesToHex, LOCK_SCREEN_ENABLE } from "./provisioner/codec.js";
import {
  MAX_BACKUP_LEN,
  decodeConfigBackup,
  scrubConfigBackup,
  summarizeConfigBackup,
} from "./provisioner/config-backup.js";
import { buildContactUri, buildRoomUri, cardToUri } from "./provisioner/contact-uri.js";
import { buildChannelUri } from "./provisioner/channel-uri.js";
import {
  validatePubkeyHex,
  validateChannelSecretHex,
  validateChannelName,
  validateContactName,
  validateDeviceName,
  validatePin,
  validateRoomPassword,
  validateLockPin,
  validateLockTimeout,
  validateRegionName,
} from "./provisioner/validation.js";
import { formatHistoryTranscript } from "./provisioner/history-format.js";
import {
  applyNotifDefaultsState,
  resolveNotifDefaultsState,
} from "./provisioner/notif-defaults.js";
import QRCode from "./vendor/qrcode.js";

const unsupportedPanel = document.getElementById("unsupported-panel");
const connectPanel = document.getElementById("connect-panel");
const connectButton = document.getElementById("connect-button");
const disconnectButton = document.getElementById("disconnect-button");
const refreshButton = document.getElementById("refresh-button");
const connectStatus = document.getElementById("connect-status");
const statusPanel = document.getElementById("status-panel");
const qrPanel = document.getElementById("qr-panel");
const qrCanvas = document.getElementById("qr-canvas");
const qrUri = document.getElementById("qr-uri");
const cardUriEl = document.getElementById("card-uri");
const cardUriCopyButton = document.getElementById("card-uri-copy-button");
const cardUriStatus = document.getElementById("card-uri-status");

const fields = {
  provisioned: document.getElementById("stat-provisioned"),
  board: document.getElementById("stat-board"),
  name: document.getElementById("stat-name"),
  pubkey: document.getElementById("stat-pubkey"),
  contacts: document.getElementById("stat-contacts"),
  channels: document.getElementById("stat-channels"),
  region: document.getElementById("stat-region"),
  battery: document.getElementById("stat-battery"),
  gpsFix: document.getElementById("stat-gps-fix"),
  gpsCoords: document.getElementById("stat-gps-coords"),
  gpsClock: document.getElementById("stat-gps-clock"),
};

// ── M2 write-surface DOM refs ─────────────────────────────────────────────

const setNameForm = document.getElementById("set-name-form");
const setNameInput = document.getElementById("set-name-input");
const setNameButton = document.getElementById("set-name-button");
const setNameStatus = document.getElementById("set-name-status");

const contactsPanel = document.getElementById("contacts-panel");
const contactsTableBody = document.getElementById("contacts-table-body");
const addContactForm = document.getElementById("add-contact-form");
const addContactPubkey = document.getElementById("add-contact-pubkey");
const addContactName = document.getElementById("add-contact-name");
const addContactTelemetry = document.getElementById("add-contact-telemetry");
const addContactButton = document.getElementById("add-contact-button");
const addContactStatus = document.getElementById("add-contact-status");

const channelsPanel = document.getElementById("channels-panel");
const channelsTableBody = document.getElementById("channels-table-body");
const addChannelForm = document.getElementById("add-channel-form");
const addChannelSecret = document.getElementById("add-channel-secret");
const addChannelName = document.getElementById("add-channel-name");
const addChannelPrimary = document.getElementById("add-channel-primary");
const addChannelButton = document.getElementById("add-channel-button");
const addChannelStatus = document.getElementById("add-channel-status");
const genChannel128Button = document.getElementById("gen-channel-128-button");
const genChannel256Button = document.getElementById("gen-channel-256-button");
const channelSecretRevealButton = document.getElementById("channel-secret-reveal-button");
const channelSecretCopyButton = document.getElementById("channel-secret-copy-button");
const channelSecretAck = document.getElementById("channel-secret-ack");
const channelSecretAckCheckbox = document.getElementById("channel-secret-ack-checkbox");
const channelShareButton = document.getElementById("channel-share-button");
const channelShareBlock = document.getElementById("channel-share-block");
const channelShareCanvas = document.getElementById("channel-share-canvas");
const channelShareUri = document.getElementById("channel-share-uri");
const channelShareStatus = document.getElementById("channel-share-status");
const channelGeneratedNotice = document.getElementById("channel-generated-notice");
const renameChannelForm = document.getElementById("rename-channel-form");
const renameChannelSecret = document.getElementById("rename-channel-secret");
const renameChannelName = document.getElementById("rename-channel-name");
const renameChannelButton = document.getElementById("rename-channel-button");
const renameChannelStatus = document.getElementById("rename-channel-status");
const delChannelForm = document.getElementById("del-channel-form");
const delChannelSecret = document.getElementById("del-channel-secret");
const delChannelButton = document.getElementById("del-channel-button");
const delChannelStatus = document.getElementById("del-channel-status");

// Tracks whether the CURRENT contents of `add-channel-secret` have actually
// been SEEN by the operator (revealed in cleartext via the Show toggle) or
// successfully copied to the clipboard, since the field was last generated
// or hand-edited. `add-channel-secret` is `type="password"` by default
// (provisioner.html), so a generated secret can otherwise sit there, never
// looked at, while the operator clicks "Add channel" straight away — and
// because del-channel needs the exact secret (the channels table only shows
// a 1-byte hash, provisioner.html "Remove channel"), that channel then
// becomes permanently unremovable. `handleAddChannel` below gates on this
// flag; see `setChannelSecretConfirmed`.
let channelSecretConfirmed = false;

// ADR-0019 §D9a: a locally generated secret exists on THIS device only.
// This notice stays on the status line after a generate until the field is
// edited — the point is that the operator sees it while they add the channel
// (and while the share affordance is enabled), not just for a moment.
const CHANNEL_GENERATED_NOTICE =
  "New key — no other device has it yet. Share it (below) or copy it before adding.";

const roomsPanel = document.getElementById("rooms-panel");
const roomsTableBody = document.getElementById("rooms-table-body");
const addRoomForm = document.getElementById("add-room-form");
const addRoomPubkey = document.getElementById("add-room-pubkey");
const addRoomName = document.getElementById("add-room-name");
const addRoomPassword = document.getElementById("add-room-password");
const addRoomButton = document.getElementById("add-room-button");
const addRoomStatus = document.getElementById("add-room-status");
const roomQrBlock = document.getElementById("room-qr-block");
const roomQrCanvas = document.getElementById("room-qr-canvas");
const roomQrUri = document.getElementById("room-qr-uri");

const notifPanel = document.getElementById("notif-panel");
const notifForm = document.getElementById("notif-form");
const notifVisual = document.getElementById("notif-visual");
const notifAudible = document.getElementById("notif-audible");
const notifSaveButton = document.getElementById("notif-save-button");
const notifStatus = document.getElementById("notif-status");
const notifCurrent = document.getElementById("notif-current");

const regionPanel = document.getElementById("region-panel");
const regionForm = document.getElementById("region-form");
const regionInput = document.getElementById("region-input");
const regionSaveButton = document.getElementById("region-save-button");
const regionClearButton = document.getElementById("region-clear-button");
const regionCurrent = document.getElementById("region-current");
const regionStatus = document.getElementById("region-status");

const commitPanel = document.getElementById("commit-panel");
const commitButton = document.getElementById("commit-button");
const commitStatus = document.getElementById("commit-status");

// ── M2 sensitive-data DOM refs ────────────────────────────────────────────

const pinPanel = document.getElementById("pin-panel");
const setPinForm = document.getElementById("set-pin-form");
const setPinInput = document.getElementById("set-pin-input");
const setPinStatus = document.getElementById("set-pin-status");

const lockPanel = document.getElementById("lock-panel");
const lockPinForm = document.getElementById("lock-pin-form");
const lockPinInput = document.getElementById("lock-pin-input");
const lockPinStatus = document.getElementById("lock-pin-status");
const lockConfigForm = document.getElementById("lock-config-form");
const lockEnableInput = document.getElementById("lock-enable-input");
const lockTimeoutInput = document.getElementById("lock-timeout-input");
const lockConfigSaveButton = document.getElementById("lock-config-save-button");
const lockConfigStatus = document.getElementById("lock-config-status");

const historyPanel = document.getElementById("history-panel");
const historyReadButton = document.getElementById("history-read-button");
const historyDownloadButton = document.getElementById("history-download-button");
const historyStatus = document.getElementById("history-status");

const clearHistoryPanel = document.getElementById("clear-history-panel");
const clearHistoryButton = document.getElementById("clear-history-button");
const clearHistoryConfirm = document.getElementById("clear-history-confirm");
const clearHistoryAck = document.getElementById("clear-history-ack");
const clearHistoryConfirmButton = document.getElementById("clear-history-confirm-button");
const clearHistoryCancelButton = document.getElementById("clear-history-cancel-button");
const clearHistoryStatus = document.getElementById("clear-history-status");

const configBackupPanel = document.getElementById("config-backup-panel");
const configExportReadButton = document.getElementById("config-export-read-button");
const configExportDownloadButton = document.getElementById("config-export-download-button");
const configExportCancelButton = document.getElementById("config-export-cancel-button");
const configExportSummary = document.getElementById("config-export-summary");
const configExportStatus = document.getElementById("config-export-status");
const configImportFile = document.getElementById("config-import-file");
const configImportSummary = document.getElementById("config-import-summary");
const configImportConfirm = document.getElementById("config-import-confirm");
const configImportAck = document.getElementById("config-import-ack");
const configImportButton = document.getElementById("config-import-button");
const configImportCancelButton = document.getElementById("config-import-cancel-button");
const configImportStatus = document.getElementById("config-import-status");

const writePanels = [
  contactsPanel,
  channelsPanel,
  roomsPanel,
  notifPanel,
  regionPanel,
  commitPanel,
  pinPanel,
  lockPanel,
  historyPanel,
  clearHistoryPanel,
  configBackupPanel,
];

// Transient hold for a just-read history transcript, awaiting an explicit
// user "Download transcript" click. Contains private message text, so it is
// kept only in this module variable (never logged, stored, or transmitted)
// and scrubbed on disconnect / re-read. See `handleReadHistory`.
let pendingTranscript = null;

// Transient holds for the backup/restore panel. `pendingBackupBytes` is a
// read-but-not-yet-downloaded `.mcbk` (UNENCRYPTED BEARER SECRET: channel
// secrets, room guest passwords, admin PIN, lock PIN); `pendingImportBytes` is
// a locally validated file awaiting confirmation. Both are kept only in these
// module variables, never in storage/URL/console, and are zero-filled on
// cancel/disconnect/success. Only non-secret summaries ever reach the DOM.
let pendingBackupBytes = null;
let pendingImportBytes = null;
let currentDevicePubkeyHex = null;

const session = new ProvisionerSession();

// Developer-only diagnostic mode. The ONLY trigger is the exact page URL
// fragment `#diagnostic_log` (isDiagnosticLogEnabled in diag-flag.js). It is
// read once at load, just below; a later `hashchange` is deliberately ignored,
// because enabling mid-session would have to build the panel and install the
// session sink after the fact, and disabling would have to tear down a live
// one. Reload to change the switch.
//
// With the flag off these stay null and the document contains no diagnostic
// DOM at all: diag-panel.js's mount function returns before creating a node.
let diagEnabled = false;
let diagLogEl = null;

/** Mount the panel and install the session sink, but only with the exact
 * fragment. Called once at load, before the Web Serial feature gate; with the
 * flag off `mountDiagnosticPanel` returns null without touching the document. */
function enableDiagnosticMode() {
  const ui = mountDiagnosticPanel(document, statusPanel, readDiagnosticLogHash());
  if (ui === null) {
    return;
  }
  diagEnabled = true;
  diagLogEl = ui.log;
  session.enableDiagnostics(appendDiagLog);
  diagNote(
    "DIAG",
    "enabled by #diagnostic_log — the protocol path, timing and retries are unchanged; every received byte is logged (treat this log as private)."
  );
  diagNote(
    "DIAG",
    "log-only mode: it observes the default connect path and offers no diagnostic actions."
  );
}

function setStatus(message) {
  connectStatus.textContent = message;
}

// ── Diagnostic log helpers (developer hash gate only) ─────────────────────

/** Append one line to the scrollable <pre>, keeping it pinned to the bottom
 * only when the user has not scrolled up to read earlier evidence. Text
 * nodes (never innerHTML): the log contains raw device bytes. */
function appendDiagLog(line) {
  if (diagLogEl === null) {
    return;
  }
  const nearBottom =
    diagLogEl.scrollHeight - diagLogEl.scrollTop - diagLogEl.clientHeight < 24;
  diagLogEl.appendChild(document.createTextNode(`${line}\n`));
  if (nearBottom) {
    diagLogEl.scrollTop = diagLogEl.scrollHeight;
  }
}

/** Log a free-form diagnostic step with a millisecond timestamp. */
function diagNote(event, detail) {
  appendDiagLog(formatEvent(Date.now(), event, detail));
}

/** A fatal transport failure the user must act on (unplug/replug, not retry). */
function isLinkFailure(err) {
  return err instanceof ReenumerationSuspectedError || err instanceof LinkStalledError;
}

// The diagnostic hash gate is independent of Web Serial support: with the
// exact fragment the panel is mounted even in a browser that cannot connect.
// The trigger has one meaning, and the no-DOM property is testable without a
// Web Serial-capable environment.
enableDiagnosticMode();

// ── Feature gate: Chrome/Edge + HTTPS guidance, mirroring flash.html's
//    unsupported-browser fallback for esp-web-tools ──────────────────────────

if (!ProvisionerSession.isSupported() || !ProvisionerSession.isSecureContext()) {
  unsupportedPanel.hidden = false;
  connectPanel.hidden = true;
} else {

  // A fatal transport failure (dead read/write, read stall, suspected
  // re-enumeration) closes the port and resets the UI from EVERY command's
  // failure path, not only the one that noticed — so a stale USB claim cannot
  // be left behind by a form submit that failed while the Connect handler was
  // already showing its own error.
  session.setFatalLinkErrorHandler(async (err) => {
    if (!session.isConnected) {
      return;
    }
    const message = err.message || String(err);
    // Show the cause immediately; the bounded teardown below can take a few
    // seconds on a wedged handle and the user should not be left staring at
    // "Reading status…".
    setStatus(message);
    if (diagEnabled) {
      appendDiagLog(formatError(Date.now(), "fatal link failure", err));
    }
    await handleDisconnect(message);
  });

  connectButton.addEventListener("click", handleConnect);
  // Wrapped in a closure (not passed directly) — addEventListener would
  // otherwise call `handleDisconnect(clickEvent)`, silently overriding its
  // `message = "Disconnected."` default parameter with the click Event
  // object (coerced to the string "[object PointerEvent]" by
  // `setStatus`/`textContent`) instead of leaving the default in place.
  disconnectButton.addEventListener("click", () => handleDisconnect());
  refreshButton.addEventListener("click", handleRefresh);
  cardUriCopyButton.addEventListener("click", handleCopyCardUri);

  setNameForm.addEventListener("submit", (event) => {
    event.preventDefault();
    handleSetName();
  });
  addContactForm.addEventListener("submit", (event) => {
    event.preventDefault();
    handleAddContact();
  });
  addChannelForm.addEventListener("submit", (event) => {
    event.preventDefault();
    handleAddChannel();
  });
  renameChannelForm.addEventListener("submit", (event) => {
    event.preventDefault();
    handleRenameChannel();
  });
  delChannelForm.addEventListener("submit", (event) => {
    event.preventDefault();
    handleDelChannel();
  });
  genChannel128Button.addEventListener("click", () => handleGenerateChannelSecret(16));
  genChannel256Button.addEventListener("click", () => handleGenerateChannelSecret(32));
  channelSecretRevealButton.addEventListener("click", handleToggleChannelSecretVisibility);
  channelSecretCopyButton.addEventListener("click", handleCopyChannelSecret);
  channelShareButton.addEventListener("click", handleShareChannel);
  // Any hand-edit (typing or paste) invalidates a prior reveal/copy: the
  // operator may be looking at a DIFFERENT value now than the one they last
  // saved. `.value =` assignments (handleGenerateChannelSecret, form.reset())
  // don't dispatch "input", so this fires only on genuine user edits.
  addChannelSecret.addEventListener("input", () => setChannelSecretConfirmed(false));
  // Second input listener, kept separate so the invariant above stays a
  // single pinned line (channel-secret-recoverability.test.mjs): a hand-edit
  // also retires the "new key" notice (the field no longer holds the key that
  // notice described) and any share artifact derived from it.
  addChannelSecret.addEventListener("input", () => {
    channelGeneratedNotice.hidden = true;
    clearChannelShare();
    updateChannelShareAvailability();
  });
  // The share URI embeds the Name field, so a name edit invalidates a
  // rendered share artifact too (sharing a stale name/QR would invite a
  // device onto a differently-named channel).
  addChannelName.addEventListener("input", () => {
    clearChannelShare();
    updateChannelShareAvailability();
  });
  addRoomForm.addEventListener("submit", (event) => {
    event.preventDefault();
    handleAddRoom();
  });
  notifForm.addEventListener("submit", (event) => {
    event.preventDefault();
    handleSetNotifDefaults();
  });
  regionForm.addEventListener("submit", (event) => {
    event.preventDefault();
    handleSetRegion();
  });
  regionClearButton.addEventListener("click", handleClearRegion);
  commitButton.addEventListener("click", handleCommit);

  setPinForm.addEventListener("submit", (event) => {
    event.preventDefault();
    handleSetPin();
  });

  lockPinForm.addEventListener("submit", (event) => {
    event.preventDefault();
    handleSetLockPin();
  });
  lockConfigForm.addEventListener("submit", (event) => {
    event.preventDefault();
    handleSetLockConfig();
  });

  historyReadButton.addEventListener("click", handleReadHistory);
  historyDownloadButton.addEventListener("click", handleDownloadTranscript);
  clearHistoryButton.addEventListener("click", handleClearHistoryArm);
  clearHistoryCancelButton.addEventListener("click", resetClearHistoryConfirm);
  clearHistoryAck.addEventListener("change", () => {
    // Second gate: the final erase button only enables once the user ticks
    // the acknowledgement (the arm-reveal above was the first gate; the
    // native confirm() in handleClearHistory is the last).
    clearHistoryConfirmButton.disabled = !clearHistoryAck.checked;
  });
  clearHistoryConfirmButton.addEventListener("click", handleClearHistory);

  configExportReadButton.addEventListener("click", handleReadConfigBackup);
  configExportDownloadButton.addEventListener("click", handleDownloadConfigBackup);
  configExportCancelButton.addEventListener("click", handleCancelConfigExport);
  configImportFile.addEventListener("change", () => {
    handleConfigImportFileSelected();
  });
  configImportAck.addEventListener("change", () => {
    configImportButton.disabled = !configImportAck.checked || pendingImportBytes === null;
  });
  configImportButton.addEventListener("click", handleImportConfigBackup);
  configImportCancelButton.addEventListener("click", handleCancelConfigImport);

  // If the OS reports the connected device physically unplugged, tear down
  // the session instead of leaving the UI showing stale "connected" state.
  navigator.serial.addEventListener("disconnect", (event) => {
    if (session.isConnected && event.target === session.port) {
      handleDisconnect("Device disconnected.");
    }
  });

  // Best-effort port release on navigation away — not strictly required
  // (this M1 skeleton holds no secrets to scrub, see header), but leaves the
  // OS-level serial port cleanly closed rather than orphaned.
  window.addEventListener("pagehide", () => {
    if (session.isConnected) {
      session.disconnect();
    }
  });
}

// ── Connect / disconnect / refresh ───────────────────────────────────────────

async function handleConnect() {
  connectButton.disabled = true;
  setStatus("Requesting device…");
  try {
    await session.connect();
  } catch (err) {
    connectButton.disabled = false;
    if (err && err.name === "NotFoundError") {
      // User dismissed the browser's device picker — a silent cancel, not an
      // error worth alarming anyone over.
      setStatus("");
      return;
    }
    console.error("MeshCadet provisioner: connect failed", err);
    setStatus(`Couldn't open the device: ${err.message || err}`);
    return;
  }
  connectButton.hidden = true;
  disconnectButton.hidden = false;
  refreshButton.hidden = false;
  for (const panel of writePanels) {
    panel.hidden = false;
  }
  // The chip resets when `port.open()` asserts DTR/RTS, so wait for firmware's
  // own readiness marker before the first frame. Firmware that predates the
  // marker gets a bounded (<= 4 s) fallback and the first frame is sent
  // anyway; both outcomes are DIAG lines from the session. The default path
  // is therefore still connect -> wait-for-ready -> status/identity -> render.
  setStatus("Waiting for the device to finish booting…");
  try {
    await session.waitForHostRxArmed();
  } catch (err) {
    // A fatal link error has already reached the page's fatal handler, which
    // closes the port and writes the actionable message; do not bury it under
    // a generic connect error (the teardown may still be in flight, so check
    // the latch as well as isConnected).
    if (isLinkFailure(err) || session.hasFatalLinkError || !session.isConnected) {
      return;
    }
    console.error("MeshCadet provisioner: waiting for device readiness failed", err);
    await handleDisconnect(`Couldn't finish opening the device: ${err.message || err}`);
    return;
  }
  await queryAndRender();
}

async function handleDisconnect(message = "Disconnected.") {
  await session.disconnect();
  connectButton.hidden = false;
  connectButton.disabled = false;
  disconnectButton.hidden = true;
  refreshButton.hidden = true;
  statusPanel.hidden = true;
  qrPanel.hidden = true;
  for (const panel of writePanels) {
    panel.hidden = true;
  }
  clearFormStatuses();
  setStatus(message);
}

/**
 * Disable `button` for the duration of `fn()`, always re-enabling it
 * afterward (success or failure). `session.js` already serializes
 * concurrent command calls (`ProvisionerSession#exclusive`) so a double
 * click can't desync the wire protocol, but leaving a submit button live
 * mid-request invites confusing duplicate submissions and overlapping
 * status messages — this is the UX half of that guard, applied the same
 * way `commitButton`/`refreshButton` already disable themselves.
 */
async function withButtonDisabled(button, fn) {
  button.disabled = true;
  try {
    return await fn();
  } finally {
    button.disabled = false;
  }
}

function clearFormStatuses() {
  setNameStatus.textContent = "";
  addContactStatus.textContent = "";
  addChannelStatus.textContent = "";
  renameChannelStatus.textContent = "";
  delChannelStatus.textContent = "";
  addRoomStatus.textContent = "";
  notifStatus.textContent = "";
  // Drop the last read-out and re-empty the boxes: after a disconnect nothing
  // on this page knows the device's stored defaults any more, and a leftover
  // checked box would present a stale device state as fact.
  notifVisual.checked = false;
  notifAudible.checked = false;
  notifCurrent.textContent = "—";
  regionStatus.textContent = "";
  regionInput.value = "";
  regionCurrent.textContent = "—";
  fields.board.textContent = "—";
  commitStatus.textContent = "";
  setPinStatus.textContent = "";
  lockPinStatus.textContent = "";
  lockConfigStatus.textContent = "";
  historyStatus.textContent = "";
  clearHistoryStatus.textContent = "";
  configExportStatus.textContent = "";
  configExportSummary.textContent = "—";
  configImportStatus.textContent = "";
  configImportSummary.textContent = "—";
  configImportFile.value = "";
  resetConfigImportConfirm();
  scrubPendingExportBackup();
  scrubPendingImportBackup();
  currentDevicePubkeyHex = null;
  cardUriStatus.textContent = "";
  cardUriEl.textContent = "—";
  // Scrub sensitive UI state on teardown: drop any typed PIN/guest
  // password/channel secret, forget any read-but-not-downloaded transcript,
  // and re-arm the clear-history gate. The guest password (ADR-0002 §4/
  // ADR-0001 §4) and channel secrets get the exact same "gone from this
  // page's memory the instant we disconnect" treatment as the admin PIN —
  // see this mission's scope note on guest-password/channel-secret hygiene.
  setPinInput.value = "";
  lockPinInput.value = "";
  addRoomPassword.value = "";
  addChannelSecret.value = "";
  renameChannelSecret.value = "";
  renameChannelName.value = "";
  delChannelSecret.value = "";
  resetChannelSecretUi();
  roomQrBlock.hidden = true;
  roomQrUri.textContent = "";
  pendingTranscript = null;
  historyDownloadButton.hidden = true;
  resetClearHistoryConfirm();
}

async function handleRefresh() {
  await queryAndRender();
}

/**
 * Read and render everything the page shows: seven read commands
 * (QUERY_STATUS, QUERY_REGION, QUERY_DEVICE_INFO, QUERY_ADVERT,
 * QUERY_CONTACTS, QUERY_CHANNELS, QUERY_ROOMS), strictly one after another.
 *
 * They deliberately stay seven round trips, not fewer: the provisioning
 * protocol has no combined "query everything" frame (see `codec.js`'s 0x01-0x08
 * query codes), and folding them would mean a firmware/protocol change, not a
 * page change. What matters for a busy device is that these awaits are
 * SEQUENTIAL — no `Promise.all` fan-out — and `ProvisionerSession` gates each
 * command on the previous one being fully settled (no outstanding duplicate
 * replies, plus a quiet window on the wire; see `session.js`'s
 * `#settleAfterCommand` SETTLE RULE). The page therefore cannot put more than
 * one request in front of the device at a time, which is what built the
 * observed 22 s backlog behind EXPORT_HISTORY. The same gate applies to every
 * other command this page issues, so a refresh or a click mid-sequence queues
 * behind it rather than beside it.
 */
async function queryAndRender() {
  refreshButton.disabled = true;
  if (!session.isConnected) {
    refreshButton.disabled = false;
    await handleDisconnect(
      "The serial port closed before status could be read. Unplug the device, wait a few seconds, replug it, then reconnect."
    );
    return;
  }
  setStatus("Reading status…");
  try {
    const { status, identity } = await session.queryStatus();
    renderStatus(status, identity);
    await renderRegion();
    await renderBoard();
    await renderNotifDefaults();
    await renderQr(identity);
    await renderCardUri();
    await refreshLists();
    setStatus(`Last read at ${new Date().toLocaleTimeString()}.`);
  } catch (err) {
    console.error("MeshCadet provisioner: query_status failed", err);
    if (isLinkFailure(err)) {
      // The session's fatal-link handler is already closing the port and
      // putting the actionable unplug/replug message in the status line —
      // do not bury it under a generic "couldn't read status".
      return;
    }
    setStatus(`Couldn't read device status: ${err.message || err}`);
  } finally {
    refreshButton.disabled = false;
  }
}

/** Re-read the contact/channel staging lists and re-render both tables. */
async function refreshLists() {
  try {
    const contacts = await session.listContacts();
    renderContacts(contacts);
  } catch (err) {
    console.error("MeshCadet provisioner: list_contacts failed", err);
    setTableMessage(contactsTableBody, 5, `Couldn't read contacts: ${err.message || err}`);
  }
  try {
    const channels = await session.listChannels();
    renderChannels(channels);
  } catch (err) {
    console.error("MeshCadet provisioner: list_channels failed", err);
    setTableMessage(channelsTableBody, 5, `Couldn't read channels: ${err.message || err}`);
  }
  try {
    const rooms = await session.listRooms();
    renderRooms(rooms);
  } catch (err) {
    console.error("MeshCadet provisioner: list_rooms failed", err);
    setTableMessage(roomsTableBody, 6, `Couldn't read rooms: ${err.message || err}`);
  }
}

/**
 * Replace `tbody`'s contents with a single full-width message row.
 * Built via `textContent` (not `innerHTML`) so a device-supplied string
 * embedded in `message` (e.g. a `DeviceError`'s error text) can never be
 * interpreted as markup.
 */
function setTableMessage(tbody, colspan, message) {
  tbody.replaceChildren();
  const tr = document.createElement("tr");
  const td = document.createElement("td");
  td.colSpan = colspan;
  td.className = "muted";
  td.textContent = message;
  tr.appendChild(td);
  tbody.appendChild(tr);
}

// ── Status/identity rendering ─────────────────────────────────────────────
//
// Field selection + formatting mirrors the host CLI's `status` command
// (host/src/main.rs's format_gps_fix/format_gps_coords/format_gps_clock/
// format_battery) — consumer-facing copy only. Deliberately OMITS
// format_battery_raw_mv/format_battery_held_raw_mv: those are diagnostic-only
// internal vernacular (see their doc comments in host/src/main.rs), not for a
// public page.

function renderStatus(status, identity) {
  statusPanel.hidden = false;
  fields.provisioned.textContent = status.provisioned ? "yes" : "no";
  fields.name.textContent = identity.device_name || "(unnamed)";
  const pubkeyHex = bytesToHex(identity.pubkey);
  currentDevicePubkeyHex = pubkeyHex;
  fields.pubkey.textContent = pubkeyHex;
  fields.contacts.textContent = String(status.contact_count);
  fields.channels.textContent = String(status.channel_count);
  fields.region.textContent = "—"; // filled by renderRegion() from its own query
  fields.board.textContent = "—"; // filled by renderBoard() from its own query
  fields.battery.textContent = status.battery_charging
    ? `${status.battery_percent}% (charging)`
    : `${status.battery_percent}%`;
  fields.gpsFix.textContent = status.gps_has_fix ? "yes" : "no";
  fields.gpsCoords.textContent = status.gps_has_fix
    ? `${(status.gps_lat_e7 / 10_000_000).toFixed(6)}, ${(status.gps_lon_e7 / 10_000_000).toFixed(6)} (age ${status.gps_fix_age_secs}s)`
    : "—";
  fields.gpsClock.textContent = status.gps_clock_synced
    ? `synced (age ${status.gps_clock_sync_age_secs}s)`
    : "not synced";
}

// ── MeshCore contact QR ──────────────────────────────────────────────────
//
// URI construction itself (`buildContactUri`/`urlEncode`, a byte-for-byte
// hand port of host/src/main.rs's contact-URI construction and `url_encode`)
// lives in ./provisioner/contact-uri.js — a DOM-free module so it's testable
// under plain `node` (contact-uri.test.mjs) without dragging in this file's
// `document`/`navigator` top-level side effects.

async function renderQr(identity) {
  const uri = buildContactUri(identity);
  qrPanel.hidden = false;
  qrUri.textContent = uri;
  try {
    await QRCode.toCanvas(qrCanvas, uri, {
      width: 220,
      margin: 2,
      color: { dark: "#0d1117", light: "#ffffff" },
    });
    qrCanvas.hidden = false;
  } catch (err) {
    console.error("MeshCadet provisioner: QR render failed", err);
    qrCanvas.hidden = true;
  }
}

// ── Format B: device-signed self-advert card URI ─────────────────────────
//
// Fetched fresh from the device every read (`session.queryAdvert()` — sends
// the browser's real wall-clock unix time; see session.js's doc comment).
// The browser cannot synthesize this string itself: the signature needs the
// device's Ed25519 private key, which never leaves it (campaign guard). A
// fetch failure is treated as NON-FATAL, mirroring the host CLI's `identity`
// command: Format A above has already rendered successfully by the time
// this runs, so this page degrades to "Format A only" rather than losing
// output it already had (e.g. older firmware predating FRAME_QUERY_ADVERT,
// or a transient serial error).
//
// The full URI is placed in a plain text node (`cardUriEl.textContent`),
// never truncated or clipped by CSS (`.qr-uri`'s `word-break: break-all`
// only controls where it visually wraps) — the 217-279 char string is
// always fully present and selectable, and the Copy button below reads it
// back out of the DOM verbatim so a single click reliably grabs the whole
// thing regardless of how it's wrapped on screen.
async function renderCardUri() {
  cardUriCopyButton.disabled = true;
  try {
    const card = await session.queryAdvert();
    cardUriEl.textContent = cardToUri(card);
    cardUriStatus.textContent = "";
    cardUriCopyButton.disabled = false;
  } catch (err) {
    console.error("MeshCadet provisioner: query_advert failed", err);
    cardUriEl.textContent = "—";
    cardUriStatus.textContent = `Couldn't fetch the device's card (${err.message || err}). Format A above is still valid.`;
  }
}

async function handleCopyCardUri() {
  const text = cardUriEl.textContent;
  if (!text || text === "—") {
    return;
  }
  try {
    await navigator.clipboard.writeText(text);
    cardUriStatus.textContent = "Copied to clipboard.";
  } catch (err) {
    console.error("MeshCadet provisioner: clipboard write failed", err);
    cardUriStatus.textContent = "Couldn't copy automatically — select the text above and copy it manually.";
  }
}

// ── Set device name (identity --set-name) ────────────────────────────────

async function handleSetName() {
  const validated = validateDeviceName(setNameInput.value);
  if (!validated.ok) {
    setNameStatus.textContent = validated.error;
    return;
  }
  await withButtonDisabled(setNameButton, async () => {
    setNameStatus.textContent = "Setting name…";
    try {
      await session.setDeviceName(validated.name);
      setNameStatus.textContent = validated.name ? `Device name set: "${validated.name}"` : "Device name cleared.";
      await queryAndRender(); // re-read identity/QR so the new name shows immediately
    } catch (err) {
      reportWriteError(setNameStatus, "set device name", err);
    }
  });
}

// ── Contacts (list-contacts / add-contact / del-contact) ─────────────────
//
// Field selection mirrors the host CLI's `list-contacts`/`add-contact`
// output (host/src/main.rs) — idx, pubkey, telemetry flag, name. Rows are
// built with `createElement`/`textContent` (never `innerHTML`) since
// `display_name` is a device-supplied UTF-8 string this page must not treat
// as markup.

function renderContacts(contacts) {
  contactsTableBody.replaceChildren();
  if (contacts.length === 0) {
    setTableMessage(contactsTableBody, 5, "No contacts configured.");
    return;
  }
  for (const c of contacts) {
    const tr = document.createElement("tr");
    tr.appendChild(textCell(String(c.index)));
    tr.appendChild(textCell(bytesToHex(c.pubkey), "mono"));

    const telemetryTd = document.createElement("td");
    const telemetryCheckbox = document.createElement("input");
    telemetryCheckbox.type = "checkbox";
    telemetryCheckbox.checked = Boolean(c.telemetry_enable);
    const labelName = c.display_name || bytesToHex(c.pubkey).slice(0, 8);
    telemetryCheckbox.setAttribute("aria-label", `Allow telemetry for ${labelName}`);
    telemetryCheckbox.title = "Allow this contact to pull telemetry (GPS location)";
    telemetryCheckbox.addEventListener("change", () =>
      handleContactTelemetryToggle(c, telemetryCheckbox)
    );
    telemetryTd.appendChild(telemetryCheckbox);
    tr.appendChild(telemetryTd);

    const nameTd = document.createElement("td");
    const nameInput = document.createElement("input");
    nameInput.type = "text";
    nameInput.className = "text-input";
    nameInput.maxLength = 32;
    nameInput.placeholder = "(unnamed)";
    nameInput.value = c.display_name || "";
    nameInput.setAttribute("aria-label", `Display name for ${labelName}`);
    nameInput.addEventListener("keydown", (event) => {
      if (event.key === "Enter") {
        event.preventDefault();
        handleRenameContact(c.pubkey, nameInput, renameButton);
      }
    });
    nameTd.appendChild(nameInput);
    tr.appendChild(nameTd);

    const actionsTd = document.createElement("td");
    const renameButton = document.createElement("button");
    renameButton.type = "button";
    renameButton.className = "btn btn-ghost";
    renameButton.textContent = "Rename";
    renameButton.addEventListener("click", () =>
      handleRenameContact(c.pubkey, nameInput, renameButton)
    );
    actionsTd.appendChild(renameButton);
    const removeButton = document.createElement("button");
    removeButton.type = "button";
    removeButton.className = "btn btn-ghost";
    removeButton.textContent = "Remove";
    removeButton.addEventListener("click", () => handleDelContact(c.pubkey, removeButton));
    actionsTd.appendChild(removeButton);
    tr.appendChild(actionsTd);
    contactsTableBody.appendChild(tr);
  }
}

function textCell(text, className) {
  const td = document.createElement("td");
  if (className) {
    td.className = className;
  }
  td.textContent = text;
  return td;
}

async function handleAddContact() {
  const pubkeyResult = validatePubkeyHex(addContactPubkey.value);
  if (!pubkeyResult.ok) {
    addContactStatus.textContent = pubkeyResult.error;
    return;
  }
  // Same over-long-name defect as the channel form (ADR-0019 §D9 X-1):
  // refuse rather than let encodeAddContact silently truncate to 32 bytes.
  const nameResult = validateContactName(addContactName.value);
  if (!nameResult.ok) {
    addContactStatus.textContent = nameResult.error;
    return;
  }
  await withButtonDisabled(addContactButton, async () => {
    addContactStatus.textContent = "Adding contact…";
    try {
      await session.addContact(pubkeyResult.bytes, addContactTelemetry.checked, nameResult.name);
      addContactStatus.textContent =
        "Contact added. Note: reboot the device to apply this new contact to the live mesh (the allowlist is loaded at boot); use the row controls above to edit existing contacts in place.";
      addContactForm.reset();
      await refreshLists();
    } catch (err) {
      reportWriteError(addContactStatus, "add contact", err);
    }
  });
}

async function handleDelContact(pubkey, removeButton) {
  await withButtonDisabled(removeButton, async () => {
    try {
      await session.delContact(pubkey);
      addContactStatus.textContent = `Contact removed: ${bytesToHex(pubkey).slice(0, 8)}…`;
      await refreshLists();
    } catch (err) {
      reportWriteError(addContactStatus, "remove contact", err);
    }
  });
}

async function handleContactTelemetryToggle(contact, checkbox) {
  const desired = checkbox.checked;
  checkbox.disabled = true;
  try {
    await session.updateContact(contact.pubkey, desired, null);
    const label = contact.display_name || bytesToHex(contact.pubkey).slice(0, 8);
    addContactStatus.textContent = `Telemetry ${desired ? "enabled" : "disabled"} for ${label}.`;
    await refreshLists();
  } catch (err) {
    checkbox.checked = !desired; // revert the optimistic toggle on failure
    reportWriteError(addContactStatus, "update contact telemetry", err);
  } finally {
    checkbox.disabled = false;
  }
}

async function handleRenameContact(pubkey, nameInput, renameButton) {
  const nameResult = validateContactName(nameInput.value);
  if (!nameResult.ok) {
    addContactStatus.textContent = nameResult.error;
    return;
  }
  await withButtonDisabled(renameButton, async () => {
    try {
      await session.updateContact(pubkey, null, nameResult.name);
      addContactStatus.textContent = nameResult.name
        ? `Contact renamed: "${nameResult.name}".`
        : `Contact name cleared for ${bytesToHex(pubkey).slice(0, 8)}…`;
      await refreshLists();
    } catch (err) {
      reportWriteError(addContactStatus, "rename contact", err);
    }
  });
}

// ── Channels (list-channels / add-channel / del-channel) ─────────────────
//
// Channel removal needs the exact secret (not the 1-byte hash the list
// shows) so there is no per-row "Remove" button here — see del-channel-form
// in provisioner.html.

function renderChannels(channels) {
  channelsTableBody.replaceChildren();
  if (channels.length === 0) {
    setTableMessage(
      channelsTableBody,
      5,
      "No channels configured. Add the same secret on every device that should share a channel — the first channel added becomes the default."
    );
    return;
  }
  for (const ch of channels) {
    const tr = document.createElement("tr");
    tr.appendChild(textCell(String(ch.index)));
    tr.appendChild(textCell(`0x${ch.channel_hash.toString(16).toUpperCase().padStart(2, "0")}`, "mono"));
    tr.appendChild(textCell(String(ch.key_len * 8)));
    tr.appendChild(textCell(ch.primary ? "yes" : "no"));
    tr.appendChild(textCell(ch.name || "(unnamed)"));
    channelsTableBody.appendChild(tr);
  }
}

/**
 * Fill `add-channel-secret` with a fresh, locally generated secret.
 * `bytesLen` is 16 (128-bit) or 32 (256-bit). Uses `crypto.getRandomValues`
 * (never `Math.random`) — the generated secret is placed only into this
 * page's own form field and, on submit, sent directly to the device over
 * the already-open serial connection; it is never logged, placed in the
 * URL, or written to `localStorage`/`sessionStorage`.
 */
function handleGenerateChannelSecret(bytesLen) {
  // ADR-0019 §D9a: generating is a per-device divergence trap — this key
  // exists on THIS device only. Overwriting a non-empty field (a key the
  // operator may have just pasted from another device) must be an explicit
  // choice, never a silent one, because the two devices would then hold two
  // different keys, two different on-air hashes, and see total silence.
  if (addChannelSecret.value !== "") {
    const replace = window.confirm(
      "Replace the secret currently in the field? A new key will not match any other device's channel unless you give them this one."
    );
    if (!replace) {
      addChannelStatus.textContent = "Kept the secret already in the field.";
      return;
    }
  }
  const raw = new Uint8Array(bytesLen);
  crypto.getRandomValues(raw);
  addChannelSecret.value = bytesToHex(raw);
  addChannelStatus.textContent = "";
  channelGeneratedNotice.textContent = CHANNEL_GENERATED_NOTICE;
  channelGeneratedNotice.hidden = false;
  // A generated key is always a candidate for sharing, and it clears any
  // stale artifact from the previous value/name.
  clearChannelShare();
  // The new value is only "seen" if the field is already revealed
  // (type=text) — otherwise it's sitting behind the password mask and the
  // operator hasn't actually looked at it yet.
  setChannelSecretConfirmed(addChannelSecret.type === "text");
  updateChannelShareAvailability();
}

/**
 * Records whether the operator has actually seen (Show toggle) or copied
 * the current `add-channel-secret` value. When true, hides/resets the
 * "haven't saved this" acknowledgement gate — see `handleAddChannel`.
 */
function setChannelSecretConfirmed(confirmed) {
  channelSecretConfirmed = confirmed;
  if (confirmed) {
    channelSecretAck.hidden = true;
    channelSecretAckCheckbox.checked = false;
  }
  updateChannelShareAvailability();
}

/** Reset the reveal toggle, confirmation flag, and acknowledgement gate — shared by handleAddChannel's exit paths and clearFormStatuses (disconnect). */
function resetChannelSecretUi() {
  setChannelSecretConfirmed(false);
  addChannelSecret.type = "password";
  channelSecretRevealButton.textContent = "Show";
  channelSecretRevealButton.setAttribute("aria-pressed", "false");
  channelGeneratedNotice.hidden = true;
  clearChannelShare();
  updateChannelShareAvailability();
}

/** Toggle `add-channel-secret` between masked (password) and cleartext (text) display. Revealing it counts as the operator having seen it (see `setChannelSecretConfirmed`); hiding it again does not un-confirm — they already looked. */
function handleToggleChannelSecretVisibility() {
  const revealing = addChannelSecret.type === "password";
  addChannelSecret.type = revealing ? "text" : "password";
  channelSecretRevealButton.textContent = revealing ? "Hide" : "Show";
  channelSecretRevealButton.setAttribute("aria-pressed", String(revealing));
  if (revealing) {
    setChannelSecretConfirmed(true);
  }
}

/** Copy `add-channel-secret`'s current value to the clipboard — same pattern (and graceful fallback) as `handleCopyCardUri` above. A successful copy counts as the operator having saved it. */
async function handleCopyChannelSecret() {
  const text = addChannelSecret.value;
  if (!text) {
    return;
  }
  try {
    await navigator.clipboard.writeText(text);
    addChannelStatus.textContent = "Secret copied to clipboard.";
    setChannelSecretConfirmed(true);
  } catch (err) {
    console.error("MeshCadet provisioner: clipboard write failed", err);
    addChannelStatus.textContent = "Couldn't copy automatically — click Show and copy the secret manually.";
  }
}

/**
 * Whether the share affordance should be offered right now: a valid channel
 * secret AND an operator who has actually seen/saved it (`channelSecretConfirmed`
 * — ADR-0019 §D9b's "enabled only once `validateChannelSecretHex` passes and
 * `channelSecretConfirmed` is true"). Sharing a secret nobody has looked at
 * would just be a second way to lose it.
 */
function updateChannelShareAvailability() {
  const secretOk = validateChannelSecretHex(addChannelSecret.value).ok;
  channelShareButton.disabled = !(secretOk && channelSecretConfirmed);
}

/**
 * Drop a rendered share artifact and every trace of the secret it contained.
 * The QR/URI are a copy of the channel key, so they must not outlive the
 * field value or name they were built from (see the `addChannelSecret`/
 * `addChannelName` input listeners and `resetChannelSecretUi`).
 */
function clearChannelShare() {
  channelShareBlock.hidden = true;
  channelShareUri.textContent = "";
  channelShareCanvas.hidden = true;
  // Hiding the canvas does not erase its backing store, and this one held a
  // scannable copy of the key — clear the pixels too.
  const ctx = channelShareCanvas.getContext("2d");
  if (ctx) {
    ctx.clearRect(0, 0, channelShareCanvas.width, channelShareCanvas.height);
  }
  channelShareStatus.textContent = "";
}

/**
 * Render the "Share this channel" URI/QR from the CURRENT form values
 * (ADR-0019 §D9b). The secret can only come from what the operator already
 * holds — the device never reads a secret back — so this attaches to the
 * write form, exactly like `add-room` printing its URI, not to a
 * `list-channels` row. The URI is `meshcadet://channel/add?...` and carries
 * the secret by design; the warning beside the QR says so.
 *
 * The secret is read from the field, encoded into the URI and drawn into the
 * canvas — never logged, never placed in the page URL/history, never written
 * to browser storage (same discipline as `handleAddChannel`).
 */
async function handleShareChannel() {
  const secretResult = validateChannelSecretHex(addChannelSecret.value);
  if (!secretResult.ok) {
    addChannelStatus.textContent = secretResult.error;
    return;
  }
  if (!channelSecretConfirmed) {
    addChannelStatus.textContent =
      "Show or copy the secret before sharing it — you haven't actually seen the value yet.";
    return;
  }
  const nameResult = validateChannelName(addChannelName.value);
  if (!nameResult.ok) {
    addChannelStatus.textContent = nameResult.error;
    return;
  }
  // Only the significant bytes: a 128-bit secret is zero-padded to 32 bytes
  // in the field, and the URI's 32-hex form is what both parsers accept.
  const secretHex = bytesToHex(secretResult.bytes.subarray(0, secretResult.keyLen));
  const uri = buildChannelUri(nameResult.name, secretHex);
  channelShareBlock.hidden = false;
  channelShareUri.textContent = uri;
  try {
    await QRCode.toCanvas(channelShareCanvas, uri, {
      width: 220,
      margin: 2,
      color: { dark: "#0d1117", light: "#ffffff" },
    });
    channelShareCanvas.hidden = false;
    channelShareStatus.textContent =
      "Share this with the device that should join — it adds the same channel with the same key.";
  } catch (err) {
    console.error("MeshCadet provisioner: channel share QR render failed", err);
    channelShareCanvas.hidden = true;
    channelShareStatus.textContent = "Couldn't render the QR code — the URI above is still valid.";
  }
}

async function handleAddChannel() {
  const secretResult = validateChannelSecretHex(addChannelSecret.value);
  if (!secretResult.ok) {
    addChannelStatus.textContent = secretResult.error;
    return;
  }
  // Refuse an over-long name rather than let encodeAddChannel/the wire
  // encoder silently truncate it to 32 bytes (ADR-0019 §D9 X-1).
  const nameResult = validateChannelName(addChannelName.value);
  if (!nameResult.ok) {
    addChannelStatus.textContent = nameResult.error;
    return;
  }
  // Require an explicit acknowledgement before submitting a secret the
  // operator never actually looked at or copied — see `channelSecretConfirmed`'s
  // doc comment for why this matters (an unremovable channel otherwise).
  if (!channelSecretConfirmed) {
    channelSecretAck.hidden = false;
    if (!channelSecretAckCheckbox.checked) {
      addChannelStatus.textContent =
        "This secret hasn't been shown or copied yet — click Show or Copy secret to save it, or check the box below to add anyway.";
      channelSecretAckCheckbox.focus();
      return;
    }
  }
  await withButtonDisabled(addChannelButton, async () => {
    addChannelStatus.textContent = "Adding channel…";
    try {
      await session.addChannel(secretResult.bytes, secretResult.keyLen, addChannelPrimary.checked, nameResult.name);
      addChannelStatus.textContent = "Channel added. Reboot the device to put it on air.";
      addChannelForm.reset();
      resetChannelSecretUi();
      await refreshLists();
    } catch (err) {
      // Clear here too: a failed submit is not a reason to leave a secret
      // sitting in the DOM any longer than the successful path (form.reset())
      // would.
      addChannelSecret.value = "";
      resetChannelSecretUi();
      reportWriteError(addChannelStatus, "add channel", err);
    }
  });
}

async function handleRenameChannel() {
  const secretResult = validateChannelSecretHex(renameChannelSecret.value);
  if (!secretResult.ok) {
    renameChannelStatus.textContent = secretResult.error;
    return;
  }
  const nameResult = validateChannelName(renameChannelName.value);
  if (!nameResult.ok) {
    renameChannelStatus.textContent = nameResult.error;
    return;
  }
  await withButtonDisabled(renameChannelButton, async () => {
    renameChannelStatus.textContent = "Renaming channel…";
    try {
      await session.updateChannel(secretResult.bytes, nameResult.name);
      renameChannelStatus.textContent = nameResult.name
        ? `Channel renamed: "${nameResult.name}".`
        : "Channel name cleared.";
      renameChannelForm.reset();
      await refreshLists();
    } catch (err) {
      // Clear the secret on failure too: a failed submit is not a reason to
      // leave it sitting in the DOM any longer than the success path would.
      renameChannelSecret.value = "";
      reportWriteError(renameChannelStatus, "rename channel", err);
    }
  });
}

async function handleDelChannel() {
  const secretResult = validateChannelSecretHex(delChannelSecret.value);
  if (!secretResult.ok) {
    delChannelStatus.textContent = secretResult.error;
    return;
  }
  await withButtonDisabled(delChannelButton, async () => {
    delChannelStatus.textContent = "Removing channel…";
    try {
      await session.delChannel(secretResult.bytes);
      delChannelStatus.textContent = "Channel removed.";
      delChannelForm.reset();
      await refreshLists();
    } catch (err) {
      // Clear here too: a failed submit is not a reason to leave a secret
      // sitting in the DOM any longer than the successful path (form.reset())
      // would.
      delChannelSecret.value = "";
      reportWriteError(delChannelStatus, "remove channel", err);
    }
  });
}

// ── Rooms (list-rooms / add-room / del-room) ──────────────────────────────
//
// Field selection mirrors the host CLI's `list-rooms`/`add-room` output
// (host/src/main.rs) — idx, pubkey, sync_since, permissions, name. Rows are
// built with `createElement`/`textContent` (never `innerHTML`), same
// discipline as `renderContacts`/`renderChannels`.
//
// GUEST-PASSWORD HYGIENE (this mission's binding requirement — ADR-0002 §4 /
// ADR-0001 §4): the password crosses the USB link in the clear BY DESIGN
// (the cable is the authentication), but in this browser it must never be
// persisted or leaked. Concretely, end to end through this file:
//   - `add-room-password` (provisioner.html) is `type="password"` with
//     `autocomplete="off"` on both the input and its enclosing form, so the
//     browser never offers to save/autofill it.
//   - `handleAddRoom` below reads it into a single local `password` const,
//     passes it straight to `session.addRoom` (which itself scrubs its own
//     transient payload buffer — see session.js's doc comment on
//     `addRoom`), and clears the input field the instant the call resolves.
//   - It is never interpolated into `addRoomStatus.textContent`, never
//     `console.log`/`console.error`-ed (errors are reported the same
//     `reportWriteError` way every other write command's are — the device
//     error text, never the password), never assigned to `location`/a URL,
//     and never written to `localStorage`/`sessionStorage` (this page uses
//     neither, anywhere, for anything — see site/README.md's client-side
//     security model).
//   - `clearFormStatuses()` (called on disconnect) clears the field again,
//     so a typed-but-not-yet-submitted password doesn't linger past
//     teardown either.
// See guest-password-hygiene.test.mjs for the executable checks backing
// this comment (a static-source assertion this file and provisioner.html
// uphold the above, since this file's top-level `document.getElementById`
// calls mean it can't be loaded standalone under plain `node` — see that
// test's own header).

function renderRooms(rooms) {
  roomsTableBody.replaceChildren();
  if (rooms.length === 0) {
    setTableMessage(roomsTableBody, 6, "No rooms configured.");
    return;
  }
  for (const r of rooms) {
    const tr = document.createElement("tr");
    tr.appendChild(textCell(String(r.index)));
    tr.appendChild(textCell(bytesToHex(r.pubkey), "mono"));
    tr.appendChild(textCell(String(r.sync_since)));
    tr.appendChild(textCell(`0x${r.permissions.toString(16).toUpperCase().padStart(2, "0")}`, "mono"));
    const nameTd = document.createElement("td");
    const nameInput = document.createElement("input");
    nameInput.type = "text";
    nameInput.className = "text-input";
    nameInput.maxLength = 32;
    nameInput.placeholder = "(unnamed)";
    nameInput.value = r.name || "";
    nameInput.setAttribute("aria-label", `Display name for room ${bytesToHex(r.pubkey).slice(0, 8)}`);
    nameTd.appendChild(nameInput);
    tr.appendChild(nameTd);
    const actionsTd = document.createElement("td");
    const renameButton = document.createElement("button");
    renameButton.type = "button";
    renameButton.className = "btn btn-ghost";
    renameButton.textContent = "Rename";
    renameButton.addEventListener("click", () =>
      handleRenameRoom(r.pubkey, nameInput, renameButton)
    );
    actionsTd.appendChild(renameButton);
    const qrButton = document.createElement("button");
    qrButton.type = "button";
    qrButton.className = "btn btn-ghost";
    qrButton.textContent = "QR";
    qrButton.addEventListener("click", () => renderRoomQr(r.name, r.pubkey));
    actionsTd.appendChild(qrButton);
    const removeButton = document.createElement("button");
    removeButton.type = "button";
    removeButton.className = "btn btn-ghost";
    removeButton.textContent = "Remove";
    removeButton.addEventListener("click", () => handleDelRoom(r.pubkey, removeButton));
    actionsTd.appendChild(removeButton);
    tr.appendChild(actionsTd);
    roomsTableBody.appendChild(tr);
  }
}

/**
 * Render a room's `meshcore://contact/add?...&type=3` URI/QR (Format A,
 * `type=3` — see `contact-uri.js`'s `buildRoomUri`). Deliberately takes only
 * `name`/`pubkey` — never the guest password, which has no slot in this URI
 * at all (ADR-0002 §7) and must never be threaded through this function.
 */
async function renderRoomQr(name, pubkey) {
  const uri = buildRoomUri(name, pubkey);
  roomQrBlock.hidden = false;
  roomQrUri.textContent = uri;
  try {
    await QRCode.toCanvas(roomQrCanvas, uri, {
      width: 220,
      margin: 2,
      color: { dark: "#0d1117", light: "#ffffff" },
    });
    roomQrCanvas.hidden = false;
  } catch (err) {
    console.error("MeshCadet provisioner: room QR render failed", err);
    roomQrCanvas.hidden = true;
  }
}

async function handleAddRoom() {
  const pubkeyResult = validatePubkeyHex(addRoomPubkey.value);
  if (!pubkeyResult.ok) {
    addRoomStatus.textContent = pubkeyResult.error;
    return;
  }
  const passwordResult = validateRoomPassword(addRoomPassword.value);
  const password = addRoomPassword.value ?? "";
  const name = addRoomName.value;
  await withButtonDisabled(addRoomButton, async () => {
    addRoomStatus.textContent = "Adding room…";
    try {
      await session.addRoom(pubkeyResult.bytes, password, name);
      // Clear the password field immediately on success — it has already
      // been sent (and scrubbed from session.js's own buffer); nothing here
      // should hold onto it a moment longer than necessary.
      addRoomPassword.value = "";
      addRoomStatus.textContent = passwordResult.truncationWarning
        ? `Room added. Note: ${passwordResult.truncationWarning}.`
        : "Room added. Note: reboot the device to apply this to the live mesh (allowlist is loaded at boot).";
      addRoomPubkey.value = "";
      addRoomName.value = "";
      await refreshLists();
      await renderRoomQr(name, pubkeyResult.bytes);
    } catch (err) {
      // Clear here too: a failed submit is not a reason to leave a secret
      // sitting in the DOM any longer than the successful path would.
      addRoomPassword.value = "";
      reportWriteError(addRoomStatus, "add room", err);
    }
  });
}

async function handleDelRoom(pubkey, removeButton) {
  await withButtonDisabled(removeButton, async () => {
    try {
      await session.delRoom(pubkey);
      addRoomStatus.textContent = `Room removed: ${bytesToHex(pubkey).slice(0, 8)}…`;
      await refreshLists();
    } catch (err) {
      reportWriteError(addRoomStatus, "remove room", err);
    }
  });
}

async function handleRenameRoom(pubkey, nameInput, renameButton) {
  const nameResult = validateContactName(nameInput.value);
  if (!nameResult.ok) {
    addRoomStatus.textContent = nameResult.error;
    return;
  }
  await withButtonDisabled(renameButton, async () => {
    try {
      await session.updateRoom(pubkey, nameResult.name);
      addRoomStatus.textContent = nameResult.name
        ? `Room renamed: "${nameResult.name}".`
        : `Room name cleared for ${bytesToHex(pubkey).slice(0, 8)}…`;
      await refreshLists();
    } catch (err) {
      reportWriteError(addRoomStatus, "rename room", err);
    }
  });
}

// ── Region scoping (set-region / query-region) ────────────────────────────
//
// Region scoping is provisioner/CLI-only by design (no on-device control).
// The warning in provisioner.html is not decoration: a region on a mesh that
// is not region-managed drops every scoped frame at the first hop, and there
// is no fallback to unscoped emission while a region is configured.

function renderRegionFields(region) {
  const label = region.name_len === 0 ? "(none — unscoped flood)" : region.name;
  fields.region.textContent = label;
  regionCurrent.textContent = label;
}

async function renderRegion() {
  try {
    renderRegionFields(await session.queryRegion());
    regionStatus.textContent = "";
  } catch (err) {
    console.error("MeshCadet provisioner: query_region failed", err);
    fields.region.textContent = "(unavailable)";
    regionCurrent.textContent = "(unavailable)";
    regionStatus.textContent = `Couldn't read the region: ${err.message || err}`;
  }
}

/**
 * Report the board this firmware was built for, from the optional
 * `FRAME_QUERY_DEVICE_INFO` pair. Displayed exactly as the device reports it
 * (the same `esp_app_desc.version` slug the web flasher checks before
 * writing flash) — deliberately NO inference about whether that matches the
 * image the user meant to flash: a mismatched board is the operator's
 * decision, not something this page should talk them out of.
 *
 * A firmware that predates the frame answers silence once provisioned (and
 * `RSP_ERROR` on the unprovisioned server), so a rejection here is a normal
 * "board unknown" outcome, never a failed status read — `queryDeviceInfo()`
 * bounds it with its own short budget, well below the session's 10 s one.
 */
const DEVICE_INFO_UNKNOWN = "(unknown — firmware predates device-info)";

async function renderBoard() {
  try {
    const info = await session.queryDeviceInfo();
    fields.board.textContent = info.board_len === 0 ? "(not reported)" : info.board;
  } catch (err) {
    console.info("MeshCadet provisioner: device-info unavailable", err);
    fields.board.textContent = DEVICE_INFO_UNKNOWN;
  }
}

async function handleSetRegion() {
  const validated = validateRegionName(regionInput.value);
  if (!validated.ok) {
    regionStatus.textContent = validated.error;
    return;
  }
  await withButtonDisabled(regionSaveButton, async () => {
    regionStatus.textContent = "Saving…";
    try {
      await session.setRegion(validated.name);
      await renderRegion();
      regionStatus.textContent = `Region set: ${validated.name}. Commit provisioning to persist it.`;
    } catch (err) {
      reportWriteError(regionStatus, "set region", err);
    }
  });
}

async function handleClearRegion() {
  await withButtonDisabled(regionClearButton, async () => {
    regionStatus.textContent = "Clearing…";
    try {
      await session.clearRegion();
      regionInput.value = "";
      await renderRegion();
      regionStatus.textContent =
        "Region cleared — the device will emit plain unscoped flood frames. Commit provisioning to persist it.";
    } catch (err) {
      reportWriteError(regionStatus, "clear region", err);
    }
  });
}

// ── Notification defaults (set-notif-defaults / query-notif-defaults) ─────
//
// Both halves: `queryNotifDefaults()` reads the pair the device currently
// stores and pre-checks the two boxes to match, so the panel reflects the
// DEVICE rather than a hardcoded default. Before `FRAME_QUERY_NOTIF_DEFAULTS`
// existed this form was write-only and always started unchecked, which read as
// "the device has both off" even when it did not.
//
// The query is optional for older firmware to answer, so the "no answer" case
// is its OWN state, not two unchecked boxes: `notif-defaults.js`'s
// `resolveNotifDefaultsState` turns the outcome into an explicit known/unknown
// panel state, and the panel says so in words — the same way the CLI's board
// line degrades to "(unknown — firmware predates device-info)" instead of
// printing a plausible board. The form stays usable in that state (writing is
// unaffected by the query's absence); the message just says the boxes show
// what will be written, not what is stored.

/**
 * Re-read the device's stored notification defaults and apply them to the
 * panel. Never throws: a failed/absent answer is a legitimate "unknown" state,
 * not a failed status render (mirrors `renderBoard`).
 */
async function renderNotifDefaults() {
  let state;
  try {
    const defaults = await session.queryNotifDefaults();
    state = resolveNotifDefaultsState({
      ok: true,
      visual: defaults.visual,
      audible: defaults.audible,
    });
  } catch (err) {
    console.info("MeshCadet provisioner: notification-defaults query unavailable", err);
    state = resolveNotifDefaultsState({ ok: false });
  }
  applyNotifDefaultsState(notifVisual, notifAudible, notifCurrent, state);
}

async function handleSetNotifDefaults() {
  await withButtonDisabled(notifSaveButton, async () => {
    notifStatus.textContent = "Saving…";
    try {
      const visual = notifVisual.checked;
      const audible = notifAudible.checked;
      await session.setNotifDefaults(visual, audible);
      notifStatus.textContent = `Notification defaults set: visual=${visual}, audible=${audible}`;
      // Read back through the query so the panel shows the DEVICE's answer,
      // not the local checkbox state assumed to have landed — same "re-read
      // after write" posture as `handleSetRegion`.
      await renderNotifDefaults();
    } catch (err) {
      reportWriteError(notifStatus, "set notification defaults", err);
    }
  });
}

// ── Commit provisioning ───────────────────────────────────────────────────

async function handleCommit() {
  await withButtonDisabled(commitButton, async () => {
    commitStatus.textContent = "Committing…";
    try {
      await session.commit();
      commitStatus.textContent =
        "Provisioning committed — config persisted to flash. If this was the device's first commit, it will now reboot into the mesh; reconnect once it's back up.";
    } catch (err) {
      if (err instanceof DeviceError) {
        // A genuine firmware-reported failure (e.g. NVS save failed) — the
        // firmware never reboots in this path, so this is a real failure to
        // surface, not the benign reboot-and-USB-re-enumerate race below.
        console.error("MeshCadet provisioner: commit failed", err);
        commitStatus.textContent = `Couldn't commit: ${err.message}`;
      } else {
        // A transport-level failure here (read/write error, port already
        // tearing down) is indistinguishable from the expected first-boot
        // reboot-and-USB-re-enumerate race (firmware/src/provisioning_server.rs
        // sends RSP_OK, dwells 250ms specifically to outrun it, THEN calls
        // esp_restart()) — treat it as the benign case rather than surfacing a
        // failure banner for what is very likely a successful commit. The
        // `navigator.serial` "disconnect" listener above will report the
        // resulting disconnect on its own, same as any other unplug.
        console.warn("MeshCadet provisioner: commit connection closed (likely a first-boot reboot)", err);
        commitStatus.textContent =
          "Provisioning committed — the connection closed right after, which is expected on a device's first commit (it reboots into the mesh). Reconnect once it's back up.";
      }
    }
  });
}

// ── Shared write-error reporting ──────────────────────────────────────────

/**
 * Render a caught write-command error into `statusEl`. `DeviceError` (the
 * firmware's own RSP_ERROR) gets its message as-is; anything else (timeout,
 * transport failure) gets a generic prefix naming the attempted action.
 */
function reportWriteError(statusEl, action, err) {
  console.error(`MeshCadet provisioner: ${action} failed`, err);
  if (err instanceof DeviceError) {
    statusEl.textContent = `Couldn't ${action}: ${err.message}`;
  } else {
    statusEl.textContent = `Couldn't ${action}: ${(err && err.message) || err}`;
  }
}

// ── Admin PIN (set-pin / reset-pin) ───────────────────────────────────────
//
// The PIN is a secret (ADR-0007): it is validated for byte-length only,
// passed straight to `session.setPin` (which sends it over serial and scrubs
// its own buffer), and the input field is cleared on EVERY exit path —
// success and the device-error/transport-failure catch branch alike (plus
// `clearFormStatuses` on disconnect) — so a failed submit is never a reason
// to leave the secret sitting in the DOM. It is never logged, echoed into a
// status message, placed in the URL, or written to storage. `validatePin`
// deliberately never returns the PIN, so there is only ever the one
// `setPinInput.value` copy to drop.

async function handleSetPin() {
  const pin = setPinInput.value;
  const validated = validatePin(pin);
  if (!validated.ok) {
    setPinStatus.textContent = validated.error;
    return;
  }
  setPinStatus.textContent = "Setting PIN…";
  try {
    await session.setPin(pin);
    // Clear the field immediately on success so the secret doesn't linger in
    // the DOM (it's already been scrubbed from the session buffer).
    setPinInput.value = "";
    setPinStatus.textContent = "PIN set. Physical USB possession remains the auth factor for resets.";
  } catch (err) {
    // Clear here too: a failed submit is not a reason to leave a secret
    // sitting in the DOM any longer than the successful path would (same
    // discipline as handleAddRoom's catch branch).
    setPinInput.value = "";
    // Note: never surface the PIN itself — reportWriteError logs only the
    // error (a device RSP_ERROR message or transport failure), not the PIN.
    reportWriteError(setPinStatus, "set PIN", err);
  }
}

// ── Screen lock (set-lock-pin / set-lock-config) ──────────────────────────
//
// The screen-lock PIN is a FOURTH secret this page carries, and a secret
// distinct from the admin PIN above — unlocking the screen must never open
// the admin menu, and vice versa (docs/adr/0013-screen-lock-policy-layer.md,
// D6). `handleSetLockPin` gets the exact same hygiene discipline as
// `handleSetPin`: validated client-side (`validateLockPin`, which never
// echoes the PIN back — it's a secret), passed straight to
// `session.setLockPin` (which sends it over serial and scrubs its own
// buffer), and the input field cleared on EVERY exit path — success, catch,
// and `clearFormStatuses` (disconnect) — never logged, never placed in the
// URL, never written to storage.
//
// `handleSetLockConfig` (enable + idle timeout) carries no secret — same
// posture as `handleSetNotifDefaults` — but the timeout still gets a
// reject-not-clamp client-side check (`validateLockTimeout`) naming the
// `15..=3600` bound, mirroring the decode-path/CLI enforcement of the same
// bound.

async function handleSetLockPin() {
  const pin = lockPinInput.value;
  const validated = validateLockPin(pin);
  if (!validated.ok) {
    lockPinStatus.textContent = validated.error;
    return;
  }
  lockPinStatus.textContent = "Setting lock PIN…";
  try {
    await session.setLockPin(pin);
    // Clear the field immediately on success so the secret doesn't linger in
    // the DOM (it's already been scrubbed from the session buffer).
    lockPinInput.value = "";
    lockPinStatus.textContent = "Lock PIN set. Takes effect at the device's next boot.";
  } catch (err) {
    // Clear here too: a failed submit is not a reason to leave a secret
    // sitting in the DOM any longer than the successful path would (same
    // discipline as handleSetPin's catch branch).
    lockPinInput.value = "";
    // Note: never surface the PIN itself — reportWriteError logs only the
    // error (a device RSP_ERROR message or transport failure), not the PIN.
    reportWriteError(lockPinStatus, "set lock PIN", err);
  }
}

async function handleSetLockConfig() {
  const validated = validateLockTimeout(lockTimeoutInput.value);
  if (!validated.ok) {
    lockConfigStatus.textContent = validated.error;
    return;
  }
  const lockFlags = lockEnableInput.checked ? LOCK_SCREEN_ENABLE : 0;
  await withButtonDisabled(lockConfigSaveButton, async () => {
    lockConfigStatus.textContent = "Saving…";
    try {
      await session.setLockConfig(lockFlags, validated.timeoutS);
      lockConfigStatus.textContent = `Lock config set: enabled=${lockEnableInput.checked}, timeout=${validated.timeoutS}s. Accepted and forwarded — persistence completes on the device.`;
    } catch (err) {
      reportWriteError(lockConfigStatus, "set lock config", err);
    }
  });
}

// ── Export history (export-history) ───────────────────────────────────────
//
// Two explicit, user-initiated steps: (1) "Read history from device" pulls
// the stream and formats a transcript held only in `pendingTranscript`;
// (2) "Download transcript" writes it to a local file. The transcript
// contains PRIVATE MESSAGE TEXT — it is never auto-downloaded, transmitted,
// or console-logged; nothing leaves the browser except the file the user
// explicitly saves.

async function handleReadHistory() {
  historyReadButton.disabled = true;
  historyDownloadButton.hidden = true;
  pendingTranscript = null;
  historyStatus.textContent = "Reading history…";
  try {
    const entries = await session.exportHistory();
    // Build the downloadable transcript in memory only. Do NOT log it.
    pendingTranscript = formatHistoryTranscript(entries);
    if (entries.length === 0) {
      historyStatus.textContent = "No conversation history on the device.";
      historyDownloadButton.hidden = true;
    } else {
      const noun = entries.length === 1 ? "message" : "messages";
      historyStatus.textContent =
        `Read ${entries.length} ${noun}. Click "Download transcript" to save them locally — nothing has left this browser.`;
      historyDownloadButton.hidden = false;
    }
  } catch (err) {
    reportWriteError(historyStatus, "export history", err);
  } finally {
    historyReadButton.disabled = false;
  }
}

function handleDownloadTranscript() {
  if (pendingTranscript === null) {
    historyStatus.textContent = "Nothing to download — read history from the device first.";
    return;
  }
  // Build a Blob and trigger a same-document download via a transient object
  // URL. This is the only path by which history text is written anywhere, and
  // it fires only from this explicit user click.
  const blob = new Blob([pendingTranscript], { type: "text/plain;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const now = new Date();
  const stamp = `${now.getFullYear()}${pad2(now.getMonth() + 1)}${pad2(now.getDate())}-${pad2(now.getHours())}${pad2(now.getMinutes())}${pad2(now.getSeconds())}`;
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = `meshcadet-history-${stamp}.txt`;
  document.body.appendChild(anchor);
  anchor.click();
  anchor.remove();
  // Revoke on the next macrotask, not synchronously: some browsers abort the
  // download if the object URL is revoked before they've begun reading the
  // blob after the click. A short deferral lets the download start first.
  setTimeout(() => URL.revokeObjectURL(url), 1000);
  historyStatus.textContent = "Transcript saved locally.";
}

function pad2(n) {
  return String(n).padStart(2, "0");
}

// ── Clear history (clear-history) — destructive, triple-gated ─────────────
//
// Gate 1: "Clear all history…" only reveals the confirmation box. Gate 2: the
// acknowledgement checkbox must be ticked to enable the erase button. Gate 3:
// a native confirm() dialog. Only after all three does the erase run.

function handleClearHistoryArm() {
  clearHistoryConfirm.hidden = false;
  clearHistoryStatus.textContent = "";
}

function resetClearHistoryConfirm() {
  clearHistoryConfirm.hidden = true;
  clearHistoryAck.checked = false;
  clearHistoryConfirmButton.disabled = true;
}

async function handleClearHistory() {
  if (!clearHistoryAck.checked) {
    return; // guard: shouldn't be reachable (button disabled), but be safe
  }
  // Final gate: an unmistakable native dialog before the irreversible erase.
  const confirmed = window.confirm(
    "Permanently erase ALL conversation history on this device? This cannot be undone."
  );
  if (!confirmed) {
    clearHistoryStatus.textContent = "Cancelled — nothing was erased.";
    return;
  }
  clearHistoryConfirmButton.disabled = true;
  clearHistoryStatus.textContent = "Erasing…";
  try {
    await session.clearHistory();
    resetClearHistoryConfirm();
    // Any transcript read before the wipe is now stale — drop it.
    pendingTranscript = null;
    historyDownloadButton.hidden = true;
    clearHistoryStatus.textContent =
      "History cleared — all conversations (DMs and channels) wiped on flash. Reboot the device to refresh its on-screen conversation views.";
  } catch (err) {
    reportWriteError(clearHistoryStatus, "clear history", err);
    // Re-enable so the user can retry without re-arming from scratch.
    clearHistoryConfirmButton.disabled = !clearHistoryAck.checked;
  }
}


// ── Backup & restore device config (`.mcbk`) ──────────────────────────────
//
// The backup contains secrets in plaintext (channel keys, room guest
// passwords, admin PIN, lock PIN). It is never auto-downloaded, never logged,
// never placed in the URL/storage, and only a non-secret summary is rendered
// to the page. The raw byte buffers (`pendingBackupBytes`/`pendingImportBytes`)
// are zero-filled on cancel/disconnect/success. The Ed25519 identity seed is
// not part of the backup format at all; restore keeps the device's own
// identity and does not include or clear history.

function formatConfigBackupSummary(summary, sourcePubkeyDiffers = false) {
  const lines = [
    `version          : ${summary.version}`,
    `source pubkey    : ${summary.source_pubkey_hex}`,
    `device name      : ${summary.device_name || "(unnamed)"}`,
    `region           : ${summary.region_name || "(none)"}`,
    `contacts         : ${summary.contact_count}`,
    `channels         : ${summary.channel_count}`,
    `rooms            : ${summary.room_count}`,
    `notifications    : visual=${summary.notif_visual} audible=${summary.notif_audible}`,
    `screen lock      : ${summary.lock_enabled ? "enabled" : "disabled"} ` +
      `(timeout ${summary.lock_timeout_s}s, PIN ${summary.lock_pin_set ? "set" : "not set"})`,
    `admin PIN        : ${summary.admin_pin_set ? "set" : "not set"}`,
  ];
  if (sourcePubkeyDiffers) {
    lines.push(
      `warning          : source pubkey differs from the connected device; ` +
        `restore keeps this device's own identity.`
    );
  }
  return lines.join("\n");
}

function resetConfigImportConfirm() {
  configImportConfirm.hidden = true;
  configImportAck.checked = false;
  configImportButton.disabled = true;
}

function scrubPendingExportBackup() {
  if (pendingBackupBytes !== null) {
    pendingBackupBytes.fill(0);
    pendingBackupBytes = null;
  }
  configExportDownloadButton.hidden = true;
  configExportCancelButton.hidden = true;
}

function scrubPendingImportBackup() {
  if (pendingImportBytes !== null) {
    pendingImportBytes.fill(0);
    pendingImportBytes = null;
  }
  resetConfigImportConfirm();
}

async function handleReadConfigBackup() {
  configExportReadButton.disabled = true;
  scrubPendingExportBackup();
  configExportSummary.textContent = "—";
  configExportStatus.textContent = "Reading config from device…";
  try {
    const bytes = await session.exportConfig();
    let parsed = null;
    let summary = null;
    try {
      parsed = decodeConfigBackup(bytes);
      summary = summarizeConfigBackup(parsed);
    } finally {
      if (parsed !== null) {
        scrubConfigBackup(parsed);
        parsed = null;
      }
    }
    pendingBackupBytes = bytes;
    configExportSummary.textContent = formatConfigBackupSummary(summary);
    configExportDownloadButton.hidden = false;
    configExportCancelButton.hidden = false;
    configExportStatus.textContent =
      'Configuration read. Click "Download backup (.mcbk)" to save it locally — nothing has been downloaded yet.';
  } catch (err) {
    configExportSummary.textContent = "—";
    reportWriteError(configExportStatus, "read config backup", err);
  } finally {
    configExportReadButton.disabled = false;
  }
}

function handleDownloadConfigBackup() {
  if (pendingBackupBytes === null) {
    configExportStatus.textContent = "Nothing to download — read config from the device first.";
    return;
  }
  const blob = new Blob([pendingBackupBytes], { type: "application/octet-stream" });
  const url = URL.createObjectURL(blob);
  const now = new Date();
  const stamp = `${now.getFullYear()}${pad2(now.getMonth() + 1)}${pad2(now.getDate())}-${pad2(now.getHours())}${pad2(now.getMinutes())}${pad2(now.getSeconds())}`;
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = `meshcadet-config-${stamp}.mcbk`;
  document.body.appendChild(anchor);
  anchor.click();
  anchor.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
  configExportStatus.textContent =
    "Backup saved locally. Warning: the file is unencrypted and contains channel secrets, room guest passwords, admin PIN, and lock PIN.";
}

function handleCancelConfigExport() {
  scrubPendingExportBackup();
  configExportSummary.textContent = "—";
  configExportStatus.textContent = "Backup discarded — in-memory backup bytes scrubbed.";
}

async function handleConfigImportFileSelected() {
  scrubPendingImportBackup();
  configImportSummary.textContent = "—";
  configImportStatus.textContent = "";
  const file = configImportFile.files && configImportFile.files[0];
  if (!file) {
    return;
  }
  if (file.size > MAX_BACKUP_LEN) {
    configImportFile.value = "";
    configImportStatus.textContent = `Couldn't import backup: file is too large (${file.size} bytes; maximum ${MAX_BACKUP_LEN}).`;
    return;
  }
  let bytes;
  try {
    bytes = new Uint8Array(await file.arrayBuffer());
  } catch (err) {
    configImportFile.value = "";
    configImportStatus.textContent = `Couldn't read backup file: ${(err && err.message) || err}`;
    return;
  }
  let parsed = null;
  let summary = null;
  try {
    parsed = decodeConfigBackup(bytes);
    summary = summarizeConfigBackup(parsed);
  } catch (err) {
    bytes.fill(0);
    configImportFile.value = "";
    configImportStatus.textContent = `Couldn't import backup: ${(err && err.message) || err}`;
    return;
  } finally {
    if (parsed !== null) {
      scrubConfigBackup(parsed);
      parsed = null;
    }
  }
  pendingImportBytes = bytes;
  const differs =
    currentDevicePubkeyHex !== null &&
    summary.source_pubkey_hex !== currentDevicePubkeyHex;
  configImportSummary.textContent = formatConfigBackupSummary(summary, differs);
  configImportConfirm.hidden = false;
  configImportAck.checked = false;
  configImportButton.disabled = true;
  configImportStatus.textContent =
    "Backup validated locally. Review the warning, tick the acknowledgement, then choose Replace device config.";
}

async function handleImportConfigBackup() {
  if (pendingImportBytes === null || !configImportAck.checked) {
    return;
  }
  const confirmed = window.confirm(
    "Replace the device's entire configuration with this backup? The device will reboot. Its Ed25519 identity seed/private key and conversation history are NOT replaced or cleared."
  );
  if (!confirmed) {
    configImportStatus.textContent = "Cancelled — nothing was sent.";
    return;
  }
  await withButtonDisabled(configImportButton, async () => {
    configImportStatus.textContent = "Importing config backup…";
    try {
      const outcome = await session.importConfig(pendingImportBytes, {
        onProgress: ({ sent, total }) => {
          configImportStatus.textContent = `Importing config backup… chunk ${sent}/${total}`;
        },
      });
      scrubPendingImportBackup();
      configImportFile.value = "";
      configImportSummary.textContent = "—";
      configImportStatus.textContent = outcome.postCommitDisconnect
        ? "Backup applied — the connection closed as the device reboots to apply the restored configuration. Reconnect once it is back up."
        : "Backup applied — the device is rebooting to apply the restored configuration. Reconnect once it is back up.";
    } catch (err) {
      scrubPendingImportBackup();
      configImportFile.value = "";
      configImportSummary.textContent = "—";
      reportWriteError(configImportStatus, "import config backup", err);
    }
  });
}

function handleCancelConfigImport() {
  scrubPendingImportBackup();
  configImportFile.value = "";
  configImportSummary.textContent = "—";
  configImportStatus.textContent = "Import cancelled — in-memory backup bytes scrubbed.";
}
