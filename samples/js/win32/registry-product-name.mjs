// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import { DynWin32Resource } from "@microsoft/dynwinrt/win32";
import {
  HKEY_LOCAL_MACHINE,
  REG_SAM_FLAGS,
  WIN32_ERROR,
  regOpenKeyEx,
  regQueryValueEx,
} from "./generated/win32/windows/win32/system/registry/index.mjs";

const opened = regOpenKeyEx(
  HKEY_LOCAL_MACHINE,
  "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion",
  0,
  REG_SAM_FLAGS.KEY_READ,
);
if (
  opened.status !== WIN32_ERROR.ERROR_SUCCESS ||
  !(opened.key instanceof DynWin32Resource)
) {
  throw new Error(`RegOpenKeyEx failed with status ${opened.status}`);
}

// Use try/finally for Node.js 18+ compatibility. DynWin32Resource also
// implements [Symbol.dispose]() for `using` in TypeScript and Node.js 24+.
try {
  const probe = regQueryValueEx(opened.key, "ProductName", null);
  if (probe.status !== WIN32_ERROR.ERROR_SUCCESS || probe.dataSize === null) {
    throw new Error(`RegQueryValueEx size query failed with status ${probe.status}`);
  }

  const data = Buffer.alloc(probe.dataSize);
  const result = regQueryValueEx(opened.key, "ProductName", data);
  if (result.status !== WIN32_ERROR.ERROR_SUCCESS || result.dataSize === null) {
    throw new Error(`RegQueryValueEx failed with status ${result.status}`);
  }

  let byteLength = result.dataSize;
  if (byteLength >= 2 && data.readUInt16LE(byteLength - 2) === 0) {
    byteLength -= 2;
  }
  console.log(data.toString("utf16le", 0, byteLength));
} finally {
  opened.key.close();
}
