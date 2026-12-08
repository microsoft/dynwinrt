// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.
//
// Classic-COM/interop E2E helper to obtain a process-owned Win32 HWND
// using production runtime exports (without shipping test hooks in production).
//
// Interop APIs like `IDataTransferManagerInterop::GetForWindow` and
// `ISystemMediaTransportControlsInterop::GetForWindow` require an HWND
// that is OWNED BY THE CALLING PROCESS (they return E_ACCESSDENIED for
// desktop / shell / cross-process HWNDs). This helper binds
// `user32.dll!CreateWindowExW` + `DestroyWindow` via `@microsoft/dynwinrt/win32/unsafe`
// to create a hidden `WS_POPUP` window using the pre-registered `STATIC` class
// and destroys it cleanly on process exit.

import { DynWin32, DynWin32Function } from '../../../../bindings/js/dist/win32-unsafe.js';
import { roInitialize } from '../../../../bindings/js/dist/winrt.js';

roInitialize(1);

const WS_POPUP = 0x80000000;
let cachedHwnd = 0n;

const createWindowExW = DynWin32Function.bind({
    dll: 'user32.dll',
    entryPoint: 'CreateWindowExW',
    parameters: [
        { type: 'u32', direction: 'in' },
        { type: 'pointer', direction: 'in' },
        { type: 'pointer', direction: 'in' },
        { type: 'u32', direction: 'in' },
        { type: 'i32', direction: 'in' },
        { type: 'i32', direction: 'in' },
        { type: 'i32', direction: 'in' },
        { type: 'i32', direction: 'in' },
        { type: 'pointer', direction: 'in', nullable: true },
        { type: 'pointer', direction: 'in', nullable: true },
        { type: 'pointer', direction: 'in', nullable: true },
        { type: 'pointer', direction: 'in', nullable: true },
    ],
    returnType: 'handle',
    captureLastError: true,
});

const destroyWindow = DynWin32Function.bind({
    dll: 'user32.dll',
    entryPoint: 'DestroyWindow',
    parameters: [{ type: 'handle', direction: 'in' }],
    returnType: 'i32',
});

/**
 * Return a valid Win32 HWND owned by the current process, as a bigint.
 * Throws if window creation fails.
 */
export function acquireHwndBigInt() {
    if (cachedHwnd !== 0n) {
        return cachedHwnd;
    }
    const result = createWindowExW.invoke([
        DynWin32.u32(0),
        DynWin32.wideString('STATIC'),
        DynWin32.wideString('dynwinrt-e2e-hwnd'),
        DynWin32.u32(WS_POPUP),
        DynWin32.i32(0),
        DynWin32.i32(0),
        DynWin32.i32(1),
        DynWin32.i32(1),
        DynWin32.nullPointer(),
        DynWin32.nullPointer(),
        DynWin32.nullPointer(),
        DynWin32.nullPointer(),
    ]);
    const n = DynWin32.toBigint(result.returnValue);
    if (n === 0n) {
        throw new Error(`acquireHwndBigInt: CreateWindowExW failed (lastError=${result.lastError})`);
    }
    cachedHwnd = n;
    process.once('exit', () => {
        if (cachedHwnd !== 0n) {
            const handle = cachedHwnd;
            cachedHwnd = 0n;
            try {
                destroyWindow.invoke([DynWin32.handle(handle)]);
            } catch {
                // Best-effort cleanup on process exit.
            }
        }
    });
    return n;
}
