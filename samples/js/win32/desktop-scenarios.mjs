// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from "node:assert/strict";
import { existsSync } from "node:fs";

import {
  HANDLE_FLAGS,
  setHandleInformation,
} from "./generated/win32/windows/win32/foundation/index.mjs";
import {
  CRYPTPROTECT_UI_FORBIDDEN,
  createCryptIntegerBlob,
  cryptProtectData,
  cryptUnprotectData,
  takeCryptIntegerBlobData,
} from "./generated/win32/windows/win32/security/cryptography/index.mjs";
import {
  createPipe,
  createSecurityAttributes,
  peekNamedPipe,
} from "./generated/win32/windows/win32/system/pipes/index.mjs";
import {
  PROCESS_CREATION_FLAGS,
  WAIT_EVENT,
  createProcessInformation,
  createProcessW,
  createStartupInfoW,
  getExitCodeProcess,
  takeProcessInformationProcess,
  takeProcessInformationThread,
  waitForSingleObject,
} from "./generated/win32/windows/win32/system/threading/index.mjs";
import { shGetKnownFolderPath } from "./generated/win32/windows/win32/ui/shell/index.mjs";

const STARTF_USESTDHANDLES = 0x100;
const FOLDERID_PROFILE = "{5E6C858F-0E22-4760-9AFE-EA3317B67173}";
const FOLDERID_DESKTOP = "{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}";

/** @param {string} guidText */
function guidToBuffer(guidText) {
  const parts = guidText.replace(/[{}]/g, "").split("-");
  const buffer = Buffer.alloc(16);
  buffer.writeUInt32LE(parseInt(parts[0], 16), 0);
  buffer.writeUInt16LE(parseInt(parts[1], 16), 4);
  buffer.writeUInt16LE(parseInt(parts[2], 16), 6);
  Buffer.from(parts[3] + parts[4], "hex").copy(buffer, 8);
  return buffer;
}

// 1. DPAPI round-trip (CryptProtectData / CryptUnprotectData)
{
  const plaintext = Buffer.from("dynwinrt-win32-js-dpapi-secret", "utf8");
  const entropy = Buffer.from("dynwinrt-sample-entropy", "utf8");
  const dataIn = createCryptIntegerBlob({ data: plaintext });
  const entropyBlob = createCryptIntegerBlob({ data: entropy });
  const cipherOut = createCryptIntegerBlob();

  const protectedCall = cryptProtectData(
    dataIn,
    "dynwinrt-js-sample",
    entropyBlob,
    null,
    CRYPTPROTECT_UI_FORBIDDEN,
    cipherOut,
  );
  if (!protectedCall.result) {
    throw new Error(`CryptProtectData failed with error ${protectedCall.lastError}`);
  }

  const ciphertext = takeCryptIntegerBlobData(cipherOut);
  assert(Buffer.isBuffer(ciphertext) && ciphertext.length > 0);
  assert.equal(takeCryptIntegerBlobData(cipherOut), null);

  const cipherIn = createCryptIntegerBlob({ data: ciphertext });
  const plainOut = createCryptIntegerBlob();
  const unprotectedCall = cryptUnprotectData(
    cipherIn,
    entropyBlob,
    null,
    CRYPTPROTECT_UI_FORBIDDEN,
    plainOut,
  );
  if (!unprotectedCall.result) {
    throw new Error(`CryptUnprotectData failed with error ${unprotectedCall.lastError}`);
  }

  const recovered = takeCryptIntegerBlobData(plainOut);
  assert(Buffer.isBuffer(recovered));
  assert.deepEqual(recovered, plaintext);
  assert.equal(unprotectedCall.dataDescr, "dynwinrt-js-sample");
  console.log(
    `DPAPI round-trip: protected ${ciphertext.length} bytes, recovered "${recovered.toString("utf8")}"`,
  );
}

