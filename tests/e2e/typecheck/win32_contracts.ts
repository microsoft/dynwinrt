// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import {
  DynWin32, DynWin32MessageWindow, DynWin32Resource, DynWin32SelectedBitmap,
  readBitmapBgra, selectBitmap,
} from "../../../bindings/js/dist/win32.js";
import type { DynWinRtValue } from "../../../bindings/js/dist/winrt.js";
import { IStream } from "../e2e_generated/com/stream/com/windows/win32/system/com/IStream.js";
import { IShellItem } from "../e2e_generated/com/stream/com/windows/win32/ui/shell/IShellItem.js";
import { SIGDN } from "../e2e_generated/com/stream/com/windows/win32/ui/shell/SIGDN.js";
import { D2D1_FACTORY_OPTIONS, d2D1CreateFactory } from "../e2e_generated/win32/win32/windows/win32/graphics/direct2-d/Apis.js";
import { dWriteCreateFactory } from "../e2e_generated/win32/win32/windows/win32/graphics/direct-write/Apis.js";
import {
  initializeMediaFoundation, mfCreateMediaType, mfCreateSample,
} from "../e2e_generated/win32/win32/windows/win32/media/media-foundation/Apis.js";
import {
  coIsHandlerConnected, createAntiMoniker, createBindCtx, createFileMoniker, createItemMoniker,
} from "../e2e_generated/win32/win32/windows/win32/system/com/Apis.js";
import { NOTIFY_ICON_DATA_FLAGS as NIF, NOTIFY_ICON_INFOTIP_FLAGS as NIIF, NOTIFY_ICON_STATE as NIS } from "../e2e_generated/win32/win32/windows/win32/ui/shell/index.js";
import {
  copyIcon, createPopupMenu, createWindowEx, createWindowExA, createWindowExW,
  destroyIcon, destroyMenu, isMenu, loadIconW, setMenu,
  enumWindows, enumChildWindows, enumThreadWindows, getWindowTextW, getWindowRect,
  RECT as WindowRect, type HWND,
  type HMENU,
} from "../e2e_generated/win32/win32/windows/win32/ui/windows-and-messaging/Apis.js";
import {
  getTickCount,
  getTickCount64,
  SYSTEMTIME,
  SYSTEMTIME_SIZE,
  createSYSTEMTIME,
  getSystemTime,
} from "../e2e_generated/win32/win32/windows/win32/system/system-information/Apis.js";
import {
  HKEY_LOCAL_MACHINE,
  regCloseKey,
  regOpenKeyExW,
  regQueryValueExW,
  type HKEY,
} from "../e2e_generated/win32/win32/windows/win32/system/registry/Apis.js";
import {
  DEVMODEW,
  MONITORINFO,
  POINT,
  RECT,
  RECT_SIZE,
  RECT_ALIGNMENT,
  createDEVMODEW,
  createMONITORINFO,
  createPOINT,
  createRECT,
  bitBlt, createBitmap, createCompatibleBitmap, createCompatibleDC, setBitmapBits,
  enumDisplayMonitors, getMonitorInfoW, type HMONITOR, type HDC,
  ptInRect,
} from "../e2e_generated/win32/win32/windows/win32/graphics/gdi/Apis.js";
import {
  readDirectoryChangesWAsync,
  readFileAsync,
  writeFileAsync,
} from "../e2e_generated/win32/win32/windows/win32/storage/file-system/Apis.js";
import {
  createToolhelp32Snapshot,
  PROCESSENTRY32W,
  process32FirstW,
  process32NextW,
} from "../e2e_generated/win32/win32/windows/win32/system/diagnostics/tool-help/Apis.js";
import {
  connectNamedPipeAsync,
  createNamedPipeW,
  disconnectNamedPipe,
} from "../e2e_generated/win32/win32/windows/win32/system/pipes/Apis.js";
import {
  createStartupInfoW, getCurrentProcess, getCurrentThread, getCurrentThreadId,
  getPriorityClass, getThreadDescription, openProcessToken, setThreadDescription, type HANDLE,
} from "../e2e_generated/win32/win32/windows/win32/system/threading/Apis.js";
import { TOKEN_ACCESS_MASK } from "../e2e_generated/win32/win32/windows/win32/system/threading/TOKEN_ACCESS_MASK.js";

