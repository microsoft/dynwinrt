// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from "node:assert/strict";
import { DynWin32MessageWindow } from "../../../../bindings/js/dist/win32.js";
import {
  createNotifyIconDataW, NOTIFYICON_VERSION_4, shell_NotifyIconW,
} from "../../e2e_generated/win32/win32/windows/win32/ui/shell/Apis.js";
import { NOTIFY_ICON_MESSAGE as NIM } from "../../e2e_generated/win32/win32/windows/win32/ui/shell/NOTIFY_ICON_MESSAGE.js";
import {
  appendMenuW, copyIcon, createPopupMenu, createWindowExW, destroyMenu, destroyWindow,
  findWindowW, IDI_APPLICATION, isMenu, loadIconW, setMenu,
} from "../../e2e_generated/win32/win32/windows/win32/ui/windows-and-messaging/Apis.js";

const callback = 0x8001;
let deliver;
const delivered = new Promise((resolve) => { deliver = resolve; });
const win = new DynWin32MessageWindow((event) => {
  if (event.message === callback && event.lParam === -7n) deliver(event);
});
let icon, menu;
try {
  win.subscribe(callback);
  win.subscribe(win.registerWindowMessage("TaskbarCreated"));
  const stock = loadIconW(null, `#${IDI_APPLICATION}`).result;
  assert.ok(stock);
  icon = copyIcon(stock).result;
  assert.ok(icon);
  menu = createPopupMenu().result;
  assert.ok(menu);
  const createWindow = (hMenu) => createWindowExW(0, "STATIC", null, 0, 0, 0, 1, 1, null, hMenu, null).result;
  assert.throws(() => createWindow(menu), /resource cleanup kind/);
  const hwnd = createWindow(null);
  assert.ok(hwnd);
  try {
    assert.throws(() => setMenu(hwnd, menu), /resource cleanup kind/);
    assert.ok(setMenu(hwnd, null).result);
    const child = createWindowExW(0, "STATIC", null, 0x40000000, 0, 0, 1, 1, hwnd, 42, null);
    assert.ok(child.result);
  } finally {
    assert.ok(destroyWindow(hwnd).result);
  }
  assert.ok(isMenu(menu));
  assert.ok(appendMenuW(menu, 0, 1n, "Exit").result);
  const identity = { hWnd: win.hwnd, uID: 1 };
  assert.throws(() => createNotifyIconDataW(), /null/);
  assert.throws(() => createNotifyIconDataW({ ...identity, uFlags: 0x100 }), /unsupported flag bits/);
  assert.throws(() => createNotifyIconDataW({ ...identity, hIcon: menu }), /cleanup/);
  for (const [key, capacity] of [["szTip", 128], ["szInfo", 256], ["szInfoTitle", 64]]) {
    const text = "x".repeat(capacity - 1);
    assert.equal(createNotifyIconDataW({ ...identity, [key]: text }).readUtf16Field(key), text);
    assert.throws(() => createNotifyIconDataW({ ...identity, [key]: text.slice(1) + "\u{1f600}" }), /fit/);
    assert.throws(() => createNotifyIconDataW({ ...identity, [key]: "a\0b" }), /NUL/);
  }
  const guidItem = "12345678-1234-5678-9abc-def012345678";
  const probe = createNotifyIconDataW({
    ...identity, uFlags: 0xff, hIcon: null, hBalloonIcon: stock, guidItem, uVersion: 4,
  });
  assert.equal(probe.getField("cbSize"), probe.length);
  assert.equal(probe.getField("Anonymous"), 4);
  assert.equal(probe.getField("guidItem").toLowerCase(), guidItem);
  const nid = createNotifyIconDataW({
    ...identity, uFlags: 7, uCallbackMessage: callback, hIcon: icon, szTip: "dynwinrt tray test",
  });
  const desktop = Boolean(findWindowW("Shell_TrayWnd", null).result);
  let added = false;
  try {
    added = shell_NotifyIconW(NIM.NIM_ADD, nid);
    const modified = shell_NotifyIconW(NIM.NIM_MODIFY, createNotifyIconDataW({
      ...identity, uFlags: 4, szTip: "dynwinrt updated",
    }));
    const versioned = shell_NotifyIconW(NIM.NIM_SETVERSION, createNotifyIconDataW({
      ...identity, uVersion: NOTIFYICON_VERSION_4,
    }));
    if (desktop) assert.deepEqual([added, modified, versioned], [true, true, true]);
    win.postMessage(callback, 42n, -7n);
    const timer = setTimeout(() => deliver(null), 5000);
    try {
      assert.deepEqual(await delivered, { hwnd: win.hwnd, message: callback, wParam: 42n, lParam: -7n });
    } finally {
      clearTimeout(timer);
    }
  } finally {
    const deleted = shell_NotifyIconW(NIM.NIM_DELETE, nid);
    if (desktop && added) assert.equal(deleted, true);
  }
  assert.ok(isMenu(menu));
  assert.ok(destroyMenu(menu).result);
  assert.ok(menu.closed);
  icon.close();
  assert.throws(() => shell_NotifyIconW(NIM.NIM_MODIFY, nid), /closed/i);
  console.log(`[win32] tray lifecycle passed (Explorer tray: ${desktop})`);
} finally {
  try { menu?.close(); } finally {
    try { icon?.close(); } finally { win.close(); }
  }
}
