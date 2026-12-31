// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from "node:assert/strict";
import { watchDiagnostics } from "../runtime_diagnostics.cjs";
import {
  getModuleHandleW,
  getProcAddress,
  loadLibraryW,
} from "../../e2e_generated/win32/win32/windows/win32/system/library-loader/Apis.js";
import { ldapGetLastError } from "../../e2e_generated/win32/win32/windows/win32/networking/ldap/Apis.js";
import { getAdaptersAddresses } from "../../e2e_generated/win32/win32/windows/win32/network-management/ip-helper/Apis.js";
import {
  DEVMODEW,
  MONITORINFO,
  POINT,
  RECT,
  RECT_SIZE,
  RECT_ALIGNMENT,
  createDEVMODEW,
  createMONITORINFO,
  createPOINT,
  createRECT,
  ptInRect,
} from "../../e2e_generated/win32/win32/windows/win32/graphics/gdi/Apis.js";
import {
  createProcessInformation,
  createStartupInfoW,
  createProcessW,
  getCurrentProcess,
  getCurrentThread,
  getExitCodeProcess,
  getPriorityClass,
  getProcessInformationProcessId,
  getProcessInformationThreadId,
  getThreadDescription,
  openProcess,
  openProcessToken,
  setThreadDescription,
  takeProcessInformationProcess,
  takeProcessInformationThread,
  waitForSingleObject,
} from "../../e2e_generated/win32/win32/windows/win32/system/threading/Apis.js";
import { TOKEN_ACCESS_MASK } from "../../e2e_generated/win32/win32/windows/win32/system/threading/TOKEN_ACCESS_MASK.js";
import {
  createSecurityAttributes,
  createPipe,
  peekNamedPipe,
} from "../../e2e_generated/win32/win32/windows/win32/system/pipes/Apis.js";
import {
  createFileW,
  readFileAsync,
  writeFileAsync,
} from "../../e2e_generated/win32/win32/windows/win32/storage/file-system/Apis.js";
import {
  coIsHandlerConnected,
  stringFromCLSID,
} from "../../e2e_generated/win32/win32/windows/win32/system/com/Apis.js";
import {
  createCryptIntegerBlob,
  cryptProtectData,
  cryptUnprotectData,
  takeCryptIntegerBlobData,
} from "../../e2e_generated/win32/win32/windows/win32/security/cryptography/Apis.js";
import {
  createShellExecuteInfoA,
  createShellExecuteInfoW,
  shGetKnownFolderPath,
} from "../../e2e_generated/win32/win32/windows/win32/ui/shell/Apis.js";
import { convertSidToStringSidW } from "../../e2e_generated/win32/win32/windows/win32/security/authorization/Apis.js";
import { existsSync } from "node:fs";
import {
  DynWinRtValue,
  enterRoApartment,
  getRuntimeDiagnostics,
} from "../../../../bindings/js/dist/winrt.js";
import { rm } from "node:fs/promises";
import { pbkdf2 } from "node:crypto";
import { once } from "node:events";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import {
  createSYSTEMTIME,
  getSystemTime,
  getTickCount64,
} from "../../e2e_generated/win32/win32/windows/win32/system/system-information/index.mjs";

async function withTimeout(promise, timeoutMs, message, onTimeout = () => {}) {
  let timer;
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(() => {
      try {
        onTimeout();
      } finally {
        reject(new Error(message));
      }
    }, timeoutMs);
  });
  try {
    return await Promise.race([promise, timeout]);
  } finally {
    clearTimeout(timer);
  }
}

async function withAbortTimeout(start, timeoutMs, label) {
  const controller = new AbortController();
  let timedOut = false;
  const timer = setTimeout(() => {
    timedOut = true;
    controller.abort();
  }, timeoutMs);
  try {
    return await start(controller.signal);
  } catch (error) {
    if (timedOut && error.name === "AbortError") {
      throw new Error(`${label} timed out`, { cause: error });
    }
    throw error;
  } finally {
    clearTimeout(timer);
  }
}

