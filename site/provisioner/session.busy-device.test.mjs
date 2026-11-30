// session.busy-device.test.mjs — mocked-Web-Serial coverage for the
// busy-device reliability rules in session.js:
//
//   * wait for firmware's exact `serial: host RX armed` readiness marker
//     before the first frame, with a bounded fallback that still sends;
//   * flash-bound commands get the longer attempt budget (so a 2 s
//     flash-bound reply does not trigger a duplicate send);
//   * mutating retries back off and read retries wait a service quantum
//     instead of flooding a busy device;
//   * the READ attempt budget exceeds the measured ~1 s service time, and a
//     missed attempt logs `DEVICE busy:` without shortening the NEXT
//     command's budget;
//   * a command is only handed to the next one after every duplicate reply
//     has drained and the link has been quiet for the settle window;
//   * EXPORT_HISTORY is sent exactly once and then waited on — never re-sent
//     while a stream may be in progress;
//   * a between-command buffered stray reply is discarded before the next
//     command's frame is sent.
//
// Fake port only (`ReadableStream`/`WritableStream`), plain node, zero
// dependencies — same posture as session.smoke.test.mjs.
//
// Run directly (or via `node --test`):
//
//   node --test site/provisioner/session.busy-device.test.mjs

import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { ProvisionerSession } from "./session.js";
import {
  decodeFrame,
  encodeFrame,
  FRAME_COMMIT_PROVISIONING,
  FRAME_EXPORT_HISTORY,
  FRAME_QUERY_REGION,
  FRAME_QUERY_STATUS,
  FRAME_RSP_HISTORY_DONE,
  FRAME_RSP_HISTORY_ENTRY,
  FRAME_RSP_IDENTITY,
  FRAME_RSP_OK,
  FRAME_RSP_REGION,
  FRAME_RSP_STATUS,
  FRAME_SET_NOTIF_DEFAULTS,
  HISTORY_MSG_TYPE_DM,
} from "./codec.js";

// ── Fake Web Serial port ─────────────────────────────────────────────────

function makeFakePort(onWrite) {
  let controller;
  const readable = new ReadableStream({
    start(c) {
      controller = c;
    },
  });
  const writable = new WritableStream({
    write(chunk) {
      onWrite(chunk);
    },
  });
  const port = {
    readable,
    writable,
    async open() {},
    async close() {
      try {
        controller.close();
      } catch {
        // Already closed — fine.
      }
    },
  };
  return {
    port,
    push: (bytes) => controller.enqueue(bytes),
  };
}

function installFakeGlobals(port) {
  Object.defineProperty(globalThis, "navigator", {
    value: {
      serial: {
        async requestPort() {
          return port;
        },
        addEventListener() {},
      },
    },
    writable: true,
    configurable: true,
  });
  globalThis.window = { isSecureContext: true };
}

function concat(...parts) {
  const total = parts.reduce((n, p) => n + p.length, 0);
  const out = new Uint8Array(total);
  let offset = 0;
  for (const p of parts) {
    out.set(p, offset);
    offset += p.length;
  }
  return out;
}

function buildStatusPayload() {
  const buf = new Uint8Array(55);
  buf[0] = 1; // provisioned
  buf.fill(0x42, 1, 33); // pubkey
  buf[33] = 0; // contacts
  buf[34] = 0; // channels
  return buf;
}

function buildIdentityPayload() {
  const name = new TextEncoder().encode("Cadet-Test");
  const buf = new Uint8Array(34 + name.length);
  buf.fill(0x42, 0, 32);
  buf[32] = 0x42;
  buf[33] = name.length;
  buf.set(name, 34);
  return buf;
}

const statusFrame = encodeFrame(FRAME_RSP_STATUS, buildStatusPayload());
const identityFrame = encodeFrame(FRAME_RSP_IDENTITY, buildIdentityPayload());