function checkCurrentHandles() {
  const self: HANDLE = getCurrentProcess();
  const thread: HANDLE = getCurrentThread();
  const priority: number = getPriorityClass(self).result;
  const token: DynWin32Resource<'HANDLE'> | null = openProcessToken(self, TOKEN_ACCESS_MASK.TOKEN_QUERY).tokenHandle;
  const description = getThreadDescription(thread);
  const status: number = description.status;
  if (description.threadDescription !== null) setThreadDescription(thread, description.threadDescription);
  // @ts-expect-error pseudo-handles are not owned resources
  self.close();
  // @ts-expect-error a thread pseudo-handle is not a disposable resource
  thread.close();
  // @ts-expect-error failed HRESULTs have no description
  const text: string = description.threadDescription;
  // @ts-expect-error HRESULT is not LastError
  description.lastError;
}

function checkEnumeration(key: HKEY, dc: HDC, parent: DynWin32Resource<'HWND'>) {
  const hwnd: HWND = enumWindows()[0];
  getWindowTextW(hwnd, Buffer.alloc(128));
  getWindowRect(enumChildWindows(hwnd)[0], new WindowRect());
  const thread: HWND[] = enumThreadWindows(getCurrentThreadId());
  const { monitor, rect } = enumDisplayMonitors(null, null)[0];
  const handle: HMONITOR = monitor;
  getMonitorInfoW(handle, new MONITORINFO({ cbSize: MONITORINFO.byteSize }));
  enumDisplayMonitors(dc, rect);
  enumChildWindows(parent);
  const managedDC = createCompatibleDC(null);
  enumDisplayMonitors(managedDC, null);
  // @ts-expect-error Managed device contexts cannot be used as windows.
  enumChildWindows(managedDC);
  // @ts-expect-error Managed windows cannot be used as device contexts.
  enumDisplayMonitors(parent, null);
  // @ts-expect-error Registry keys are not window handles.
  enumChildWindows(key);
  // @ts-expect-error Registry keys are not display device contexts.
  enumDisplayMonitors(key, null);
  // @ts-expect-error Monitor handles are not HWNDs.
  enumChildWindows(monitor);
  // @ts-expect-error No host callback or context slot.
  enumWindows(() => true, 0);
  return thread;
}
import {
  createCryptIntegerBlob,
  cryptProtectData,
  cryptUnprotectData,
  takeCryptIntegerBlobData,
} from "../e2e_generated/win32/win32/windows/win32/security/cryptography/Apis.js";
import {
  shGetKnownFolderPath,
  shCreateItemFromParsingName,
  shCreateStreamOnFileEx,
  shCreateStreamOnFileW,
  createNotifyIconDataW,
  shell_NotifyIconW,
  createShellExecuteInfoW,
  shellExecuteExW,
  takeShellExecuteInfoWProcess,
} from "../e2e_generated/win32/win32/windows/win32/ui/shell/Apis.js";
import * as drawing from "../e2e_generated/win32/win32/windows/win32/graphics/gdi-plus/Apis.js";
import {
  initializeGdiPlus,
  gdipCreateBitmapFromScan0,
  gdipGetImageWidth,
  gdipDisposeImage,
  gdipCreatePath,
  gdipDeletePath,
} from "../e2e_generated/win32/win32/windows/win32/graphics/gdi-plus/Apis.js";

function checkScreenshot(screen: HDC, region: DynWin32Resource<"HRGN">, encoder: Buffer) {
  const dc = createCompatibleDC(screen);
  const bitmap = createCompatibleBitmap(screen, 2, 2);
  const fresh = createBitmap(2, 2, 1, 32);
  if (!dc || !bitmap || !fresh) return;
  const selection: DynWin32SelectedBitmap = selectBitmap(dc, bitmap);
  const copied: boolean = bitBlt(dc, 0, 0, 2, 2, screen, 0, 0, 0x00cc0020).result;
  selection.restore();
  const restored: boolean = selection.restored;
  DynWin32.selectBitmap(dc, bitmap).close();
  const { width, height, stride, pixels } = readBitmapBgra(screen, bitmap);
  const bgra: Buffer = DynWin32.readBitmapBgra(dc, bitmap).pixels;
  const dimensions: number[] = [width, height, stride];
  // @ts-expect-error A borrowed screen DC cannot own a selection.
  selectBitmap(screen, bitmap);
  // @ts-expect-error HRGN also uses DeleteObject, but is not an HBITMAP.
  selectBitmap(dc, region);
  // @ts-expect-error Readback requires a managed bitmap.
  readBitmapBgra(screen, bitmap.value);
  const ctx = initializeGdiPlus();
  setBitmapBits(fresh, bgra);
  const image = drawing.gdipCreateBitmapFromHBITMAP(ctx, fresh).bitmap;
  // @ts-expect-error The palette slot is fixed to NULL.
  drawing.gdipCreateBitmapFromHBITMAP(ctx, fresh, 1n);
  // @ts-expect-error An HRGN cannot be converted to a GDI+ bitmap.
  drawing.gdipCreateBitmapFromHBITMAP(ctx, region);
  // @ts-expect-error A raw HBITMAP cannot be retained until image disposal.
  drawing.gdipCreateBitmapFromHBITMAP(ctx, fresh.value);
  if (image) {
    const status: number = drawing.gdipSaveImageToFile(ctx, image, "test.png", encoder).status;
    // @ts-expect-error Variable-length EncoderParameters cannot be supplied.
    drawing.gdipSaveImageToFile(ctx, image, "test.png", encoder, Buffer.alloc(16));
    void status;
  }
  return { copied, restored, dimensions, pixels };
}
void checkScreenshot;