using diagnostics = watchDiagnostics("win32");
const first = getTickCount64();
await new Promise((resolve) => setTimeout(resolve, 10));
const second = getTickCount64();
assert.equal(typeof first, "bigint");
assert(second >= first);

const missing = getModuleHandleW("dynwinrt-module-that-is-not-loaded.dll");
assert.equal(missing.result, 0n);
assert.equal(missing.lastError, 126);

const kernel = getModuleHandleW("kernel32.dll").result;
assert.notEqual(kernel, 0n);
const proc = getProcAddress(kernel, Buffer.from("GetTickCount64\0", "ascii"));
assert.equal(typeof proc.result, "bigint");
assert.notEqual(proc.result, 0n);

const loadedKernelCall = loadLibraryW("kernel32.dll");
const loadedKernel = loadedKernelCall.result;
assert(loadedKernel);
assert.equal(loadedKernel.closed, false);
assert.notEqual(
  getProcAddress(loadedKernel, Buffer.from("GetTickCount64\0", "ascii")).result,
  0n,
);
loadedKernel.close();
assert.equal(loadedKernel.closed, true);

assert.equal(typeof ldapGetLastError(), "number");
console.log("[win32-e2e] scalar, module, and cdecl calls passed");

let adapters = getAdaptersAddresses(0, 0, null);
assert.equal(adapters.result, 111);
assert(adapters.sizePointer > 0);
let adapterBuffer = Buffer.alloc(adapters.sizePointer);
adapters = getAdaptersAddresses(0, 0, adapterBuffer);
if (adapters.result === 111) {
  adapterBuffer = Buffer.alloc(adapters.sizePointer);
  adapters = getAdaptersAddresses(0, 0, adapterBuffer);
}
assert.equal(adapters.result, 0);
console.log("[win32-e2e] adapter buffer query passed");

const systemTime = createSYSTEMTIME();
getSystemTime(systemTime);
const systemTimeBytes = systemTime.bytes;
const year = systemTimeBytes.readUInt16LE(0);
const month = systemTimeBytes.readUInt16LE(2);
assert(year >= 2020);
assert(month >= 1 && month <= 12);
assert.equal(systemTime.wYear, year);
assert.equal(systemTime.wMonth, month);
console.log("[win32-e2e] system time aggregate and POD field accessors passed");

const rectBytes = Buffer.alloc(16);
rectBytes.writeInt32LE(0, 0);
rectBytes.writeInt32LE(0, 4);
rectBytes.writeInt32LE(10, 8);
rectBytes.writeInt32LE(10, 12);
const pointBytes = Buffer.alloc(8);
pointBytes.writeInt32LE(5, 0);
pointBytes.writeInt32LE(5, 4);
assert.equal(ptInRect(createRECT(rectBytes), createPOINT(pointBytes)), true);
assert.equal(RECT.byteSize, 16);
assert.equal(RECT.alignment, 4);
assert.equal(RECT_SIZE, 16);
assert.equal(RECT_ALIGNMENT, 4);
const typedRect = new RECT({ left: 0, top: 0, right: 20, bottom: 20 });
const typedPoint = new POINT({ x: 10, y: 15 });
assert.equal(ptInRect(typedRect, typedPoint), true);
typedPoint.x = 25;
assert.equal(ptInRect(typedRect, typedPoint), false);
assert.throws(() => RECT._fromNative(typedPoint.nativeStruct), TypeError);
const monInfo = createMONITORINFO();
monInfo.rcMonitor.left = 42;
assert.equal(monInfo.rcMonitor.left, 42);
assert.equal(monInfo.bytes.readInt32LE(4), 42);
const devmode = createDEVMODEW();
devmode.dmDeviceNameText = "DISPLAY1";
assert.equal(devmode.dmDeviceNameText, "DISPLAY1");
console.log("[win32-e2e] by-value POINT, live nested MONITORINFO, and DEVMODEW UTF-16 passed");