/** Wire layout: index(1) | sender_hash(1) | msg_type(1) | timestamp(4 LE) | text_len(1) | is_ours(1) | text. */
function buildHistoryPayload(text) {
  const textBytes = new TextEncoder().encode(text);
  const buf = new Uint8Array(9 + textBytes.length);
  const view = new DataView(buf.buffer);
  buf[0] = 0;
  buf[1] = 0x11;
  buf[2] = HISTORY_MSG_TYPE_DM;
  view.setUint32(3, 1_700_000_000, true);
  buf[7] = textBytes.length;
  buf[8] = 0;
  buf.set(textBytes, 9);
  return buf;
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

// ── Readiness marker ─────────────────────────────────────────────────────

test("handleConnect waits for readiness after connect() and before queryAndRender()", () => {
  const source = readFileSync(new URL("../provisioner.js", import.meta.url), "utf8");
  const start = source.indexOf("async function handleConnect");
  const end = source.indexOf("async function handleDisconnect", start);
  assert.ok(start !== -1 && end > start, "handleConnect must exist and precede handleDisconnect");
  const block = source.slice(start, end);
  const connectAt = block.indexOf("await session.connect()");
  const waitAt = block.indexOf("await session.waitForHostRxArmed()");
  const renderAt = block.indexOf("await queryAndRender()");
  assert.ok(connectAt !== -1, "handleConnect must await session.connect()");
  assert.ok(waitAt !== -1, "handleConnect must await session.waitForHostRxArmed()");
  assert.ok(renderAt !== -1, "handleConnect must call queryAndRender()");
  assert.ok(
    connectAt < waitAt && waitAt < renderAt,
    `expected connect -> wait-for-ready -> queryAndRender order, got ${connectAt}/${waitAt}/${renderAt}`
  );
});

test("waits for the readiness marker split across two reads, and logs the seen outcome", async () => {
  const written = [];
  const { port, push } = makeFakePort((chunk) => written.push(decodeFrame(chunk).frameType));
  installFakeGlobals(port);

  const session = new ProvisionerSession();
  await session.connect();
  const diag = [];
  session.enableDiagnostics((line) => diag.push(line));

  const waiting = session.waitForHostRxArmed({ timeoutMs: 1_000 });
  const markerLine = "I (904) meshcadet: serial: host RX armed\n";
  const split = 24; // inside the marker text itself
  push(new TextEncoder().encode(markerLine.slice(0, split)));
  await sleep(5);
  push(new TextEncoder().encode(markerLine.slice(split)));

  const result = await waiting;
  assert.equal(result.seen, true);
  assert.ok(result.waitedMs < 1_000, `marker wait should resolve well before the fallback (${result.waitedMs} ms)`);
  assert.ok(
    diag.some((line) => line.includes('saw "serial: host RX armed"')),
    `expected a seen READY DIAG line, got:\n${diag.join("\n")}`
  );
  // The readiness wait sends nothing.
  assert.deepEqual(written, []);

  await session.disconnect();
});

test("falls back after the bound on firmware without the marker, logs it, and still sends the first frame", async () => {
  const written = [];
  const { port, push } = makeFakePort((chunk) => {
    written.push(decodeFrame(chunk).frameType);
    setTimeout(() => push(concat(statusFrame, identityFrame)), 5);
  });
  installFakeGlobals(port);

  const session = new ProvisionerSession();
  await session.connect();
  const diag = [];
  session.enableDiagnostics((line) => diag.push(line));

  const result = await session.waitForHostRxArmed({ timeoutMs: 40 });
  assert.equal(result.seen, false);
  assert.equal(session.isConnected, true);
  assert.ok(
    diag.some((line) => line.includes("not seen within") && line.includes("sending the first frame anyway")),
    `expected a fallback READY DIAG line, got:\n${diag.join("\n")}`
  );

  // The fallback is not a dead end: the normal status handshake still runs.
  const { status } = await session.queryStatus();
  assert.equal(status.provisioned, true);
  assert.deepEqual(written, [FRAME_QUERY_STATUS]);

  await session.disconnect();
});

// ── Flash-bound budgets ──────────────────────────────────────────────────

test("a flash-bound command answered after 700 ms is not re-sent (long attempt budget)", async () => {
  const written = [];
  const { port, push } = makeFakePort((chunk) => {
    written.push(decodeFrame(chunk).frameType);
    // Slower than the 500 ms read-only attempt window, well inside the 3 s
    // flash-bound one. A duplicate here would queue a second NVS commit.
    setTimeout(() => push(encodeFrame(FRAME_RSP_OK)), 700);
  });
  installFakeGlobals(port);

  const session = new ProvisionerSession({
    retryAttemptMs: 50,
    retryTotalMs: 200,
    flashAttemptMs: 1_000,
    flashTotalMs: 3_000,
  });
  await session.connect();

  await session.setNotifDefaults(true, true);

  assert.equal(written.length, 1, "a flash-bound reply inside its attempt budget must not trigger a retry");
  assert.equal(written[0], FRAME_SET_NOTIF_DEFAULTS);

  await session.disconnect();
});

test("a mutating retry backs off 500 ms before its second send instead of flooding the device", async () => {
  const sentAt = [];
  const { port } = makeFakePort((chunk) => {
    sentAt.push(Date.now());
    assert.equal(decodeFrame(chunk).frameType, FRAME_SET_NOTIF_DEFAULTS);
    // Never answer — the command exhausts its short (test) flash budget.
  });
  installFakeGlobals(port);

  const session = new ProvisionerSession({
    retryAttemptMs: 20,
    retryTotalMs: 1_000,
    flashAttemptMs: 30,
    flashTotalMs: 800,
    readStallTimeoutMs: 5_000,
    reenumerationWindowMs: 60_000, // keep that guard out of this timing test
  });
  const diag = [];
  session.enableDiagnostics((line) => diag.push(line));
  await session.connect();

  await assert.rejects(() => session.setNotifDefaults(true, true), /timeout waiting for response frame/);

  assert.equal(sentAt.length, 2, `expected attempt 1, a 500 ms backoff, then attempt 2 (got ${sentAt.length} sends)`);
  const gap = sentAt[1] - sentAt[0];
  assert.ok(gap >= 450, `expected at least a 500 ms backoff between mutating sends, got ${gap} ms`);
  assert.ok(
    diag.some((line) => line.includes("backing off 500 ms") && line.includes("avoids duplicate flash work")),
    `expected a backoff DIAG line, got:\n${diag.join("\n")}`
  );

  await session.disconnect();
});

// ── Streaming export: one send, bounded wait ─────────────────────────────

test("exportHistory sends once and keeps waiting through a quiet frame line while device log bytes show liveness", async () => {
  const written = [];
  let quietTimer = null;
  const { port, push } = makeFakePort((chunk) => {
    written.push(decodeFrame(chunk).frameType);
    if (decodeFrame(chunk).frameType !== FRAME_EXPORT_HISTORY) {
      return;
    }
    // A device log byte shortly after the request proves the device is alive
    // (and keeps the stream wait from declaring "never reacted"), then the
    // history stream starts only after a gap far longer than the old 500 ms
    // attempt window. A retry here would restart the flash walk.
    quietTimer = setTimeout(() => push(new TextEncoder().encode("I (1200) admin: history export walking\n")), 10);
    setTimeout(() => {
      push(
        encodeFrame(
          FRAME_RSP_HISTORY_ENTRY,
          buildHistoryPayload("late but still streaming")
        )
      );
      push(encodeFrame(FRAME_RSP_HISTORY_DONE, new Uint8Array(0)));
    }, 800);
  });
  installFakeGlobals(port);

  const session = new ProvisionerSession({
    retryAttemptMs: 50,
    retryTotalMs: 200,
    streamReactionMs: 200,
    streamTotalMs: 2_000,
    readStallTimeoutMs: 2_000,
  });
  const diag = [];
  session.enableDiagnostics((line) => diag.push(line));
  await session.connect();

  const entries = await session.exportHistory();
  assert.equal(entries.length, 1);
  assert.equal(entries[0].text, "late but still streaming");
  assert.deepEqual(written, [FRAME_EXPORT_HISTORY], "the export request must be sent exactly once");
  assert.ok(
    diag.some((line) => line.includes("EXPORT_HISTORY sent once") && line.includes("no re-send on quiet")),
    `expected the one-shot STREAM DIAG line, got:\n${diag.join("\n")}`
  );

  if (quietTimer) clearTimeout(quietTimer);
  await session.disconnect();
});

test("exportHistory does not re-send on a quiet line: the stream starts after the old attempt window", async () => {
  const written = [];
  const { port, push } = makeFakePort((chunk) => {
    written.push(decodeFrame(chunk).frameType);
    if (decodeFrame(chunk).frameType !== FRAME_EXPORT_HISTORY) {
      return;
    }
    // No log bytes at all — exactly the "quiet line" that used to make the
    // 500 ms retry loop re-send and restart the device's flash walk. The
    // stream still starts well inside the reaction window, so one send is
    // enough and the page must simply wait.
    setTimeout(() => {
      push(encodeFrame(FRAME_RSP_HISTORY_ENTRY, buildHistoryPayload("quiet line, one send")));
      push(encodeFrame(FRAME_RSP_HISTORY_DONE, new Uint8Array(0)));
    }, 800);
  });
  installFakeGlobals(port);

  const session = new ProvisionerSession({
    retryAttemptMs: 50,
    retryTotalMs: 200,
    streamReactionMs: 1_000,
    streamTotalMs: 2_000,
    readStallTimeoutMs: 2_000,
  });
  await session.connect();

  const entries = await session.exportHistory();
  assert.equal(entries.length, 1);
  assert.equal(entries[0].text, "quiet line, one send");
  assert.deepEqual(written, [FRAME_EXPORT_HISTORY], "a quiet line must not trigger a second export send");

  await session.disconnect();
});

test("exportHistory stops without re-sending when the device produces zero bytes in the reaction window", async () => {
  const written = [];
  const { port } = makeFakePort((chunk) => {
    written.push(decodeFrame(chunk).frameType);
    // Deliberately silent: no log bytes, no frames, no error.
  });
  installFakeGlobals(port);

  const session = new ProvisionerSession({
    retryAttemptMs: 20,
    retryTotalMs: 50,
    streamReactionMs: 60,
    streamTotalMs: 500,
    readStallTimeoutMs: 1_000,
    reenumerationWindowMs: 60_000,
  });
  await session.connect();

  const started = Date.now();
  await assert.rejects(
    () => session.exportHistory(),
    (err) => {
      assert.match(err.message, /produced no bytes at all in 60 ms/);
      assert.match(err.message, /sent the request once/);
      assert.match(err.message, /will NOT re-send it/);
      assert.match(err.message, /restarts the device's flash walk/);
      return true;
    }
  );
  assert.ok(Date.now() - started < 1_000, "the reaction window must bound the no-response case");
  assert.deepEqual(written, [FRAME_EXPORT_HISTORY], "a no-reaction export must not be re-sent");

  await session.disconnect();
});

test("exportHistory cuts off at the total deadline despite continuous liveness, still without re-sending", async () => {
  const written = [];
  let interval = null;
  const { port, push } = makeFakePort((chunk) => {
    written.push(decodeFrame(chunk).frameType);
    if (decodeFrame(chunk).frameType === FRAME_EXPORT_HISTORY) {
      // Chatty device that never starts the history stream: every log byte is
      // liveness, so the reaction window alone would wait forever.
      interval = setInterval(() => push(new TextEncoder().encode("I (1) admin: still walking\n")), 30);
    }
  });
  installFakeGlobals(port);

  const session = new ProvisionerSession({
    retryAttemptMs: 20,
    retryTotalMs: 50,
    streamReactionMs: 60,
    streamTotalMs: 250,
    readStallTimeoutMs: 1_000,
    reenumerationWindowMs: 60_000,
  });
  await session.connect();

  try {
    await assert.rejects(
      () => session.exportHistory(),
      (err) => {
        assert.match(err.message, /did not finish within 250 ms/);
        assert.match(err.message, /The device was alive/);
        assert.match(err.message, /NOT re-sending/);
        return true;
      }
    );
  } finally {
    if (interval) clearInterval(interval);
  }
  assert.deepEqual(written, [FRAME_EXPORT_HISTORY], "a timed-out export must not be re-sent");

  await session.disconnect();
});

// ── Between-command frame hygiene ────────────────────────────────────────

test("a complete stray reply buffered before the next command is discarded, not mistaken for its answer", async () => {
  const written = [];
  const { port, push } = makeFakePort((chunk) => {
    written.push(decodeFrame(chunk).frameType);
    // Deliberately never answer commit(): if the pre-buffered RSP_OK were
    // treated as this command's reply, commit() would resolve instantly.
  });
  installFakeGlobals(port);

  const session = new ProvisionerSession({ flashAttemptMs: 50, flashTotalMs: 100 });
  const diag = [];
  session.enableDiagnostics((line) => diag.push(line));
  await session.connect();

  // A duplicate RSP_OK from earlier traffic, already fully buffered before
  // the next command starts.
  push(encodeFrame(FRAME_RSP_OK));
  await sleep(10);

  await assert.rejects(
    () => session.commit(),
    /timeout waiting for response frame/,
    "the stray RSP_OK must not satisfy commit() — only a real post-send reply may"
  );

  assert.deepEqual(written, [FRAME_COMMIT_PROVISIONING]);
  assert.ok(
    diag.some(
      (line) =>
        line.includes("starting frame 0x70") &&
        line.includes("discarded 1 buffered frame(s)") &&
        line.includes("1 stray reply(s)")
    ),
    `expected the between-command hygiene DIAG line, got:\n${diag.join("\n")}`
  );

  await session.disconnect();
});

// ── Between-command settle gate (the backlog that hid EXPORT_HISTORY) ────

const EMPTY_REGION = new Uint8Array([0]); // name_len = 0

test("a second connect read is not sent while the first command's duplicate reply is outstanding", async () => {
  const sent = [];
  let statusWrites = 0;
  let duplicateDelivered = false;
  let duplicateAt = 0;
  const { port, push } = makeFakePort((chunk) => {
    const { frameType } = decodeFrame(chunk);
    sent.push({ frameType, at: Date.now() });
    if (frameType === FRAME_QUERY_STATUS) {
      statusWrites += 1;
      if (statusWrites === 2) {
        // Answer the RETRY promptly, then deliver the FIRST copy's late
        // duplicate status+identity pair — exactly the traffic that used to
        // land behind the next connect command and grow the backlog.
        setTimeout(() => push(concat(statusFrame, identityFrame)), 5);
        setTimeout(() => {
          duplicateDelivered = true;
          duplicateAt = Date.now();
          push(concat(statusFrame, identityFrame));
        }, 40);
      }
      return;
    }
    if (frameType === FRAME_QUERY_REGION) {
      // The regression assertion: the page must have drained the duplicate
      // and observed a quiet window before writing this frame.
      assert.equal(
        duplicateDelivered,
        true,
        "QUERY_REGION was sent before the previous command's duplicate reply arrived"
      );
      setTimeout(() => push(encodeFrame(FRAME_RSP_REGION, EMPTY_REGION)), 5);
    }
  });
  installFakeGlobals(port);

  const session = new ProvisionerSession({
    retryAttemptMs: 30,
    retryTotalMs: 600,
    deviceBusyWaitMs: 20,
    settleQuietMs: 60,
    settleTimeoutMs: 1_000,
    readStallTimeoutMs: 5_000,
    reenumerationWindowMs: 60_000,
  });
  const diag = [];
  session.enableDiagnostics((line) => diag.push(line));
  await session.connect();

  const { status } = await session.queryStatus();
  assert.equal(status.provisioned, true);
  assert.equal(statusWrites, 2, "the first QUERY_STATUS attempt must have timed out and been retried");

  const region = await session.queryRegion();
  assert.equal(region.name_len, 0);

  const regionSend = sent.find((entry) => entry.frameType === FRAME_QUERY_REGION);
  assert.ok(regionSend, "QUERY_REGION must have been sent");
  assert.ok(
    regionSend.at >= duplicateAt + 50,
    `QUERY_REGION must wait out the quiet window after the duplicate reply ` +
      `(duplicate at ${duplicateAt}, region at ${regionSend.at})`
  );
  assert.ok(
    diag.some((line) => line.includes("DEVICE busy: QUERY_STATUS") && line.includes("unanswered after 30 ms")),
    `expected the DEVICE busy notice for the missed first attempt, got:\n${diag.join("\n")}`
  );
  assert.ok(
    diag.some((line) => line.includes("SETTLE") && line.includes("drained 1 duplicate copy")),
    `expected the settle DIAG line to report the drained duplicate, got:\n${diag.join("\n")}`
  );

  await session.disconnect();
});

test("a missed first attempt does not shorten the NEXT command's attempt budget", async () => {
  const sent = [];
  let statusWrites = 0;
  const { port, push } = makeFakePort((chunk) => {
    const { frameType } = decodeFrame(chunk);
    sent.push({ frameType, at: Date.now() });
    if (frameType === FRAME_QUERY_STATUS) {
      statusWrites += 1;
      if (statusWrites === 2) {
        setTimeout(() => push(concat(statusFrame, identityFrame)), 5);
        // Drainable duplicate so the settle gate does not need its full bound.
        setTimeout(() => push(concat(statusFrame, identityFrame)), 20);
      }
      return;
    }
    if (frameType === FRAME_QUERY_REGION) {
      // 50 ms is inside this command's own 60 ms attempt, but well past any
      // "the previous command was busy, so shorten the next one" regression.
      setTimeout(() => push(encodeFrame(FRAME_RSP_REGION, EMPTY_REGION)), 50);
    }
  });
  installFakeGlobals(port);

  const session = new ProvisionerSession({
    retryAttemptMs: 60,
    retryTotalMs: 600,
    deviceBusyWaitMs: 20,
    settleQuietMs: 10,
    settleTimeoutMs: 1_000,
    readStallTimeoutMs: 5_000,
    reenumerationWindowMs: 60_000,
  });
  await session.connect();

  await session.queryStatus();
  await session.queryRegion();

  const regionSends = sent.filter((entry) => entry.frameType === FRAME_QUERY_REGION);
  assert.equal(
    regionSends.length,
    1,
    `the command after a busy one must keep its full 60 ms attempt (got ${regionSends.length} sends)`
  );

  await session.disconnect();
});

test("the connect sequence still issues its reads one at a time, never via Promise.all", () => {
  const source = readFileSync(new URL("../provisioner.js", import.meta.url), "utf8");
  const start = source.indexOf("async function queryAndRender()");
  const end = source.indexOf("async function refreshLists", start);
  assert.ok(start !== -1 && end > start, "queryAndRender and refreshLists must exist in that order");
  const block = source.slice(start, end);
  assert.ok(
    !block.includes("Promise.all"),
    "queryAndRender must not fan its seven reads out concurrently — the device serves one at a time"
  );
  let last = -1;
  for (const call of [
    "await session.queryStatus()",
    "await renderRegion()",
    "await renderBoard()",
    "await renderCardUri()",
    "await refreshLists()",
  ]) {
    const at = block.indexOf(call);
    assert.ok(at > last, `expected ${call} to be awaited after the previous step`);
    last = at;
  }

  const listsStart = source.indexOf("async function refreshLists()", start);
  const listsEnd = source.indexOf("\n}\n", listsStart);
  const lists = source.slice(listsStart, listsEnd);
  assert.ok(!lists.includes("Promise.all"), "refreshLists must await listContacts/listChannels/listRooms in turn");
  const contactsAt = lists.indexOf("await session.listContacts()");
  const channelsAt = lists.indexOf("await session.listChannels()");
  const roomsAt = lists.indexOf("await session.listRooms()");
  assert.ok(contactsAt !== -1 && contactsAt < channelsAt && channelsAt < roomsAt);
});
