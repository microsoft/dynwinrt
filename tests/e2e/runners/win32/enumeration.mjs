// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from "node:assert/strict";
import * as ui from "../../e2e_generated/win32/win32/windows/win32/ui/windows-and-messaging/Apis.js";
import * as gdi from "../../e2e_generated/win32/win32/windows/win32/graphics/gdi/Apis.js";
import { getCurrentThreadId } from "../../e2e_generated/win32/win32/windows/win32/system/threading/Apis.js";

const title = "dynwinrt snapshot";
const parent = ui.createWindowExW(0, "STATIC", title, 0, 0, 0, 16, 16, null, null, null).result;
assert.ok(parent);
try {
  const child = ui.createWindowExW(0, "STATIC", null, 0x40000000, 0, 0, 4, 4, parent, 42, null).result;
  assert.ok(child);
  const hwnd = ui.enumWindows().find(h => h === parent);
  assert.ok(hwnd);
  const text = Buffer.alloc(256);
  const read = fn => text.toString("utf16le", 0, fn(hwnd, text).result * 2);
  assert.equal(read(ui.getWindowTextW), title);
  assert.equal(read(ui.getClassNameW).toUpperCase(), "STATIC");
  assert.ok(ui.getWindowRect(hwnd, new ui.RECT()).result);
  assert.ok(ui.enumChildWindows(null).includes(hwnd));
  assert.ok(ui.enumChildWindows(hwnd).includes(child));
  assert.deepEqual(ui.enumChildWindows(child), []);
  assert.ok(ui.enumThreadWindows(getCurrentThreadId()).includes(hwnd));
} finally {
  assert.ok(ui.destroyWindow(parent).result);
}

const monitors = gdi.enumDisplayMonitors(null, null);
assert.ok(monitors.length);
const bounds = r => [r.left, r.top, r.right, r.bottom];
for (const { monitor, rect } of monitors) {
  assert.ok(rect instanceof gdi.RECT && rect.right > rect.left && rect.bottom > rect.top);
  const info = new gdi.MONITORINFO({ cbSize: gdi.MONITORINFO.byteSize });
  assert.ok(gdi.getMonitorInfoW(monitor, info));
  assert.deepEqual(bounds(rect), bounds(info.rcMonitor));
  assert.ok(gdi.enumDisplayMonitors(null, rect).some(m => m.monitor === monitor));
}
assert.deepEqual(gdi.enumDisplayMonitors(null, new gdi.RECT()), []);
const dc = gdi.getDC(null);
assert.ok(dc);
try {
  assert.ok(gdi.enumDisplayMonitors(dc, null).length);
} finally {
  assert.ok(gdi.releaseDC(null, dc));
}
