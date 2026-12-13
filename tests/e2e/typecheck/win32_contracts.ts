// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import { DynWin32Resource } from "../../../bindings/js/dist/win32.js";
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
  ptInRect,
} from "../e2e_generated/win32/win32/windows/win32/graphics/gdi/Apis.js";
import {
  readFileAsync,
  writeFileAsync,
} from "../e2e_generated/win32/win32/windows/win32/storage/file-system/Apis.js";
import { createStartupInfoW } from "../e2e_generated/win32/win32/windows/win32/system/threading/Apis.js";
import {
  createCryptIntegerBlob,
  cryptProtectData,
  cryptUnprotectData,
  takeCryptIntegerBlobData,
} from "../e2e_generated/win32/win32/windows/win32/security/cryptography/Apis.js";
import {
  shGetKnownFolderPath,
  createShellExecuteInfoW,
  shellExecuteExW,
  takeShellExecuteInfoWProcess,
} from "../e2e_generated/win32/win32/windows/win32/ui/shell/Apis.js";
import {
  initializeGdiPlus,
  gdipCreateBitmapFromScan0,
  gdipGetImageWidth,
  gdipDisposeImage,
  gdipCreatePath,
  gdipDeletePath,
} from "../e2e_generated/win32/win32/windows/win32/graphics/gdi-plus/Apis.js";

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
  return [read, write];
}
void asyncIo;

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
    gdipDisposeImage(gdip, bmp.bitmap);
    void w;
  }
  const pathObj = gdipCreatePath(gdip, 0);
  if (pathObj.path) gdipDeletePath(gdip, pathObj.path);
  void [si, ok, bytes, desc, folderPath, seiOk, seiProc];
}
void w9_7bChecks;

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
