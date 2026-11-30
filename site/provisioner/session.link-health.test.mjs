// session.link-health.test.mjs — host-side regression coverage for the
// provisioner transport's bounded-wait and close discipline:
//
//   * a `reader.read()` that never settles must surface as a bounded
//     `LinkStalledError` while a command is waiting (the "infinite await on a
//     dead handle" hang this mission exists to remove);
//   * total silence since connect must stop retrying and surface
//     `ReenumerationSuspectedError` instead of looping writes at a device
//     that has re-enumerated;
//   * a failed connect must release/reap whatever it claimed;
//   * disconnect() is idempotent and always closes the port;
//   * diagnostic hooks log signals/close results only when enabled, and a
//     default session never touches getSignals/setSignals.
//
// Mocked Web Serial only (`ReadableStream`/`WritableStream`), plain `node`,
// zero dependencies — same posture as session.smoke.test.mjs.
//
// Run directly:
//
//   node --test site/provisioner/session.link-health.test.mjs

import test from "node:test";
import assert from "node:assert/strict";

import { ProvisionerSession, LinkStalledError, ReenumerationSuspectedError } from "./session.js";
import { encodeFrame, FRAME_RSP_ERROR, FRAME_RSP_STATUS } from "./codec.js";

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

/** A port whose readable side never produces data (and never closes). */
function makeSilentPort({ getSignals } = {}) {
  const state = {
    closeCalls: 0,
    setSignalsCalls: [],
    getSignalsCalls: 0,
  };
  const readable = new ReadableStream({ start() {} });
  const writable = new WritableStream({ write() {} });
  const port = {
    readable,
    writable,
    async open() {},
    async setSignals(signals) {
      state.setSignalsCalls.push(signals);
    },
    async getSignals() {
      state.getSignalsCalls += 1;
      return (
        getSignals ?? {
          dataTerminalReady: true,
          requestToSend: true,
          dataSetReady: false,
          clearToSend: false,
          dataCarrierDetect: false,
          ringIndicator: false,
        }
      );
    },
    async close() {
      state.closeCalls += 1;
    },
  };
  return { port, state };
}

test("a read that never settles rejects within the configured bound, not forever", async () => {
  const { port, state } = makeSilentPort();
  installFakeGlobals(port);

  const session = new ProvisionerSession({
    retryAttemptMs: 10_000,
    retryTotalMs: 60_000,
    readStallTimeoutMs: 30,
    reenumerationWindowMs: 60_000, // keep the other guard out of this test
  });
  let fatal = null;
  session.setFatalLinkErrorHandler((err) => {
    fatal = err;
  });

  await session.connect();
  const startedAt = Date.now();
  await assert.rejects(
    () => session.queryStatus(),
    (err) => {
      assert.ok(err instanceof LinkStalledError, `expected LinkStalledError, got ${err.name}: ${err.message}`);
      assert.match(err.message, /serial read stalled/);
      assert.match(err.message, /Unplug the device/);
      return true;
    }
  );
  const elapsed = Date.now() - startedAt;
  assert.ok(elapsed < 1000, `read stall must reject within the bound (took ${elapsed}ms)`);
  assert.ok(fatal instanceof LinkStalledError, "the page's fatal-link handler must be notified");

  await session.disconnect();
  assert.equal(session.isConnected, false);
  assert.equal(state.closeCalls, 1);
});

test("a stalled read while waiting for a streamed frame also rejects within the bound", async () => {
  let controller;
  const readable = new ReadableStream({
    start(c) {
      controller = c;
    },
  });
  const writable = new WritableStream({
    write() {
      // Answer QUERY_STATUS's first frame only, then go silent: the trailing
      // RSP_IDENTITY wait happens after #sendRecvWithRetry has returned, so
      // this exercises the whole-command-scope read guard in #exclusive.
      const buf = new Uint8Array(55);
      buf[0] = 1;
      controller.enqueue(encodeFrame(FRAME_RSP_STATUS, buf));
    },
  });
  const port = {
    readable,
    writable,
    async open() {},
    async close() {},
  };
  installFakeGlobals(port);

  const session = new ProvisionerSession({
    retryAttemptMs: 10_000,
    retryTotalMs: 60_000,
    frameTimeoutMs: 10_000,
    readStallTimeoutMs: 25,
    reenumerationWindowMs: 60_000,
  });
  await session.connect();

  const startedAt = Date.now();
  await assert.rejects(
    () => session.queryStatus(),
    (err) => {
      assert.ok(err instanceof LinkStalledError, `expected LinkStalledError, got ${err.name}: ${err.message}`);
      // One frame arrived, so the message must report the partial response
      // rather than "nothing at all arrived".
      assert.match(err.message, /1 provisioning frame\(s\) arrived/);
      return true;
    }
  );
  assert.ok(Date.now() - startedAt < 1000, "the trailing-frame wait must be bounded too");

  await session.disconnect();
});

test("total silence since connect is named as suspected re-enumeration and stops retrying", async () => {
  const { port, state } = makeSilentPort();
  installFakeGlobals(port);

  const session = new ProvisionerSession({
    retryAttemptMs: 10,
    retryTotalMs: 60_000,
    readStallTimeoutMs: 10_000, // let the re-enumeration guard win this race
    reenumerationWindowMs: 40,
  });
  let fatal = null;
  session.setFatalLinkErrorHandler((err) => {
    fatal = err;
  });

  await session.connect();
  await assert.rejects(
    () => session.queryStatus(),
    (err) => {
      assert.ok(
        err instanceof ReenumerationSuspectedError,
        `expected ReenumerationSuspectedError, got ${err.name}: ${err.message}`
      );
      assert.match(err.message, /re-enumeration suspected/);
      assert.match(err.message, /no serial data and no provisioning frame/);
      assert.match(err.message, /Do not click Connect repeatedly/);
      return true;
    }
  );
  assert.ok(fatal instanceof ReenumerationSuspectedError, "the page's fatal-link handler must be notified");

  await session.disconnect();
  assert.equal(state.closeCalls, 1);
});