function checkComFactories(path: string) {
  const mf = initializeMediaFoundation();
  const opened = shCreateStreamOnFileW(path, 0x10);
  const shell = shCreateItemFromParsingName(path, null);
  const d2d = d2D1CreateFactory(0, new D2D1_FACTORY_OPTIONS({ debugLevel: 0 }));
  const write = dWriteCreateFactory(0);
  const statuses: number[] = [shell.status, d2d.status, write.status];
  void statuses;
  if (shell.shellItem !== null) {
    const item = IShellItem._fromNative(shell.shellItem);
    const name: string = item.getDisplayName(SIGDN.SIGDN_FILESYSPATH);
    void name;
    item.release();
  }
  const status: number = opened.status;
  const values: (DynWinRtValue | null)[] = [
    opened.stream,
    shell.shellItem,
    shCreateItemFromParsingName(path, createBindCtx().bindCtx).shellItem,
    d2d.factory,
    d2D1CreateFactory(0, null).factory,
    write.factory,
    shCreateStreamOnFileEx(path, 0x1012, 0x80, true).stream,
    createBindCtx().bindCtx,
    createFileMoniker(path).moniker,
    createItemMoniker("!", "item").moniker,
    createAntiMoniker().moniker,
    mfCreateSample(mf).sample,
    mfCreateMediaType(mf).mediaType,
  ];
  if (opened.stream !== null) {
    const connected: boolean = coIsHandlerConnected(opened.stream);
    const stream: IStream = IStream._fromNative(opened.stream);
    stream.release();
    void connected;
  }
  for (const value of values) value?.release();
  // @ts-expect-error A failed HRESULT leaves the output unavailable.
  opened.stream.release();
  // @ts-expect-error Shell HRESULT failures have no item.
  shell.shellItem.release();
  // @ts-expect-error Direct2D HRESULT failures have no factory.
  d2d.factory.release();
  // @ts-expect-error DirectWrite HRESULT failures have no factory.
  write.factory.release();
  // @ts-expect-error Parsing names are required strings.
  shCreateItemFromParsingName(null, null);
  // @ts-expect-error Bind contexts are managed, not addresses.
  shCreateItemFromParsingName(path, 1n);
  // @ts-expect-error Nullable bind context is not optional.
  shCreateItemFromParsingName(path);
  // @ts-expect-error A RECT is not D2D1_FACTORY_OPTIONS.
  d2D1CreateFactory(0, new RECT({ left: 0, top: 0, right: 1, bottom: 1 }));
  // @ts-expect-error Nullable factory options are not optional.
  d2D1CreateFactory(0);
  // @ts-expect-error Factory type is required.
  dWriteCreateFactory(null);
  // @ts-expect-error The projection supplies IID_IShellItem.
  shCreateItemFromParsingName(path, null, "iid");
  // @ts-expect-error The projection supplies IID_ID2D1Factory.
  d2D1CreateFactory(0, null, "iid");
  // @ts-expect-error The projection supplies IID_IDWriteFactory.
  dWriteCreateFactory(0, "iid");
  // @ts-expect-error Path is not a numeric address.
  shCreateStreamOnFileW(1n, 0);
  // @ts-expect-error The reserved template slot cannot receive a caller-supplied pointer.
  shCreateStreamOnFileEx(path, 0x10, 0, false, 1n);
  // @ts-expect-error The reserved parameter is fixed to zero.
  createBindCtx(1);
  // @ts-expect-error File monikers require a Unicode path.
  createFileMoniker(1n);
  // @ts-expect-error Item names must be strings.
  createItemMoniker("!", 1n);
  // @ts-expect-error Callers cannot supply an output pointer.
  createAntiMoniker(1n);
  // @ts-expect-error Media Foundation factories require an explicit context.
  mfCreateSample();
  // @ts-expect-error A COM carrier is not a subsystem context.
  mfCreateMediaType(opened.stream);
  return status;
}
void checkComFactories;

