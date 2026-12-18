// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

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
const NIN_KEYSELECT = NIN_SELECT | NINF_KEY;
const events = new Map([
  [NIN_SELECT, "NIN_SELECT"],
  [NIN_KEYSELECT, "NIN_KEYSELECT"],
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

export class TrayIcon {
  #iconPath;
  #tooltip;
  #onClick;
  #items;
  #identity;
  #stop;

  constructor({ icon, tooltip, onClick, menu = [] }) {
    this.#iconPath = icon;
    this.#tooltip = tooltip;
    this.#onClick = onClick;
    this.#items = [...menu];
  }

  close() {
    this.#stop?.();
  }

  setTooltip(tooltip) {
    if (this.#identity) {
      const update = createNotifyIconDataW({ ...this.#identity, uFlags: NIF.NIF_TIP, szTip: tooltip });
      if (!shell_NotifyIconW(NIM.NIM_MODIFY, update)) throw new Error("NIM_MODIFY failed");
      console.log("Tooltip updated.");
    }
    this.#tooltip = tooltip;
  }

  #addIcon(icon) {
    const data = createNotifyIconDataW({
      ...this.#identity,
      uFlags: NIF.NIF_MESSAGE | NIF.NIF_ICON | NIF.NIF_TIP | NIF.NIF_INFO | NIF.NIF_SHOWTIP,
      uCallbackMessage: CALLBACK,
      hIcon: icon,
      szTip: this.#tooltip,
      szInfoTitle: "dynwinrt",
      szInfo: this.#tooltip,
      dwInfoFlags: NIIF.NIIF_INFO,
    });
    if (!shell_NotifyIconW(NIM.NIM_ADD, data)) {
      console.log("NIM_ADD failed. An interactive Explorer taskbar may be unavailable.");
      return false;
    }
    const version = createNotifyIconDataW({ ...this.#identity, uVersion: NOTIFYICON_VERSION_4 });
    if (!shell_NotifyIconW(NIM.NIM_SETVERSION, version)) throw new Error("NIM_SETVERSION failed");
    console.log("Tray icon added (version 4).");
    return true;
  }

  async show() {
    if (this.#stop) throw new Error("Tray icon is already showing");
    const icon = loadIcon(this.#iconPath);
    try {
      const menu = check("CreatePopupMenu", createPopupMenu());
      try {
        for (const [index, { label }] of this.#items.entries()) {
          // Command zero means dismissal.
          check("AppendMenuW", appendMenuW(menu, MENU_ITEM_FLAGS.MF_STRING, BigInt(index + 1), label));
        }
        await this.#listen(icon, menu);
      } finally {
        check("DestroyMenu", destroyMenu(menu));
      }
    } finally {
      this.#stop = undefined;
      icon.close();
    }
  }

  async #listen(icon, menu) {
    let fail, menuOpen;
    const finished = new Promise((resolve, reject) => {
      this.#stop = resolve;
      fail = reject;
    });
    const win = new DynWin32MessageWindow(({ message, wParam, lParam }) => {
      try {
        if (message === taskbarCreated) {
          console.log("TaskbarCreated: restoring tray icon.");
          if (!this.#addIcon(icon)) this.close();
          return;
        }
        if (message !== CALLBACK || hiword(lParam) !== this.#identity.uID) return;
        const event = loword(lParam);
        const x = signedLoword(wParam);
        const y = signedHiword(wParam);
        if (events.has(event)) console.log(`${events.get(event)} (${x}, ${y})`);
        // Explorer can send both WM_LBUTTONUP and NIN_SELECT for one click.
        if (event === NIN_SELECT || event === NIN_KEYSELECT) {
          Promise.resolve(this.#onClick?.({ x, y })).catch(fail);
        }
        if (event === WM_CONTEXTMENU && this.#items.length && !menuOpen) {
          menuOpen = win.trackPopupMenu(menu, x, y)
            .then((id) => {
              if (id && !win.closed) Promise.resolve(this.#items[id - 1].onClick()).catch(fail);
            })
            .catch(fail)
            .finally(() => { menuOpen = undefined; });
        }
      } catch (error) {
        fail(error);
      }
    });

    let taskbarCreated;
    try {
      taskbarCreated = win.registerWindowMessage("TaskbarCreated");
      this.#identity = { hWnd: win.hwnd, uID: 1 };
      win.subscribe(CALLBACK);
      win.subscribe(taskbarCreated);
      try {
        if (this.#addIcon(icon)) await finished;
      } finally {
        const deleted = shell_NotifyIconW(NIM.NIM_DELETE, createNotifyIconDataW(this.#identity));
        console.log(`NIM_DELETE: ${deleted}`);
      }
    } finally {
      this.#identity = undefined;
      win.close();
      await menuOpen;
    }
  }
}
