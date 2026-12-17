// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import { parseArgs } from "node:util";
import {
  DynWin32MessageWindow,
  hiword,
  loadIconFromFile,
  loword,
  signedHiword,
  signedLoword,
} from "@microsoft/dynwinrt/win32";

import {
  NIN_BALLOONHIDE,
  NIN_BALLOONSHOW,
  NIN_BALLOONTIMEOUT,
  NIN_BALLOONUSERCLICK,
  NIN_SELECT,
  NINF_KEY,
  NOTIFY_ICON_DATA_FLAGS as NIF,
  NOTIFY_ICON_INFOTIP_FLAGS as NIIF,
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
const UPDATE_TOOLTIP = 1;
const EXIT = 2;
const MAX_SECONDS = 2147483; // Node timers use signed 32-bit milliseconds.
const events = new Map([
  [NIN_SELECT, "NIN_SELECT"],
  [NIN_SELECT | NINF_KEY, "NIN_KEYSELECT"],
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

function loadIcon(path) {
  if (path !== undefined) return loadIconFromFile(path);
  const stock = check("LoadIconW", loadIconW(null, `#${IDI_INFORMATION}`));
  return check("CopyIcon", copyIcon(stock));
}

async function showTray(seconds, icon, menu) {
  let stop, fail;
  const finished = new Promise((resolve, reject) => {
    stop = resolve;
    fail = reject;
  });
  let menuOpen, win;
  process.on("SIGINT", stop);
  try {
    win = new DynWin32MessageWindow(onMessage);
    const taskbarCreated = win.registerWindowMessage("TaskbarCreated");
    const identity = { hWnd: win.hwnd, uID: 1 };
    const version = createNotifyIconDataW({ ...identity, uVersion: NOTIFYICON_VERSION_4 });
    let tip = "dynwinrt JavaScript tray sample";

    function addIcon() {
      const data = createNotifyIconDataW({
        ...identity,
        uFlags: NIF.NIF_MESSAGE | NIF.NIF_ICON | NIF.NIF_TIP | NIF.NIF_INFO | NIF.NIF_SHOWTIP,
        uCallbackMessage: CALLBACK,
        hIcon: icon,
        szTip: tip,
        szInfoTitle: "dynwinrt",
        szInfo: "Right-click the tray icon to update the tooltip or exit.",
        dwInfoFlags: NIIF.NIIF_INFO,
      });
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

    function handleCommand(command) {
      if (win.closed) return;
      if (command === EXIT) stop();
      if (command === UPDATE_TOOLTIP) {
        tip = `dynwinrt updated at ${new Date().toISOString()}`;
        const update = createNotifyIconDataW({ ...identity, uFlags: NIF.NIF_TIP, szTip: tip });
        if (!shell_NotifyIconW(NIM.NIM_MODIFY, update)) throw new Error("NIM_MODIFY failed");
        console.log("Tooltip updated.");
      }
    }

    function onMessage({ message, wParam, lParam }) {
      if (message === taskbarCreated) {
        console.log("TaskbarCreated: restoring tray icon.");
        try {
          if (!addIcon()) stop();
        } catch (error) {
          fail(error);
        }
        return;
      }
      if (message !== CALLBACK || hiword(lParam) !== identity.uID) return;
      const event = loword(lParam);
      const x = signedLoword(wParam);
      const y = signedHiword(wParam);
      if (events.has(event)) console.log(`${events.get(event)} (${x}, ${y})`);
      if (event === WM_CONTEXTMENU && !menuOpen) {
        menuOpen = win.trackPopupMenu(menu, x, y)
          .then(handleCommand)
          .catch(fail)
          .finally(() => { menuOpen = undefined; });
      }
    }

    win.subscribe(CALLBACK);
    win.subscribe(taskbarCreated);
    let timer;
    try {
      if (!addIcon() || seconds === 0) return;
      timer = setTimeout(stop, seconds * 1000);
      await finished;
    } finally {
      clearTimeout(timer);
      const deleted = shell_NotifyIconW(NIM.NIM_DELETE, createNotifyIconDataW(identity));
      console.log(`NIM_DELETE: ${deleted}`);
    }
  } finally {
    process.off("SIGINT", stop);
    win?.close();
    await menuOpen;
  }
}

const { values } = parseArgs({
  options: {
    seconds: { type: "string" },
    icon: { type: "string" },
  },
});
const seconds = values.seconds ?? "10";
if (!/^\d+$/.test(seconds) || Number(seconds) > MAX_SECONDS) {
  throw new RangeError(`--seconds must be an integer from 0 to ${MAX_SECONDS}`);
}

const icon = loadIcon(values.icon);
try {
  const menu = check("CreatePopupMenu", createPopupMenu());
  try {
    for (const [id, label] of [[UPDATE_TOOLTIP, "Update tooltip"], [EXIT, "Exit"]]) {
      check("AppendMenuW", appendMenuW(menu, MENU_ITEM_FLAGS.MF_STRING, BigInt(id), label));
    }
    await showTray(Number(seconds), icon, menu);
  } finally {
    check("DestroyMenu", destroyMenu(menu));
  }
} finally {
  icon.close();
}