declare const rawBitmap: drawing.GpBitmap;
// @ts-expect-error a borrowed raw handle cannot keep the parent alive
drawing.gdipGetImageGraphicsContext(initializeGdiPlus(), rawBitmap);

const ticks: number = getTickCount();
const ticks64: bigint = getTickCount64();
void [ticks, ticks64];
const time: SYSTEMTIME = createSYSTEMTIME();
const timeSize: 16 = SYSTEMTIME.byteSize;
const timeSizeConst: 16 = SYSTEMTIME_SIZE;
getSystemTime(time);
const year: number = time.wYear;
void [timeSize, timeSizeConst, year];

const rect: RECT = new RECT({ left: 0, top: 0, right: 10, bottom: 10 });
const point: POINT = createPOINT({ x: 5, y: 5 });
const rectSize: 16 = RECT.byteSize;
const rectSizeConst: 16 = RECT_SIZE;
const rectAlignConst: 4 = RECT_ALIGNMENT;
const inside: boolean = ptInRect(rect, point);
const monInfo: MONITORINFO = createMONITORINFO();
monInfo.rcMonitor.left = 42;
const devmode: DEVMODEW = createDEVMODEW();
devmode.dmDeviceNameText = "DISPLAY1";
const devName: string = devmode.dmDeviceNameText;
void [rectSize, rectSizeConst, rectAlignConst, inside, devName];

const hklm: HKEY = HKEY_LOCAL_MACHINE;
const opened = regOpenKeyExW(hklm, "SOFTWARE", 0, 1);
const rawMachine = 0x80000002n;
regOpenKeyExW(rawMachine, "SOFTWARE", 0, 1);
const status: number = opened.status;
void status;
if (opened.key instanceof DynWin32Resource) {
  const key: DynWin32Resource<'HKEY'> = opened.key;
  const result = regQueryValueExW(key, null, new Uint8Array(16));
  const count: number | null = result.dataSize;
  void count;
  const closed: number = regCloseKey(key).status;
  void closed;
}

function asyncIo(file: DynWin32Resource<'HANDLE'>, bytes: Buffer, signal: AbortSignal) {
  const read: Promise<number> = readFileAsync(file, bytes, 0n, signal);
  const write: Promise<number> = writeFileAsync(file, bytes, 0n, signal);
  const watch: Promise<{ bytesTransferred: number; overflow: boolean }> =
    readDirectoryChangesWAsync(file, bytes, false, 1, signal);
  // @ts-expect-error writable directory notifications require a Buffer
  readDirectoryChangesWAsync(file, new Uint8Array(128), false, 1);
  // @ts-expect-error raw handles cannot retain an overlapped operation
  readDirectoryChangesWAsync(1n, bytes, false, 1);
  // @ts-expect-error server must be a managed HANDLE
  connectNamedPipeAsync(1n);
  // @ts-expect-error a native OVERLAPPED cannot replace an AbortSignal
  connectNamedPipeAsync(file, bytes);
  return [read, write, watch];
}
void asyncIo;

function snapshotAndPipe(signal: AbortSignal) {
  const snapshot = createToolhelp32Snapshot(2, 0);
  const handle: DynWin32Resource<'HANDLE'> | null = snapshot.result;
  const error: number = snapshot.lastError;
  if (handle) {
    const entry = new PROCESSENTRY32W({ dwSize: PROCESSENTRY32W.byteSize });
    const first: boolean = process32FirstW(handle, entry).result;
    const pid: number = entry.th32ProcessID;
    const next: boolean = process32NextW(handle, entry).result;
    // @ts-expect-error cannot substitute an unrelated struct for PROCESSENTRY32W
    process32NextW(handle, rect);
    void [first, pid, next];
  }
  const pipe = createNamedPipeW("pipe", 0x40000003, 8, 1, 4096, 4096, 0, null);
  if (pipe) {
    const connect: Promise<void> = connectNamedPipeAsync(pipe, signal);
    const disconnect: boolean = disconnectNamedPipe(pipe).result;
    void [connect, disconnect];
  }
  return error;
}
void snapshotAndPipe;

