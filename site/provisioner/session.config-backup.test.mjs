// session.config-backup.test.mjs — fake-port coverage for session.js's
// exportConfig/importConfig orchestration, chunking/retry/abort/commit-
// disconnect handling, local validation before send, and diagnostics
// redaction of secret-bearing config chunks.
//
// Plain node, zero dependencies, fake Web Serial port built from WHATWG
// Streams globals (same posture as session.smoke.test.mjs).

import test from "node:test";
import assert from "node:assert/strict";

import {
  encodeFrame,
  decodeFrame,
  encodeRspConfigChunk,
  encodeRspConfigDone,
  decodeImportConfigBegin,
  decodeConfigChunk,
  FRAME_EXPORT_CONFIG,
  FRAME_IMPORT_CONFIG_BEGIN,
  FRAME_IMPORT_CONFIG_CHUNK,
  FRAME_IMPORT_CONFIG_COMMIT,
  FRAME_IMPORT_CONFIG_ABORT,
  FRAME_RSP_OK,
  FRAME_RSP_ERROR,
  FRAME_RSP_CONFIG_CHUNK,
  FRAME_RSP_CONFIG_DONE,
  ERR_CONFIG_SEQUENCE,
} from "./codec.js";
import {
  BACKUP_CRC_LEN,
  BACKUP_VERSION,
  crc32,
  decodeConfigBackup,
  encodeConfigBackup,
  chunkConfigBackup,
  summarizeConfigBackup,
} from "./config-backup.js";
import { ProvisionerSession, DeviceError } from "./session.js";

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
        // already closed
      }
    },
  };
  return {
    port,
    push: (bytes) => controller.enqueue(bytes),
    error: (err) => controller.error(err),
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

function makeBackup() {
  const b = {
    version: 1,
    flags: 0,
    source_pubkey: new Uint8Array(32).fill(0x91),
    device_name: new Uint8Array(32),
    device_name_len: 0,
    region_name: new Uint8Array(31),
    region_name_len: 0,
    settings: {
      notif_visual: true,
      notif_audible: false,
      lock_flags: 1,
      lock_timeout_s: 300,
      screen_sleep_timeout_s: 30,
      backlight_brightness: 100,
    },
    lock_pin: new TextEncoder().encode("2468"),
    lock_pin_len: 4,
    admin_pin: new Uint8Array(16),
    admin_pin_len: 0,
    contacts: [
      {
        pubkey: new Uint8Array(32).fill(0x21),
        telemetry_enable: true,
        role: 0,
        display_name: new Uint8Array(32),
        display_name_len: 0,
      },
      {
        pubkey: new Uint8Array(32).fill(0x33),
        telemetry_enable: false,
        role: 3,
        display_name: new Uint8Array(32),
        display_name_len: 0,
      },
    ],
    channels: [
      {
        secret: new Uint8Array(32).fill(0xde),
        key_len: 32,
        primary: true,
        name: new Uint8Array(32),
        name_len: 0,
      },
    ],
    rooms: [
      {
        pubkey: new Uint8Array(32).fill(0x33),
        guest_password: new Uint8Array(16).fill(0x61),
        guest_password_len: 16,
      },
    ],
  };
  const dn = new TextEncoder().encode("Node");
  b.device_name.set(dn, 0);
  b.device_name_len = dn.length;
  const rg = new TextEncoder().encode("seattle");
  b.region_name.set(rg, 0);
  b.region_name_len = rg.length;
  return b;
}

function tinySession() {
  return new ProvisionerSession({
    retryAttemptMs: 25,
    retryTotalMs: 150,
    frameTimeoutMs: 60,
    readStallTimeoutMs: 200,
    reenumerationWindowMs: 10_000,
    flashAttemptMs: 40,
    flashTotalMs: 120,
    streamReactionMs: 50,
    streamTotalMs: 200,
    settleQuietMs: 1,
    settleTimeoutMs: 20,
    deviceBusyWaitMs: 1,
  });
}

function deviceChunks(bytes) {
  const contentCrc = crc32(bytes.subarray(0, bytes.length - BACKUP_CRC_LEN));
  const frames = [];
  chunksLoop: for (const { offset, data } of chunkConfigBackup(bytes)) {
    const p = encodeRspConfigChunk(offset, data);
    frames.push(encodeFrame(FRAME_RSP_CONFIG_CHUNK, p));
  }
  const done = encodeRspConfigDone(bytes.length, contentCrc, BACKUP_VERSION);
  frames.push(encodeFrame(FRAME_RSP_CONFIG_DONE, done));
  return frames;
}

function concatWithLogNoise(frames) {
  const noise = new TextEncoder().encode("I (42) admin_server: EXPORT_CONFIG\n");
  const total = frames.reduce((n, f) => n + f.length, noise.length);
  const out = new Uint8Array(total);
  out.set(noise, 0);
  let o = noise.length;
  for (const f of frames) {
    out.set(f, o);
    o += f.length;
  }
  return out;
}

test("exportConfig streams chunks, verifies CRC/schema, and redacts diagnostics", async () => {
  const bytes = encodeConfigBackup(makeBackup());
  const written = [];
  const { port, push } = makeFakePort((chunk) => {
    written.push(decodeFrame(chunk).frameType);
  });
  installFakeGlobals(port);
  const session = tinySession();
  await session.connect();
  const diag = [];
  session.enableDiagnostics((line) => diag.push(line));

  const p = session.exportConfig();
  push(concatWithLogNoise(deviceChunks(bytes)));
  const got = await p;
  assert.deepEqual(Array.from(got), Array.from(bytes));
  assert.deepEqual(written, [FRAME_EXPORT_CONFIG]);
  const decoded = decodeConfigBackup(got);
  assert.equal(decoded.channels[0].secret[0], 0xde);
  // Diagnostics must not contain raw secret bytes from config chunks.
  const joined = diag.join("\n");
  assert.ok(joined.includes("redacted: config backup contains secrets"));
  assert.ok(!joined.includes("de de de de"));
  assert.ok(!joined.includes("secret backup slice"));
  await session.disconnect();
});

test("exportConfig rejects out-of-order chunks and CRC mismatch", async () => {
  const bytes = encodeConfigBackup(makeBackup());
  for (const mode of ["order", "crc"]) {
    const { port, push } = makeFakePort(() => {});
    installFakeGlobals(port);
    const session = tinySession();
    await session.connect();
    const p = session.exportConfig();
    if (mode === "order") {
      const part = bytes.slice(0, 128);
      const p1 = encodeRspConfigChunk(128, part);
      const p2 = encodeRspConfigChunk(0, bytes.slice(0, Math.min(128, bytes.length)));
      const done = encodeRspConfigDone(bytes.length, crc32(bytes.subarray(0, bytes.length - BACKUP_CRC_LEN)), BACKUP_VERSION);
      push(concatWithLogNoise([
        encodeFrame(FRAME_RSP_CONFIG_CHUNK, p1),
        encodeFrame(FRAME_RSP_CONFIG_CHUNK, p2),
        encodeFrame(FRAME_RSP_CONFIG_DONE, done),
      ]));
    } else {
      const frames = deviceChunks(bytes);
      const last = frames[frames.length - 1];
      // Corrupt the DONE CRC by rebuilding with a wrong value.
      const done = encodeRspConfigDone(bytes.length, 0xdeadbeef, BACKUP_VERSION);
      frames[frames.length - 1] = encodeFrame(FRAME_RSP_CONFIG_DONE, done);
      push(concatWithLogNoise(frames));
    }
    await assert.rejects(p, /sequence|CRC mismatch/);
    await session.disconnect();
  }
});

test("importConfig chunks BEGIN/CHUNK/COMMIT, retries idempotent chunk, and succeeds", async () => {
  const bytes = encodeConfigBackup(makeBackup());
  const seen = [];
  let droppedChunkReply = false;
  let acceptedBytes = 0;
  let fakePortRef;
  const { port, push } = makeFakePort((chunk) => {
    const { frameType, payload } = decodeFrame(chunk);
    seen.push({ frameType, payload: payload.slice() });
    if (frameType === FRAME_IMPORT_CONFIG_BEGIN) {
      const b = decodeImportConfigBegin(payload);
      assert.equal(b.version, BACKUP_VERSION);
      assert.equal(b.total_len, bytes.length);
      assert.equal(b.crc32, crc32(bytes.subarray(0, bytes.length - BACKUP_CRC_LEN)));
      queueMicrotask(() => push(encodeFrame(FRAME_RSP_OK)));
    } else if (frameType === FRAME_IMPORT_CONFIG_CHUNK) {
      const c = decodeConfigChunk(payload);
      assert.equal(c.offset, acceptedBytes);
      if (!droppedChunkReply) {
        // Drop the first reply for offset 0 so the session retries the exact
        // same chunk idempotently.
        droppedChunkReply = true;
        return;
      }
      acceptedBytes += c.data_len;
      queueMicrotask(() => push(encodeFrame(FRAME_RSP_OK)));
    } else if (frameType === FRAME_IMPORT_CONFIG_COMMIT) {
      queueMicrotask(() => push(encodeFrame(FRAME_RSP_OK)));
    } else if (frameType === FRAME_IMPORT_CONFIG_ABORT) {
      queueMicrotask(() => push(encodeFrame(FRAME_RSP_OK)));
    }
  });
  fakePortRef = port;
  installFakeGlobals(fakePortRef);
  const session = tinySession();
  await session.connect();
  const result = await session.importConfig(bytes);
  assert.equal(result.committed, true);
  assert.equal(result.postCommitDisconnect, false);
  const types = seen.map((s) => s.frameType);
  assert.equal(types[0], FRAME_IMPORT_CONFIG_BEGIN);
  assert.ok(types.includes(FRAME_IMPORT_CONFIG_CHUNK));
  assert.equal(types[types.length - 1], FRAME_IMPORT_CONFIG_COMMIT);
  // The first chunk was sent twice due to dropped reply, with identical bytes.
  const chunkSeen = seen.filter((s) => s.frameType === FRAME_IMPORT_CONFIG_CHUNK);
  assert.equal(chunkSeen[0].payload.length, chunkSeen[1].payload.length);
  assert.deepEqual(Array.from(chunkSeen[0].payload), Array.from(chunkSeen[1].payload));
  assert.ok(!types.includes(FRAME_IMPORT_CONFIG_ABORT));
  await session.disconnect();
});

test("importConfig sends best-effort ABORT on device rejection", async () => {
  const bytes = encodeConfigBackup(makeBackup());
  const types = [];
  const { port, push } = makeFakePort((chunk) => {
    const { frameType } = decodeFrame(chunk);
    types.push(frameType);
    if (frameType === FRAME_IMPORT_CONFIG_BEGIN) {
      queueMicrotask(() => push(encodeFrame(FRAME_RSP_OK)));
    } else if (frameType === FRAME_IMPORT_CONFIG_CHUNK) {
      // RSP_ERROR payload: code, msg_len, msg
      const msg = new TextEncoder().encode("bad sequence");
      const p = new Uint8Array(2 + msg.length);
      p[0] = ERR_CONFIG_SEQUENCE;
      p[1] = msg.length;
      p.set(msg, 2);
      queueMicrotask(() => push(encodeFrame(FRAME_RSP_ERROR, p)));
    } else if (frameType === FRAME_IMPORT_CONFIG_ABORT) {
      queueMicrotask(() => push(encodeFrame(FRAME_RSP_OK)));
    }
  });
  installFakeGlobals(port);
  const session = tinySession();
  await session.connect();
  await assert.rejects(session.importConfig(bytes), (err) => err instanceof DeviceError);
  assert.ok(types.includes(FRAME_IMPORT_CONFIG_ABORT));
  await session.disconnect();
});

test("importConfig treats post-COMMIT disconnect as expected success without ABORT", async () => {
  const bytes = encodeConfigBackup(makeBackup());
  const types = [];
  let fakePort;
  const { port, push, error } = makeFakePort((chunk) => {
    const { frameType } = decodeFrame(chunk);
    types.push(frameType);
    if (frameType === FRAME_IMPORT_CONFIG_BEGIN || frameType === FRAME_IMPORT_CONFIG_CHUNK) {
      queueMicrotask(() => push(encodeFrame(FRAME_RSP_OK)));
    } else if (frameType === FRAME_IMPORT_CONFIG_COMMIT) {
      queueMicrotask(() => error(new Error("device rebooted")));
    }
  });
  fakePort = port;
  installFakeGlobals(fakePort);
  const session = tinySession();
  await session.connect();
  const result = await session.importConfig(bytes);
  assert.equal(result.committed, true);
  assert.equal(result.postCommitDisconnect, true);
  assert.ok(!types.includes(FRAME_IMPORT_CONFIG_ABORT));
});

test("importConfig rejects corrupt/truncated/oversize backups before sending anything", async () => {
  const written = [];
  const { port } = makeFakePort((chunk) => written.push(chunk));
  installFakeGlobals(port);
  const session = tinySession();
  await session.connect();
  const good = encodeConfigBackup(makeBackup());
  const cases = [
    good.slice(0, good.length - 1),
    (() => { const x = good.slice(); x[0] = 0; return x; })(),
    (() => { const x = good.slice(); x[4] = 9; return x; })(),
    new Uint8Array(3000),
  ];
  for (const bad of cases) {
    await assert.rejects(session.importConfig(bad));
  }
  assert.equal(written.length, 0);
  await session.disconnect();
});

test("summary derived from exported bytes exposes no secret values", () => {
  const bytes = encodeConfigBackup(makeBackup());
  const summary = summarizeConfigBackup(decodeConfigBackup(bytes));
  const text = JSON.stringify(summary);
  assert.ok(!text.includes("2468"));
  assert.ok(!text.includes("61616161"));
  assert.ok(!text.includes("dededede"));
});