test("a connect() that fails after open() releases the writer and closes the port", async () => {
  let closeCalls = 0;
  const writable = new WritableStream({ write() {} });
  const port = {
    readable: {
      getReader() {
        throw new Error("simulated reader setup failure");
      },
    },
    writable,
    async open() {},
    async close() {
      closeCalls += 1;
    },
  };
  installFakeGlobals(port);

  const session = new ProvisionerSession();
  await assert.rejects(() => session.connect(), /simulated reader setup failure/);
  assert.equal(session.isConnected, false);
  assert.equal(closeCalls, 1, "failed connect must close the port exactly once");
  assert.equal(writable.locked, false, "failed connect must release the writer lock");
});

test("disconnect() is idempotent: concurrent callers share one teardown and one close", async () => {
  const { port, state } = makeSilentPort();
  installFakeGlobals(port);

  const session = new ProvisionerSession();
  await session.connect();
  await Promise.all([session.disconnect(), session.disconnect()]);
  await session.disconnect();

  assert.equal(state.closeCalls, 1);
  assert.equal(session.isConnected, false);
});

test("a write failure notifies the fatal-link handler so the page can close the port", async () => {
  const readable = new ReadableStream({ start() {} });
  const writable = new WritableStream({
    write() {
      throw new Error("simulated write failure");
    },
  });
  let closeCalls = 0;
  const port = {
    readable,
    writable,
    async open() {},
    async close() {
      closeCalls += 1;
    },
  };
  installFakeGlobals(port);

  const session = new ProvisionerSession();
  let fatal = null;
  session.setFatalLinkErrorHandler((err) => {
    fatal = err;
  });

  await session.connect();
  await assert.rejects(() => session.queryStatus(), /simulated write failure/);
  assert.ok(fatal instanceof Error, "a write failure must notify the fatal-link handler");
  assert.match(fatal.message, /simulated write failure/);

  await session.disconnect();
  assert.equal(closeCalls, 1);
});

test("diagnostics log every TX frame and RX chunk without changing what is sent", async () => {
  let controller;
  const readable = new ReadableStream({
    start(c) {
      controller = c;
    },
  });
  const written = [];
  const writable = new WritableStream({
    write(chunk) {
      written.push(chunk);
      controller.enqueue(
        encodeFrame(FRAME_RSP_ERROR, Uint8Array.from([1, 3, ...new TextEncoder().encode("bad")]))
      );
    },
  });
  const port = {
    readable,
    writable,
    async open() {},
    async close() {},
  };
  installFakeGlobals(port);

  const lines = [];
  const session = new ProvisionerSession();
  session.enableDiagnostics((line) => lines.push(line));
  await session.connect();

  await assert.rejects(() => session.queryStatus(), /device error 1: bad/);
  assert.equal(written.length, 1, "diagnostics must not add or duplicate a write");
  assert.ok(
    lines.some((line) => line.includes("TX frame 0x01 payload 0 B (7 B on the wire)")),
    `expected the sent frame in the log, got:\n${lines.join("\n")}`
  );
  const rx = lines.find((line) => line.includes("RX ") && line.includes("text: MC"));
  assert.ok(rx, `expected a received chunk with escaped text, got:\n${lines.join("\n")}`);
  assert.match(rx, /hex : 4d 43 /, "expected the received chunk's hex line");

  await session.disconnect();
});

test("diagnostics log post-open signals, signal changes and close results; default mode touches neither", async () => {
  // Default mode: no getSignals()/setSignals() calls at all, no log lines.
  {
    const { port, state } = makeSilentPort();
    installFakeGlobals(port);
    const session = new ProvisionerSession();
    await session.connect();
    await session.disconnect();
    assert.equal(state.getSignalsCalls, 0, "default connect must not call getSignals()");
    assert.equal(state.setSignalsCalls.length, 0, "default connect must not call setSignals()");
  }

  const { port, state } = makeSilentPort();
  installFakeGlobals(port);
  const lines = [];
  const session = new ProvisionerSession();
  session.enableDiagnostics((line) => lines.push(line));

  await session.connect();
  assert.equal(state.getSignalsCalls, 1);
  assert.ok(
    lines.some((line) => line.includes("SIGNALS immediately after open(): DTR=true RTS=true")),
    `expected the post-open signal sample, got:\n${lines.join("\n")}`
  );

  await session.diagSetSignals(
    { dataTerminalReady: false, requestToSend: true },
    "after step 1 (reset asserted)"
  );
  assert.deepEqual(state.setSignalsCalls, [{ dataTerminalReady: false, requestToSend: true }]);
  assert.ok(
    lines.some((line) => line.includes("request setSignals(DTR=false RTS=true)")),
    "expected the requested line change in the log"
  );
  assert.ok(
    lines.some((line) => line.includes("SIGNALS after step 1 (reset asserted): DTR=true RTS=true")),
    "expected a fresh getSignals() sample after the change"
  );

  await session.disconnect();
  assert.ok(
    lines.some((line) => line.includes("CLOSE port.close() ok")),
    `expected the close result in the log, got:\n${lines.join("\n")}`
  );
});