function w9_7bChecks(pipeWrite: DynWin32Resource<'HANDLE'>) {
  const si = createStartupInfoW({
    flags: 0x100,
    showWindow: 0,
    title: "pipe",
    stdOutput: pipeWrite,
    stdError: pipeWrite,
  });
  const plain = createCryptIntegerBlob({ data: Buffer.from("a") });
  const cipher = createCryptIntegerBlob();
  const ok: boolean = cryptProtectData(plain, "d", null, null, 0, cipher).result;
  const bytes: Buffer | null = takeCryptIntegerBlobData(cipher);
  const unp = cryptUnprotectData(plain, null, null, 0, cipher);
  const desc: string | null = unp.dataDescr;
  const kf = shGetKnownFolderPath(Buffer.alloc(16), 0, null);
  const folderPath: string | null = kf.path;
  const sei = createShellExecuteInfoW({ verb: "open", file: "cmd.exe", show: 0 });
  const seiOk: boolean = shellExecuteExW(sei).result;
  const seiProc: DynWin32Resource<'HANDLE'> | null = takeShellExecuteInfoWProcess(sei);
  const gdip = initializeGdiPlus();
  const bmp = gdipCreateBitmapFromScan0(gdip, 8, 8, 32, 0x0026200a);
  if (bmp.bitmap) {
    const w: number | null = gdipGetImageWidth(gdip, bmp.bitmap, 0).width;
    const g = drawing.gdipGetImageGraphicsContext(gdip, bmp.bitmap).graphics;
    const pen = drawing.gdipCreatePen1(gdip, 0xff0000ff, 1, 2).pen;
    if (g && pen) {
      drawing.gdipGraphicsClear(gdip, g, 0xffff0000);
      drawing.gdipSetCompositingMode(gdip, g, 0);
      drawing.gdipSetCompositingQuality(gdip, g, 0);
      drawing.gdipSetSmoothingMode(gdip, g, 3);
      drawing.gdipSetPixelOffsetMode(gdip, g, 3);
      drawing.gdipSetInterpolationMode(gdip, g, 5);
      drawing.gdipDrawLine(gdip, g, pen, 0, 0, 4, 4);
      drawing.gdipDrawLineI(gdip, g, pen, 0, 0, 4, 4);
      drawing.gdipDrawArc(gdip, g, pen, 0, 0, 4, 4, 0, 90);
      drawing.gdipDrawArcI(gdip, g, pen, 0, 0, 4, 4, 0, 90);
      drawing.gdipDrawBezier(gdip, g, pen, 0, 0, 1, 2, 3, 4, 5, 6);
      drawing.gdipDrawBezierI(gdip, g, pen, 0, 0, 1, 2, 3, 4, 5, 6);
      drawing.gdipDrawRectangle(gdip, g, pen, 0, 0, 4, 4);
      drawing.gdipDrawRectangleI(gdip, g, pen, 0, 0, 4, 4);
      drawing.gdipDrawEllipse(gdip, g, pen, 0, 0, 4, 4);
      drawing.gdipDrawEllipseI(gdip, g, pen, 0, 0, 4, 4);
      drawing.gdipDrawPie(gdip, g, pen, 0, 0, 4, 4, 0, 90);
      drawing.gdipDrawPieI(gdip, g, pen, 0, 0, 4, 4, 0, 90);
      drawing.gdipDrawImage(gdip, g, bmp.bitmap, 0, 0);
      drawing.gdipDrawImageI(gdip, g, bmp.bitmap, 0, 0);
      drawing.gdipDrawImageRect(gdip, g, bmp.bitmap, 0, 0, 4, 4);
      drawing.gdipDrawImageRectI(gdip, g, bmp.bitmap, 0, 0, 4, 4);
      drawing.gdipDrawImagePointRect(gdip, g, bmp.bitmap, 0, 0, 0, 0, 4, 4, 2);
      drawing.gdipDrawImagePointRectI(gdip, g, bmp.bitmap, 0, 0, 0, 0, 4, 4, 2);
      // @ts-expect-error GpPen is not a GpGraphics
      drawing.gdipGraphicsClear(gdip, pen, 0);
      // @ts-expect-error GpPen is not a GpImage
      drawing.gdipGetImageGraphicsContext(gdip, pen);
      // @ts-expect-error blits require an image
      drawing.gdipDrawImageI(gdip, g, pen, 0, 0);
    }
    g?.close();
    pen?.close();
    gdipDisposeImage(gdip, bmp.bitmap);
    void w;
  }
  const pathObj = gdipCreatePath(gdip, 0);
  if (pathObj.path) gdipDeletePath(gdip, pathObj.path);
  void [si, ok, bytes, desc, folderPath, seiOk, seiProc];
}
void w9_7bChecks;

