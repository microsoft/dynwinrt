// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import { Windows_Win32_System_SystemInformation as system } from "../e2e_generated/win32/win32/index.mjs";
import { getSystemTime, getTickCount64 } from "../e2e_generated/win32/win32/windows/win32/system/system-information/index.mjs";

getSystemTime(system.createSYSTEMTIME());
const ticks: bigint = getTickCount64();
// @ts-expect-error GetSystemTime requires writable SYSTEMTIME storage.
getSystemTime(ticks);
// @ts-expect-error The root facade must preserve the 64-bit result.
const truncated: number = system.getTickCount64();
