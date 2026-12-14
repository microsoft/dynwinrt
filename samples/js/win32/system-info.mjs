// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import {
  createSYSTEMTIME,
  getSystemTime,
  getTickCount64,
} from "./generated/win32/windows/win32/system/system-information/index.mjs";

const uptimeMilliseconds = getTickCount64();

const systemTime = createSYSTEMTIME();
getSystemTime(systemTime);
const utc = new Date(Date.UTC(
  systemTime.wYear,
  systemTime.wMonth - 1,
  systemTime.wDay,
  systemTime.wHour,
  systemTime.wMinute,
  systemTime.wSecond,
  systemTime.wMilliseconds,
));

console.log(`Windows uptime: ${uptimeMilliseconds} ms`);
console.log(`System UTC time: ${utc.toISOString()}`);