function trayChecks(win: DynWin32MessageWindow, raw: HMENU) {
  const stock = loadIconW(null, "#32512").result;
  const icon: DynWin32Resource<"HICON"> | null = copyIcon(stock).result;
  const menu: DynWin32Resource<"HMENU"> | null = createPopupMenu().result;
  const nid = createNotifyIconDataW({
    hWnd: win.hwnd, hIcon: icon, hBalloonIcon: stock, uFlags: 7, szTip: "tray",
  });
  const added: boolean = shell_NotifyIconW(0, nid);
  createNotifyIconDataW({
    hWnd: win.hwnd, uFlags: NIF.NIF_MESSAGE | NIF.NIF_TIP,
    dwState: NIS.NIS_HIDDEN, dwInfoFlags: NIIF.NIIF_INFO,
  });
  if (menu) {
    const command: Promise<number> = win.trackPopupMenu(menu, -1, 0);
    void command;
  }
  // @ts-expect-error A borrowed menu cannot be retained across pump dispatch.
  win.trackPopupMenu(raw, 0, 0);
  createWindowExW(0, "STATIC", null, 0, 0, 0, 1, 1, null, null, null);
  createWindowExW(0, "STATIC", null, 0, 0, 0, 1, 1, null, raw, null);
  createWindowExW(0, "STATIC", null, 0x40000000, 0, 0, 1, 1, win.hwnd, 42, null);
  createWindowExW(0, "STATIC", null, 0x40000000, 0, 0, 1, 1, win.hwnd, 42n, null);
  createWindowExA(0, "STATIC", null, 0x40000000, 0, 0, 1, 1, win.hwnd, 42, null);
  createWindowEx(0, "STATIC", null, 0x40000000, 0, 0, 1, 1, win.hwnd, 42, null);
  setMenu(win.hwnd, raw);
  setMenu(win.hwnd, 42n);
  setMenu(win.hwnd, null);
  // @ts-expect-error An HICON is not a menu or an unbranded control ID.
  createWindowExW(0, "STATIC", null, 0, 0, 0, 1, 1, null, stock, null);
  // @ts-expect-error A branded registry key is not a menu.
  setMenu(win.hwnd, HKEY_LOCAL_MACHINE);
  if (menu) {
    isMenu(menu);
    // @ts-expect-error Window attachment is not a temporary borrow.
    createWindowExW(0, "STATIC", null, 0, 0, 0, 1, 1, null, menu, null);
    // @ts-expect-error A managed menu cannot be attached to a window.
    setMenu(win.hwnd, menu);
    destroyMenu(menu);
  }
  // @ts-expect-error Shared icons cannot be destroyed.
  destroyIcon(stock);
  // @ts-expect-error A key cannot identify a window.
  createNotifyIconDataW({ hWnd: HKEY_LOCAL_MACHINE });
  // @ts-expect-error A menu cannot supply the tray icon.
  createNotifyIconDataW({ hWnd: win.hwnd, hIcon: menu });
  // @ts-expect-error A notification needs a window.
  createNotifyIconDataW();
  // @ts-expect-error NIM messages are a closed enumeration.
  shell_NotifyIconW(5, nid);
  return added;
}
void trayChecks;

// @ts-expect-error raw handles cannot be consumed as managed resources
regCloseKey(rawMachine);
// @ts-expect-error branded HKEY constant cannot be consumed as managed resource
regCloseKey(HKEY_LOCAL_MACHINE);
// @ts-expect-error byte storage is not a numeric HKEY value
regOpenKeyExW(Buffer.alloc(8), null, 0, 1);
// @ts-expect-error raw addresses cannot supply byte storage
regQueryValueExW(rawMachine, null, 123n);
// @ts-expect-error POINT must be rejected where RECT is expected
ptInRect(point, point);
// @ts-expect-error RECT must be rejected where POINT is expected
ptInRect(rect, rect);
// @ts-expect-error STARTUPINFOW stdOutput rejects mismatched HKEY brand
createStartupInfoW({ stdOutput: HKEY_LOCAL_MACHINE });
// @ts-expect-error GdipDeletePath rejects raw bigint handle
gdipDeletePath(initializeGdiPlus(), 1n);