{
  const before = getRuntimeDiagnostics().win32;
  const self = getCurrentProcess();
  const thread = getCurrentThread();
  const width = process.arch === "ia32" ? 32 : 64;
  assert.equal(self, BigInt.asUintN(width, -1n));
  assert.equal(thread, BigInt.asUintN(width, -2n));
  assert.notEqual(getPriorityClass(self).result, 0);
  const opened = openProcessToken(self, TOKEN_ACCESS_MASK.TOKEN_QUERY);
  assert.equal(opened.result, true);
  assert(opened.tokenHandle);
  {
    using token = opened.tokenHandle;
    assert.equal(token.closed, false);
  }
  assert.equal(opened.tokenHandle.closed, true);
  const previous = getThreadDescription(thread);
  assert(previous.status >= 0);
  assert.equal(typeof previous.threadDescription, "string");
  try {
    for (const text of ["", "dynwinrt \u7ebf\u7a0b \u{1F680}"]) {
      assert(setThreadDescription(thread, text).status >= 0);
      const read = getThreadDescription(thread);
      assert(read.status >= 0);
      assert.equal(read.threadDescription, text);
      assert.deepEqual(getRuntimeDiagnostics().win32, before);
    }
    const failed = getThreadDescription(self);
    assert(failed.status < 0);
    assert.equal(failed.threadDescription, null);
  } finally {
    assert(setThreadDescription(thread, previous.threadDescription).status >= 0);
  }
  assert.deepEqual(getRuntimeDiagnostics().win32, before);
}

const processHandle = openProcess(0x1000, false, process.pid);
assert(processHandle.result);
processHandle.result.close();
assert(processHandle.result.closed);
console.log("[win32-e2e] OpenProcess ownership passed");

const attributes = createSecurityAttributes({
  securityDescriptor: null,
  inheritHandle: false,
});
console.log("[win32-e2e] SECURITY_ATTRIBUTES builder passed");
const pipe = createPipe(attributes, 0);
console.log("[win32-e2e] CreatePipe call returned");
assert.equal(pipe.result, true);
assert(pipe.hReadPipe);
assert(pipe.hWritePipe);
pipe.hReadPipe.close();
pipe.hWritePipe.close();
console.log("[win32-e2e] aggregate and resource calls passed");

const startupInfo = createStartupInfoW();
const processInformation = createProcessInformation();
const command = `"${process.env.ComSpec}" /d /c exit 0`;
const created = createProcessW(
  null,
  command,
  null,
  null,
  false,
  0x08000000,
  null,
  startupInfo,
  processInformation,
);
assert.equal(
  created.result,
  true,
  `CreateProcessW failed: ${created.lastError}`,
);
assert(getProcessInformationProcessId(processInformation) > 0);
assert(getProcessInformationThreadId(processInformation) > 0);
const childProcess = takeProcessInformationProcess(processInformation);
const childThread = takeProcessInformationThread(processInformation);
assert(childProcess);
assert(childThread);
childProcess.close();
childThread.close();
assert.equal(takeProcessInformationProcess(processInformation), null);
assert.equal(takeProcessInformationThread(processInformation), null);

const failedProcessInformation = createProcessInformation();
const failedProcess = createProcessW(
  null,
  "dynwinrt-definitely-missing-executable.exe",
  null,
  null,
  false,
  0x08000000,
  null,
  startupInfo,
  failedProcessInformation,
);
assert.equal(failedProcess.result, false);
assert.throws(
  () => getProcessInformationProcessId(failedProcessInformation),
  /native call failed/,
);
assert.throws(
  () => takeProcessInformationProcess(failedProcessInformation),
  /native call failed/,
);
console.log("[win32-e2e] process creation and output ownership passed");

