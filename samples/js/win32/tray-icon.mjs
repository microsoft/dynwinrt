// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import { DynWin32MessageWindow } from "@microsoft/dynwinrt/win32";

import {
  NIN_BALLOONHIDE,
  NIN_BALLOONSHOW,
  NIN_BALLOONTIMEOUT,
  NIN_BALLOONUSERCLICK,
  NIN_SELECT,
  NOTIFY_ICON_MESSAGE as NIM,
  NOTIFYICON_VERSION_4,
  createNotifyIconDataW,
  shell_NotifyIconW,
} from "./generated/win32/windows/win32/ui/shell/index.mjs";
import {
  IDI_INFORMATION,
  MENU_ITEM_FLAGS,
  WM_APP,
  WM_CONTEXTMENU,
  WM_LBUTTONDBLCLK,
  WM_LBUTTONUP,
  WM_RBUTTONUP,
  appendMenuW,
  copyIcon,
  createPopupMenu,
  destroyMenu,
  loadIconW,
} from "./generated/win32/windows/win32/ui/windows-and-messaging/index.mjs";

const CALLBACK = WM_APP + 1;
const NIF_MESSAGE = 1, NIF_ICON = 2, NIF_TIP = 4, NIF_INFO = 0x10, NIF_SHOWTIP = 0x80;
const NIIF_INFO = 1;
const events = new Map([
  [NIN_SELECT, "NIN_SELECT"],
  [NIN_SELECT | 1, "NIN_KEYSELECT"],
  [WM_CONTEXTMENU, "WM_CONTEXTMENU"],
  [WM_LBUTTONDBLCLK, "WM_LBUTTONDBLCLK"],
  [WM_LBUTTONUP, "WM_LBUTTONUP"],
  [WM_RBUTTONUP, "WM_RBUTTONUP"],
  [NIN_BALLOONSHOW, "NIN_BALLOONSHOW"],
  [NIN_BALLOONHIDE, "NIN_BALLOONHIDE"],
  [NIN_BALLOONTIMEOUT, "NIN_BALLOONTIMEOUT"],
  [NIN_BALLOONUSERCLICK, "NIN_BALLOONUSERCLICK"],
]);

function check(api, { result, lastError }) {
  if (!result) throw new Error(`${api} failed with error ${lastError}`);
  return result;
}

// TrackPopupMenu needs an owner window on the calling thread, not the helper's HWND.
function demoPopupMenu() {
  const menu = check("CreatePopupMenu", createPopupMenu());
  try {
    check("AppendMenuW", appendMenuW(menu, MENU_ITEM_FLAGS.MF_STRING, 1n, "Exit"));
  } finally {
    check("DestroyMenu", destroyMenu(menu));
  }
}

function addIcon(data, version) {
  if (!shell_NotifyIconW(NIM.NIM_ADD, data)) {
    console.log("NIM_ADD failed. An interactive Explorer taskbar may be unavailable.");
    return false;
  }
  if (!shell_NotifyIconW(NIM.NIM_SETVERSION, version)) {
    throw new Error("NIM_SETVERSION failed");
  }
  console.log("Tray icon added (version 4).");
  return true;
}

async function run(seconds) {
  let stop, fail;
  const finished = new Promise((resolve, reject) => {
    stop = resolve;
    fail = reject;
  });
  let taskbarCreated, data, version;
  const iconId = 1;
  const win = new DynWin32MessageWindow(({ message, wParam, lParam }) => {
    if (message === taskbarCreated) {
      console.log("TaskbarCreated: restoring tray icon.");
      try {
        if (!addIcon(data, version)) stop();
      } catch (error) {
        fail(error);
      }
    } else if (message === CALLBACK) {
      // Version 4 packs the event and icon ID in lParam, signed coordinates in wParam.
      const name = events.get(Number(lParam & 0xffffn));
      if (!name || ((lParam >> 16n) & 0xffffn) !== BigInt(iconId)) return;
      const x = BigInt.asIntN(16, wParam);
      const y = BigInt.asIntN(16, wParam >> 16n);
      console.log(`${name} (${x}, ${y})`);
    }
  });
  process.on("SIGINT", stop);
  try {
    taskbarCreated = win.registerWindowMessage("TaskbarCreated");
    demoPopupMenu();
    const stock = check("LoadIconW", loadIconW(null, `#${IDI_INFORMATION}`));
    const icon = check("CopyIcon", copyIcon(stock));
    try {
      const identity = { hWnd: win.hwnd, uID: iconId };
      data = createNotifyIconDataW({
        ...identity,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_INFO | NIF_SHOWTIP,
        uCallbackMessage: CALLBACK,
        hIcon: icon,
        szTip: "dynwinrt JavaScript tray sample",
        szInfoTitle: "dynwinrt",
        szInfo: "Click the tray icon to see events in the console.",
        dwInfoFlags: NIIF_INFO,
      });
      version = createNotifyIconDataW({ ...identity, uVersion: NOTIFYICON_VERSION_4 });
      win.subscribe(CALLBACK);
      win.subscribe(taskbarCreated);
      let timer;
      try {
        if (!addIcon(data, version) || seconds === 0) return;
        timer = setTimeout(stop, seconds * 1000);
        await finished;
      } finally {
        clearTimeout(timer);
        const deleted = shell_NotifyIconW(NIM.NIM_DELETE, createNotifyIconDataW(identity));
        console.log(`NIM_DELETE: ${deleted}`);
      }
    } finally {
      icon.close();
    }
  } finally {
    process.off("SIGINT", stop);
    win.close();
  }
}

const args = process.argv.slice(2);
if (args.length && (args.length !== 2 || args[0] !== "--seconds")) {
  throw new Error("Usage: node tray-icon.mjs [--seconds N]");
}
const seconds = args[1] ?? "10";
if (!/^\d+$/.test(seconds) || Number(seconds) * 1000 > 0x7fffffff) {
  throw new RangeError("--seconds must be an integer from 0 to 2147483");
}
await run(Number(seconds));