// 2. Piped child process stdout redirection (CreatePipe + SetHandleInformation + STARTUPINFOW borrow lease + CreateProcessW)
{
  const inheritable = createSecurityAttributes({
    securityDescriptor: null,
    inheritHandle: true,
  });
  const stdinPipe = createPipe(inheritable, 0);
  if (!stdinPipe.result || !stdinPipe.hReadPipe || !stdinPipe.hWritePipe) {
    throw new Error(`CreatePipe(stdin) failed with error ${stdinPipe.lastError}`);
  }

  // Deterministic try/finally cleanup works on Node.js 18+; DynWin32Resource
  // also implements [Symbol.dispose]() for `using` in TypeScript / Node.js 24+.
  try {
    const stdoutPipe = createPipe(inheritable, 0);
    if (!stdoutPipe.result || !stdoutPipe.hReadPipe || !stdoutPipe.hWritePipe) {
      throw new Error(`CreatePipe(stdout) failed with error ${stdoutPipe.lastError}`);
    }

    try {
      // Keep the parent's pipe ends non-inheritable and close stdin's write end
      // so a child reading standard input immediately receives clean EOF.
      const clearStdoutRead = setHandleInformation(
        stdoutPipe.hReadPipe,
        HANDLE_FLAGS.HANDLE_FLAG_INHERIT,
        0,
      );
      if (!clearStdoutRead.result) {
        throw new Error(
          `SetHandleInformation(stdout read) failed with error ${clearStdoutRead.lastError}`,
        );
      }
      const clearStdinWrite = setHandleInformation(
        stdinPipe.hWritePipe,
        HANDLE_FLAGS.HANDLE_FLAG_INHERIT,
        0,
      );
      if (!clearStdinWrite.result) {
        throw new Error(
          `SetHandleInformation(stdin write) failed with error ${clearStdinWrite.lastError}`,
        );
      }
      stdinPipe.hWritePipe.close();

      const startupInfo = createStartupInfoW({
        flags: STARTF_USESTDHANDLES,
        showWindow: 0,
        title: "dynwinrt-win32-js-pipe",
        stdInput: stdinPipe.hReadPipe,
        stdOutput: stdoutPipe.hWritePipe,
        stdError: stdoutPipe.hWritePipe,
      });
      const processInfo = createProcessInformation();
      const comspec = process.env.ComSpec || "cmd.exe";
      const command = `"${comspec}" /d /c echo dynwinrt-win32-js`;

      // Note: bInheritHandles = true inherits every inheritable handle in the
      // process. A production host requiring an explicit handle allowlist would
      // use PROC_THREAD_ATTRIBUTE_HANDLE_LIST with STARTUPINFOEXW.
      const spawned = createProcessW(
        null,
        command,
        null,
        null,
        true,
        PROCESS_CREATION_FLAGS.CREATE_NO_WINDOW,
        null,
        startupInfo,
        processInfo,
      );
      if (!spawned.result) {
        throw new Error(`CreateProcessW failed with error ${spawned.lastError}`);
      }

      // Close the parent's copies of the child-inherited pipe ends now that spawn succeeded.
      stdinPipe.hReadPipe.close();
      stdoutPipe.hWritePipe.close();

      const childProcess = takeProcessInformationProcess(processInfo);
      const childThread = takeProcessInformationThread(processInfo);
      assert(childProcess && childThread);

      try {
        const waited = waitForSingleObject(childProcess, 10000);
        assert.equal(waited.result, WAIT_EVENT.WAIT_OBJECT_0);

        const exitStatus = getExitCodeProcess(childProcess);
        assert.equal(exitStatus.result, true);
        assert.equal(exitStatus.exitCode, 0);

        const output = Buffer.alloc(256);
        const peek = peekNamedPipe(stdoutPipe.hReadPipe, output);
        if (!peek.result || peek.bytesRead <= 0) {
          throw new Error(`PeekNamedPipe failed with error ${peek.lastError}`);
        }
        const captured = output.subarray(0, peek.bytesRead).toString("utf8").trim();
        assert.equal(captured, "dynwinrt-win32-js");
        console.log(`Piped child stdout: ${captured}`);
      } finally {
        childThread.close();
        childProcess.close();
      }
    } finally {
      stdoutPipe.hWritePipe.close();
      stdoutPipe.hReadPipe.close();
    }
  } finally {
    stdinPipe.hWritePipe.close();
    stdinPipe.hReadPipe.close();
  }
}

// 3. FreeWith-owned known folder path (SHGetKnownFolderPath -> decoded and CoTaskMemFree'd)
{
  const profile = shGetKnownFolderPath(guidToBuffer(FOLDERID_PROFILE), 0, null);
  if (profile.status !== 0 || typeof profile.path !== "string") {
    throw new Error(`SHGetKnownFolderPath(Profile) failed with HRESULT ${profile.status}`);
  }
  assert(existsSync(profile.path), `Expected profile folder to exist: ${profile.path}`);
  console.log(`Known folder (Profile): ${profile.path}`);

  const desktop = shGetKnownFolderPath(guidToBuffer(FOLDERID_DESKTOP), 0, null);
  if (desktop.status === 0 && typeof desktop.path === "string") {
    console.log(`Known folder (Desktop): ${desktop.path}`);
  }
}