const asyncPath = join(
  tmpdir(),
  `dynwinrt-overlapped-${process.pid}-${Date.now()}.tmp`,
);
const asyncFileCall = createFileW(
  asyncPath,
  0xc0000000,
  0,
  null,
  2,
  0x40000080,
  null,
);
assert(asyncFileCall.result, `CreateFileW failed: ${asyncFileCall.lastError}`);
const asyncFile = asyncFileCall.result;
console.log("[win32-e2e] starting file OVERLAPPED I/O");
try {
  const payload = Buffer.from("dynwinrt-overlapped");
  const aborted = new AbortController();
  aborted.abort();
  await assert.rejects(
    readFileAsync(asyncFile, Buffer.alloc(1), 0n, aborted.signal),
    (error) => error.name === "AbortError",
  );
  let invalidSignal;
  assert.doesNotThrow(() => {
    invalidSignal = readFileAsync(asyncFile, Buffer.alloc(1), 0n, {});
  });
  await assert.rejects(invalidSignal, /signal must be an AbortSignal/);
  assert.equal(asyncFile.busy, false);
  assert.equal(
    await withAbortTimeout(
      (signal) => writeFileAsync(asyncFile, payload, 0n, signal),
      10000,
      "file WriteFile",
    ),
    payload.length,
  );
  const received = Buffer.alloc(payload.length);
  assert.equal(
    await withAbortTimeout(
      (signal) => readFileAsync(asyncFile, received, 0n, signal),
      10000,
      "file ReadFile",
    ),
    payload.length,
  );
  assert.deepEqual(received, payload);
  assert.equal(
    await withAbortTimeout(
      (signal) =>
        readFileAsync(
          asyncFile,
          Buffer.alloc(1),
          BigInt(payload.length),
          signal,
        ),
      10000,
      "file EOF ReadFile",
    ),
    0,
  );
} finally {
  asyncFile.close();
  await rm(asyncPath, { force: true });
}
console.log("[win32-e2e] file OVERLAPPED I/O passed");

