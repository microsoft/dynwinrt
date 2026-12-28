// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.
//
// Regression for Electron's BrowserWindow.getNativeWindowHandle() shape:
// generated HWND inputs accept an exact pointer-width Buffer and decode its
// contents as the handle value. Other Buffer-backed pointers retain address
// semantics.

import { TaskbarList } from '../../e2e_generated/com/shell/com/windows/win32/ui/shell/TaskbarList.js';
import { TBPFLAG } from '../../e2e_generated/com/shell/com/windows/win32/ui/shell/TBPFLAG.js';
import { acquireHwndBigInt } from './hwnd.mjs';
import { watchDiagnostics } from '../runtime_diagnostics.cjs';
import { enterRoApartment } from '../../../../bindings/js/dist/winrt.js';

using diagnostics = watchDiagnostics('com');
using apartment = enterRoApartment(1);

function fail(msg) {
    throw new Error(`[e2e] FAIL: ${msg}`);
}

console.log('[e2e] step 1: acquiring a process-owned HWND');
const hwnd = acquireHwndBigInt();
console.log(`[e2e]   HWND → 0x${hwnd.toString(16)}`);

console.log('[e2e] step 2: simulating Electron getNativeWindowHandle() Buffer');
const pointerWidth = process.arch === 'ia32' ? 4 : 8;
const electronHandleBuffer = Buffer.alloc(pointerWidth);
if (pointerWidth === 8) {
    electronHandleBuffer.writeBigUInt64LE(hwnd, 0);
} else {
    electronHandleBuffer.writeUInt32LE(Number(hwnd), 0);
}

console.log('[e2e] step 3: creating ITaskbarList3');
let taskbar;
try {
    taskbar = new TaskbarList();
    taskbar.hrInit();
} catch (e) {
    fail(`ITaskbarList3 activation/HrInit threw: ${e && e.message ? e.message : e}`);
}

console.log('[e2e] step 4: passing Electron-style HWND Buffer directly');
try {
    taskbar.setProgressState(electronHandleBuffer, TBPFLAG.TBPF_NORMAL);
    taskbar.markFullscreenWindow(electronHandleBuffer, false);
    taskbar.setProgressState(electronHandleBuffer, TBPFLAG.TBPF_NOPROGRESS);
} catch (e) {
    fail(`Electron HWND Buffer pattern threw: ${e && e.message ? e.message : e}`);
}

taskbar.release();
console.log('PASS');
