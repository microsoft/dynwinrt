// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from "node:assert/strict";
import { watchDiagnostics } from "../runtime_diagnostics.cjs";
import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  DynWin32MessageWindow, hiword, loadIconFromFile, loword, signedHiword, signedLoword,
} from "../../../../bindings/js/dist/win32.js";
import {
  createNotifyIconDataW, NOTIFYICON_VERSION_4, shell_NotifyIconW,
} from "../../e2e_generated/win32/win32/windows/win32/ui/shell/Apis.js";
import {
  NOTIFY_ICON_MESSAGE as NIM, NOTIFY_ICON_DATA_FLAGS as NIF,
  NOTIFY_ICON_INFOTIP_FLAGS as NIIF, NOTIFY_ICON_STATE as NIS,
} from "../../e2e_generated/win32/win32/windows/win32/ui/shell/index.mjs";
import {
  appendMenuW, copyIcon, createPopupMenu, createWindowExW, destroyIcon, destroyMenu, destroyWindow,
  findWindowW, IDI_APPLICATION, isMenu, loadIconW, setMenu,
} from "../../e2e_generated/win32/win32/windows/win32/ui/windows-and-messaging/Apis.js";

using diagnostics = watchDiagnostics("win32");

// A taskbar window can exist even when Explorer refuses notification icons.
// Use a separate native window and layout, independent of the generated calls.
function probeTray() {
  const script = String.raw`
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class TrayProbe {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    public struct NOTIFYICONDATAW {
        public uint cbSize;
        public IntPtr hWnd;
        public uint uID, uFlags, uCallbackMessage;
        public IntPtr hIcon;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string szTip;
        public uint dwState, dwStateMask;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)] public string szInfo;
        public uint uVersion;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 64)] public string szInfoTitle;
        public uint dwInfoFlags;
        public Guid guidItem;
        public IntPtr hBalloonIcon;
    }
    [DllImport("user32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    static extern IntPtr CreateWindowExW(uint ex, string cls, string title, uint style,
        int x, int y, int w, int h, IntPtr parent, IntPtr menu, IntPtr instance, IntPtr param);
    [DllImport("user32.dll")] static extern bool DestroyWindow(IntPtr hwnd);
    [DllImport("shell32.dll", ExactSpelling = true, SetLastError = true)]
    static extern bool Shell_NotifyIconW(uint message, ref NOTIFYICONDATAW data);

    public static void Run() {
        var data = new NOTIFYICONDATAW { uID = 2, uFlags = 4, szTip = "probe" };
        data.cbSize = (uint)Marshal.SizeOf(data);
        if (data.cbSize != (IntPtr.Size == 8 ? 976 : 956)) throw new Exception("Unexpected tray layout");
        data.hWnd = CreateWindowExW(0, "STATIC", null, 0, 0, 0, 1, 1,
            IntPtr.Zero, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero);
        if (data.hWnd == IntPtr.Zero) throw new System.ComponentModel.Win32Exception();
        try {
            bool added = Shell_NotifyIconW(0, ref data);
            int error = Marshal.GetLastWin32Error();
            if (added && !Shell_NotifyIconW(2, ref data)) throw new System.ComponentModel.Win32Exception();
            Console.WriteLine("{0} {1} {2}", added, error, data.cbSize);
        } finally {
            if (!DestroyWindow(data.hWnd)) throw new Exception("DestroyWindow failed");
        }
    }
}
'@
[TrayProbe]::Run()
`;
  const result = execFileSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", script],
    { encoding: "utf8", timeout: 30000 }).trim();
  assert.match(result, /^(True|False) -?\d+ (976|956)$/);
  const [added, lastError, cbSize] = result.split(" ");
  console.log(`[win32] native probeOk=${added} lastError=${lastError} cbSize=${cbSize}`);
  return added === "True";
}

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
  assert.ok(destroyIcon(copyIcon(stock).result).result);
  const dir = mkdtempSync(join(tmpdir(), "dynwinrt-icon-"));
  try {
    const path = join(dir, "test.ico");
    // ICONDIR, one entry, a 1x1 BGRA DIB and its padded AND mask.
    writeFileSync(path, Buffer.from(
      "00000100010001010000010020003000000016000000" +
      "280000000100000002000000010020000000000004000000000000000000000000000000000000000080ffff00000000", "hex"));
    icon = loadIconFromFile(path);
  } finally {
    rmSync(dir, { recursive: true });
  }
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
    ...identity, uFlags: NIF.NIF_MESSAGE | NIF.NIF_ICON | NIF.NIF_TIP,
    dwStateMask: NIS.NIS_HIDDEN, dwInfoFlags: NIIF.NIIF_INFO,
    uCallbackMessage: callback, hIcon: icon, szTip: "dynwinrt tray test",
  });
  const desktop = Boolean(findWindowW("Shell_TrayWnd", null).result);
  const probeOk = desktop && probeTray();
  console.log(`[win32] projected length=${nid.length} cbSize=${nid.getField("cbSize")}`);
  let added = false;
  try {
    added = shell_NotifyIconW(NIM.NIM_ADD, nid);
    const modified = shell_NotifyIconW(NIM.NIM_MODIFY, createNotifyIconDataW({
      ...identity, uFlags: 4, szTip: "dynwinrt updated",
    }));
    const versioned = shell_NotifyIconW(NIM.NIM_SETVERSION, createNotifyIconDataW({
      ...identity, uVersion: NOTIFYICON_VERSION_4,
    }));
    console.log(`[win32] added=${added} modified=${modified} versioned=${versioned}`);
    if (probeOk) assert.deepEqual([added, modified, versioned], [true, true, true]);
    win.postMessage(callback, 42n, -7n);
    const timer = setTimeout(() => deliver(null), 5000);
    try {
      const event = await delivered;
      assert.deepEqual(event, { hwnd: win.hwnd, message: callback, wParam: 42n, lParam: -7n });
      assert.deepEqual([loword(event.wParam), hiword(event.wParam), signedLoword(event.lParam), signedHiword(event.lParam)], [42, 0, -7, -1]);
    } finally {
      clearTimeout(timer);
    }
  } finally {
    const deleted = shell_NotifyIconW(NIM.NIM_DELETE, nid);
    if (probeOk && added) assert.equal(deleted, true);
  }
  assert.ok(isMenu(menu));
  await assert.rejects(win.trackPopupMenu(icon, 0, 0));
  await assert.rejects(win.trackPopupMenu(menu, 0, 0, 1));
  const command = win.trackPopupMenu(menu, 10, 10);
  try {
    assert.throws(() => menu.close());
    await assert.rejects(win.trackPopupMenu(menu, 0, 0));
    await new Promise((resolve) => setTimeout(resolve, 100));
  } finally {
    win.close();
  }
  assert.equal(await command, 0);
  assert.ok(destroyMenu(menu).result);
  assert.ok(menu.closed);
  assert.ok(destroyIcon(icon).result);
  assert.ok(icon.closed);
  assert.throws(() => shell_NotifyIconW(NIM.NIM_MODIFY, nid), /closed/i);
  console.log(`[win32] tray lifecycle passed (Explorer tray: ${desktop})`);
} finally {
  try { win.close(); } finally {
    try { icon?.close(); } finally { menu?.close(); }
  }
}