const pipePath = `\\\\.\\pipe\\dynwinrt-overlapped-cancel-${process.pid}-${Date.now()}`;
const pipeServer = createServer();
pipeServer.listen(pipePath);
await withTimeout(
  once(pipeServer, "listening"),
  10000,
  "named-pipe server did not start",
  () => pipeServer.close(),
);
const connected = once(pipeServer, "connection");
const pipeClientCall = createFileW(
  pipePath,
  0x80000000,
  0,
  null,
  3,
  0x40000000,
  null,
);
assert(
  pipeClientCall.result,
  `CreateFileW named pipe failed: ${pipeClientCall.lastError}`,
);
const pipeClient = pipeClientCall.result;
const [pipeServerSocket] = await withTimeout(
  connected,
  10000,
  "named-pipe client did not connect",
  () => pipeServer.close(),
);
try {
  const controller = new AbortController();
  const pendingRead = readFileAsync(
    pipeClient,
    Buffer.alloc(1),
    0n,
    controller.signal,
  );
  assert.equal(pipeClient.busy, true);
  assert.throws(() => pipeClient.close(), /asynchronous I\/O is pending/);
  const activeDeadline = Date.now() + 5000;
  while (!pipeClient.active && Date.now() < activeDeadline) {
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  if (!pipeClient.active) {
    controller.abort();
    await pendingRead.catch(() => {});
    assert.fail("named-pipe ReadFile did not enter ERROR_IO_PENDING");
  }
  controller.abort();
  await assert.rejects(
    pendingRead,
    (error) =>
      error.name === "AbortError" &&
      /Win32 error 995/i.test(error.cause?.message ?? ""),
  );
  assert.equal(pipeClient.active, false);
  assert.equal(pipeClient.busy, false);
  console.log("[win32-e2e] pending cancellation passed");

  const poolController = new AbortController();
  const concurrentReads = Array.from({ length: 32 }, () =>
    readFileAsync(pipeClient, Buffer.alloc(1), 0n, poolController.signal),
  );
  const poolDeadline = Date.now() + 5000;
  while (!pipeClient.active && Date.now() < poolDeadline) {
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  assert.equal(
    pipeClient.active,
    true,
    "concurrent reads did not enter pending I/O",
  );
  await Promise.race([
    promisify(pbkdf2)("dynwinrt", "win32", 1, 16, "sha256"),
    new Promise((_, reject) =>
      setTimeout(
        () =>
          reject(new Error("OVERLAPPED reads exhausted the libuv worker pool")),
        2000,
      ),
    ),
  ]);
  poolController.abort();
  const cancelledReads = await withTimeout(
    Promise.allSettled(concurrentReads),
    10000,
    "bounded OVERLAPPED reads did not settle after cancellation",
    () => pipeServerSocket.destroy(),
  );
  assert(
    cancelledReads.every(
      (result) =>
        result.status === "rejected" && result.reason.name === "AbortError",
    ),
  );
  assert.equal(pipeClient.busy, false);
  console.log("[win32-e2e] IOCP concurrency and libuv availability passed");

  const detachable = new ArrayBuffer(1);
  const detachedBuffer = Buffer.from(detachable);
  const detachedController = new AbortController();
  const detachedRead = readFileAsync(
    pipeClient,
    detachedBuffer,
    0n,
    detachedController.signal,
  );
  const detachedDeadline = Date.now() + 5000;
  while (!pipeClient.active && Date.now() < detachedDeadline) {
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  assert.equal(
    pipeClient.active,
    true,
    "detachment read did not enter pending I/O",
  );
  structuredClone(detachable, { transfer: [detachable] });
  assert.equal(detachedBuffer.length, 0);
  pipeServerSocket.write(Buffer.from([42]));
  await withTimeout(
    assert.rejects(detachedRead, /backing ArrayBuffer was detached or changed/),
    10000,
    "detached read did not settle",
    () => detachedController.abort(),
  );
  assert.equal(pipeClient.busy, false);
  console.log("[win32-e2e] detached read rejection passed");
} finally {
  if (!pipeClient.busy) {
    pipeClient.close();
  }
  pipeServerSocket.destroy();
  await new Promise((resolve) => pipeServer.close(resolve));
}
let closedRead;
assert.doesNotThrow(() => {
  closedRead = readFileAsync(pipeClient, Buffer.alloc(1), 0n);
});
await assert.rejects(closedRead, /closed Win32 resource/);

using apartment = enterRoApartment(1);
const activationFactory = DynWinRtValue.activationFactory(
  "Windows.Foundation.Uri",
);
assert.equal(typeof coIsHandlerConnected(activationFactory), "boolean");
activationFactory.release();
console.log("[win32-e2e] WinRT compatibility assertion passed");

// W9-7b: Live CreateProcessW with piped stdout redirection via STARTUPINFOW builder
{
  const pipeSec = createSecurityAttributes({
    securityDescriptor: null,
    inheritHandle: true,
  });
  const stdioPipe = createPipe(pipeSec, 0);
  assert.equal(stdioPipe.result, true);
  assert(stdioPipe.hReadPipe);
  assert(stdioPipe.hWritePipe);
  try {
    const redirectedStartup = createStartupInfoW({
      flags: 0x100, // STARTF_USESTDHANDLES
      showWindow: 0,
      title: "dynwinrt-w9-7b-pipe",
      stdOutput: stdioPipe.hWritePipe,
      stdError: stdioPipe.hWritePipe,
    });
    const redirectedProcInfo = createProcessInformation();
    const cmd = `"${process.env.ComSpec}" /d /c echo dynwinrt-w9-7b-stdout`;
    const spawned = createProcessW(
      null,
      cmd,
      null,
      null,
      true,
      0x08000000,
      null,
      redirectedStartup,
      redirectedProcInfo,
    );
    assert.equal(
      spawned.result,
      true,
      `Redirected CreateProcessW failed: ${spawned.lastError}`,
    );
    const proc = takeProcessInformationProcess(redirectedProcInfo);
    const thread = takeProcessInformationThread(redirectedProcInfo);
    assert(proc);
    assert(thread);
    try {
      const waitStatus = waitForSingleObject(proc, 10000);
      assert.equal(waitStatus.result, 0);
      const exitCode = getExitCodeProcess(proc);
      assert.equal(exitCode.result, true);
      assert.equal(exitCode.exitCode, 0);
      const outBuf = Buffer.alloc(256);
      const peek = peekNamedPipe(stdioPipe.hReadPipe, outBuf);
      assert.equal(peek.result, true);
      assert(peek.bytesRead > 0);
      const captured = outBuf.subarray(0, peek.bytesRead).toString("utf8");
      assert(
        captured.includes("dynwinrt-w9-7b-stdout"),
        `Unexpected redirected stdout: ${JSON.stringify(captured)}`,
      );
    } finally {
      thread.close();
      proc.close();
    }
    // Verify closing a borrowed handle retained by STARTUPINFOW fails closed before dispatch.
    stdioPipe.hWritePipe.close();
    const afterCloseProcInfo = createProcessInformation();
    assert.throws(
      () =>
        createProcessW(
          null,
          cmd,
          null,
          null,
          true,
          0x08000000,
          null,
          redirectedStartup,
          afterCloseProcInfo,
        ),
      /closed/i,
    );
  } finally {
    if (!stdioPipe.hWritePipe.closed) stdioPipe.hWritePipe.close();
    stdioPipe.hReadPipe.close();
  }
  console.log("[win32-e2e] CreateProcessW piped stdout redirection passed");
}

// W9-7b: Live DPAPI CryptProtectData -> CryptUnprotectData round-trip
{
  const plaintext = Buffer.from("dynwinrt-dpapi-secret-payload-w9-7b", "utf8");
  const entropy = Buffer.from("dynwinrt-entropy-salt", "utf8");
  const dataIn = createCryptIntegerBlob({ data: plaintext });
  const entropyBlob = createCryptIntegerBlob({ data: entropy });
  const cipherOut = createCryptIntegerBlob();
  const protectedCall = cryptProtectData(
    dataIn,
    "dynwinrt-dpapi-test",
    entropyBlob,
    null,
    0x1, // CRYPTPROTECT_UI_FORBIDDEN
    cipherOut,
  );
  assert.equal(
    protectedCall.result,
    true,
    `CryptProtectData failed: ${protectedCall.lastError}`,
  );
  const ciphertext = takeCryptIntegerBlobData(cipherOut);
  assert(Buffer.isBuffer(ciphertext) && ciphertext.length > 0);
  assert.equal(takeCryptIntegerBlobData(cipherOut), null);

  const cipherIn = createCryptIntegerBlob({ data: ciphertext });
  const plainOut = createCryptIntegerBlob();
  const unprotectedCall = cryptUnprotectData(
    cipherIn,
    entropyBlob,
    null,
    0x1,
    plainOut,
  );
  assert.equal(
    unprotectedCall.result,
    true,
    `CryptUnprotectData failed: ${unprotectedCall.lastError}`,
  );
  assert.equal(unprotectedCall.dataDescr, "dynwinrt-dpapi-test");
  const recovered = takeCryptIntegerBlobData(plainOut);
  assert(Buffer.isBuffer(recovered));
  assert.deepEqual(recovered, plaintext);
  assert.equal(takeCryptIntegerBlobData(plainOut), null);
  console.log("[win32-e2e] DPAPI CryptProtectData/CryptUnprotectData round-trip passed");
}

// W9-7b: Live SHGetKnownFolderPath & StringFromCLSID (FreeWith CoTaskMemFree PWSTR*)
{
  function guidToBuffer(guidStr) {
    const clean = guidStr.replace(/[{}]/g, "").split("-");
    const buf = Buffer.alloc(16);
    buf.writeUInt32LE(parseInt(clean[0], 16), 0);
    buf.writeUInt16LE(parseInt(clean[1], 16), 4);
    buf.writeUInt16LE(parseInt(clean[2], 16), 6);
    const tail = Buffer.from(clean[3] + clean[4], "hex");
    tail.copy(buf, 8);
    return buf;
  }
  const folderIdWindows = guidToBuffer("{F38BF404-1D43-42F2-9305-67DE0B28FC23}");
  const folderIdSystem = guidToBuffer("{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}");
  const winFolder = shGetKnownFolderPath(folderIdWindows, 0, null);
  assert.equal(winFolder.status, 0);
  assert.equal(typeof winFolder.path, "string");
  assert(existsSync(winFolder.path), `Expected existing Windows folder: ${winFolder.path}`);
  if (process.env.SystemRoot) {
    assert.equal(
      winFolder.path.toLowerCase(),
      process.env.SystemRoot.toLowerCase(),
    );
  }
  const sysFolder = shGetKnownFolderPath(folderIdSystem, 0, null);
  assert.equal(sysFolder.status, 0);
  assert.equal(typeof sysFolder.path, "string");
  assert(existsSync(sysFolder.path), `Expected existing System32 folder: ${sysFolder.path}`);

  const clsidCall = stringFromCLSID(folderIdWindows);
  assert.equal(clsidCall.status, 0);
  assert.equal(clsidCall.value, "{F38BF404-1D43-42F2-9305-67DE0B28FC23}");

  // Well-known Everyone SID (S-1-1-0): Revision=1, SubAuthorityCount=1, Authority=1 (World), SubAuth[0]=0
  const everyoneSid = Buffer.from([
    0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00,
  ]);
  const sidCall = convertSidToStringSidW(everyoneSid);
  assert.equal(sidCall.result, true);
  assert.equal(sidCall.stringSid, "S-1-1-0");
  console.log(
    `[win32-e2e] SHGetKnownFolderPath (${winFolder.path}, ${sysFolder.path}), StringFromCLSID, and ConvertSidToStringSidW (S-1-1-0) passed`,
  );
}

// W9-7b: SHELLEXECUTEINFOW/A fMask allowlist fails closed before dispatch
{
  const validWide = createShellExecuteInfoW({
    mask: 0x40 | 0x400 | 0x4000, // SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI | SEE_MASK_UNICODE
    verb: "open",
    file: "cmd.exe",
    show: 0,
  });
  assert(validWide);
  const validAnsi = createShellExecuteInfoA({
    mask: 0x40 | 0x400, // SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI
    verb: "open",
    file: "cmd.exe",
    show: 0,
  });
  assert(validAnsi);
  assert.throws(
    () => createShellExecuteInfoA({ mask: 0x4000 }), // SEE_MASK_UNICODE disallowed on ANSI
    RangeError,
  );
  for (const badMask of [
    0x00000001, // SEE_MASK_CLASSNAME
    0x00000003, // SEE_MASK_CLASSKEY
    0x00000004, // SEE_MASK_IDLIST
    0x0000000c, // SEE_MASK_INVOKEIDLIST
    0x00000010, // SEE_MASK_ICON
    0x00000020, // SEE_MASK_HOTKEY
    0x00200000, // SEE_MASK_HMONITOR
    0x08000000, // SEE_MASK_FLAG_HINST_IS_SITE
    0x80000000,
    -1,
  ]) {
    assert.throws(
      () => createShellExecuteInfoW({ mask: badMask }),
      RangeError,
      `Expected createShellExecuteInfoW({ mask: ${badMask} }) to fail closed`,
    );
  }
  let maskReads = 0;
  const singleReadStruct = createShellExecuteInfoW({
    get mask() {
      maskReads += 1;
      return maskReads === 1 ? 0 : 0x00000004; // SEE_MASK_IDLIST on 2nd read if TOCTOU existed
    },
  });
  assert(singleReadStruct);
  assert.equal(maskReads, 1);
  console.log("[win32-e2e] SHELLEXECUTEINFOW/A fMask allowlist enforcement passed");
}

console.log("PASS");
