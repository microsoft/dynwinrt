// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from "node:assert/strict";
import { watchDiagnostics } from "../runtime_diagnostics.cjs";
import { randomUUID } from "node:crypto";
import { appendFileSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { setTimeout as sleep } from "node:timers/promises";
import {
  createToolhelp32Snapshot,
  PROCESSENTRY32W,
  process32FirstW,
  process32NextW,
} from "../../e2e_generated/win32/win32/windows/win32/system/diagnostics/tool-help/Apis.js";
import {
  connectNamedPipeAsync,
  createNamedPipeW,
  disconnectNamedPipe,
} from "../../e2e_generated/win32/win32/windows/win32/system/pipes/Apis.js";
import {
  createFileW,
  readDirectoryChangesWAsync,
} from "../../e2e_generated/win32/win32/windows/win32/storage/file-system/Apis.js";

using diagnostics = watchDiagnostics("win32");

function owned(call) {
  assert(call.result, `Expected a managed handle, LastError=${call.lastError}`);
  return call.result;
}

function checkSnapshot() {
  // Unknown bits alone can be ignored. Include a PID-specific request for an invalid PID.
  const invalid = createToolhelp32Snapshot(0xffffffff, 0xffffffff);
  assert.equal(invalid.result, null);
  assert.equal(invalid.lastError, 87); // ERROR_INVALID_PARAMETER
  const snapshot = owned(createToolhelp32Snapshot(2, 0)); // TH32CS_SNAPPROCESS
  try {
    const entry = new PROCESSENTRY32W({ dwSize: PROCESSENTRY32W.byteSize });
    assert.equal(process32FirstW(snapshot, entry).result, true);
    let found = false;
    let next;
    do {
      if (entry.th32ProcessID === process.pid) found = true;
      next = process32NextW(snapshot, entry);
    } while (next.result);
    assert.equal(next.lastError, 18); // ERROR_NO_MORE_FILES
    assert(found, "Current process missing from snapshot");
  } finally {
    snapshot.close();
  }
  snapshot.close();
  assert(snapshot.closed);
}

async function withPending(handle, start, run) {
  const controller = new AbortController();
  const pending = start(controller.signal);
  const timeout = setTimeout(() => controller.abort(), 10000);
  let settled = false;
  const done = () => {
    settled = true;
  };
  pending.then(done, done);
  try {
    const deadline = Date.now() + 5000;
    while (!handle.active && !settled && Date.now() < deadline) await sleep(10);
    if (settled) await pending;
    assert(handle.active && handle.busy, "Expected pending overlapped I/O");
    await run(pending, controller);
  } finally {
    clearTimeout(timeout);
    controller.abort();
    await pending.catch(() => {});
  }
}

async function checkCancellation(handle, controller, pending) {
  assert.throws(() => handle.close(), /asynchronous I\/O is pending/);
  assert.equal(handle.closed, false);
  controller.abort();
  controller.abort();
  await assert.rejects(pending, { name: "AbortError" });
  assert.equal(handle.active, false);
  assert.equal(handle.busy, false);
}

async function checkPipe(mode) {
  const name = `\\\\.\\pipe\\dynwinrt-${randomUUID()}`;
  // PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED, PIPE_REJECT_REMOTE_CLIENTS
  const pipe = createNamedPipeW(name, 0x40000003, 8, 1, 4096, 4096, 0, null);
  assert(pipe);
  const openClient = () => owned(createFileW(name, 0xc0000000, 0, null, 3, 0, null));
  let client;
  try {
    if (mode === "early") {
      client = openClient();
      assert.equal(await connectNamedPipeAsync(pipe, AbortSignal.timeout(10000)), undefined);
    } else {
      await withPending(
        pipe,
        (signal) => connectNamedPipeAsync(pipe, signal),
        async (pending, controller) => {
          if (mode === "cancel") return checkCancellation(pipe, controller, pending);
          client = openClient();
          assert.equal(await pending, undefined);
        },
      );
    }
    if (client) assert.equal(disconnectNamedPipe(pipe).result, true);
  } finally {
    client?.close();
    pipe.close();
  }
}

async function watch(directory, file, filter, action) {
  // FILE_LIST_DIRECTORY, all sharing, OPEN_EXISTING, OVERLAPPED | BACKUP_SEMANTICS
  const handle = owned(createFileW(directory, 1, 7, null, 3, 0x42000000, null));
  const buffer = Buffer.alloc(4096, 0xa5);
  const start = (signal) => readDirectoryChangesWAsync(handle, buffer, false, filter, signal);
  try {
    await withPending(handle, start, async (pending, controller) => {
      if (!action) return checkCancellation(handle, controller, pending);
      if (action === 1) writeFileSync(join(directory, file), "created");
      else appendFileSync(join(directory, file), "modified");
      const { bytesTransferred, overflow } = await pending;
      assert.equal(overflow, false);
      assert(bytesTransferred >= 12 && bytesTransferred <= buffer.length);
      assert(buffer.subarray(bytesTransferred).every((byte) => byte === 0xa5));
      assert.equal(buffer.readUInt32LE(4), action);
      const length = buffer.readUInt32LE(8);
      assert.equal(length, Buffer.byteLength(file, "utf16le"));
      assert(12 + length <= bytesTransferred);
      assert.equal(buffer.toString("utf16le", 12, 12 + length), file);
    });
  } finally {
    handle.close();
  }
}

checkSnapshot();
process.on("multipleResolves", (type) => assert.fail(`Repeated I/O settlement: ${type}`));
for (const mode of ["early", "pending", "cancel"]) await checkPipe(mode);
const directory = mkdtempSync(join(tmpdir(), "dynwinrt-watch-"));
try {
  const file = "change-Ω.txt";
  await watch(directory, file, 1, 1); // FILE_NOTIFY_CHANGE_FILE_NAME, FILE_ACTION_ADDED
  await watch(directory, file, 0x10, 3); // FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_ACTION_MODIFIED
  await watch(directory, file, 1, null);
} finally {
  rmSync(directory, { recursive: true, maxRetries: 10 });
}
console.log("PASS Win32 snapshot enumeration, named pipes and directory notifications");
