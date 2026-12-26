// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.
//
// Wave 8 E2E parity (JS):
// - POD named field accessors, live nested/array sub-views, readonly BIND_OPTS.cbStruct
// - Branded Win32 handles (HWND Electron Buffer, HICON, HBITMAP)
// - Deterministic `using` / [Symbol.dispose] disposal (including DynComDispatchInvokeResult)

import assert from 'node:assert/strict';
import { watchDiagnostics } from '../runtime_diagnostics.cjs';
import { basename } from 'node:path';
import {
  asHandle,
  asHwnd,
  DynComDispatchInvokeResult,
  DynComDispatchParams,
  DynComPropVariant,
  DynComVariant,
  enterComApartment,
  projectAs,
  WinGuid,
} from '../../../../bindings/js/dist/com.js';
import {
  DynCom,
  DynComMethodSig,
} from '../../../../bindings/js/dist/com-abi.js';
import {
  DynComRawCleanup,
  DynComRawMemory,
  DynComRawPointer,
} from '../../../../bindings/js/dist/com-unsafe.js';
import {
  DynWin32,
  DynWin32Function,
} from '../../../../bindings/js/dist/win32-unsafe.js';
import {
  IID_IShellLinkW,
  IPropertyStore,
  IShellLinkW,
  ITaskbarList3,
  PROPERTYKEY,
  RECT,
  RECTArray,
  TaskbarList,
  TBPFLAG,
  THUMBBUTTON,
  THUMBBUTTONArray,
  WIN32_FIND_DATAW,
} from '../../e2e_generated/com/shell/com/index.mjs';
import {
  BIND_OPTS,
  BIND_OPTSArray,
} from '../../e2e_generated/com/infrastructure/com/index.mjs';
import {
  IDispatch,
  IID_IDispatch,
} from '../../e2e_generated/com/automation/com/windows/win32/system/com/IDispatch.js';
import { acquireHwndBigInt } from './hwnd.mjs';

const CLSID_SHELL_LINK = '00021401-0000-0000-c000-000000000046';
const CLSID_DOM_DOCUMENT_60 = '88d96a05-f192-11d4-a65f-0040963251e5';
const IID_NULL = '00000000-0000-0000-0000-000000000000';
const SLGP_RAWPATH = 4;
const DISPATCH_METHOD = 1;
const THB_ICON = 0x2;
const THB_TOOLTIP = 0x4;
const THB_FLAGS = 0x8;
const PKEY_APP_USER_MODEL_ID_FMTID = '9f4c2855-9f79-4b39-a8d0-e1d42de1d5f3';

const createBitmap = DynWin32Function.bind({
  dll: 'gdi32.dll',
  entryPoint: 'CreateBitmap',
  parameters: [
    { type: 'i32', direction: 'in' },
    { type: 'i32', direction: 'in' },
    { type: 'u32', direction: 'in' },
    { type: 'u32', direction: 'in' },
    { type: 'pointer', direction: 'in', nullable: true },
  ],
  returnType: 'handle',
});

const getObjectW = DynWin32Function.bind({
  dll: 'gdi32.dll',
  entryPoint: 'GetObjectW',
  parameters: [
    { type: 'handle', direction: 'in' },
    { type: 'i32', direction: 'in' },
    { type: 'pointer', direction: 'in', nullable: true },
  ],
  returnType: 'i32',
});

const loadIconW = DynWin32Function.bind({
  dll: 'user32.dll',
  entryPoint: 'LoadIconW',
  parameters: [
    { type: 'handle', direction: 'in', nullable: true },
    { type: 'handle', direction: 'in' },
  ],
  returnType: 'handle',
});

const IDI_APPLICATION = 32512n;

using diagnostics = watchDiagnostics('com');
using apartment = enterComApartment(1);

// --------------------------------------------------------------------------
// 1. POD named field accessors, live array sub-views, readonly BIND_OPTS.cbStruct
// --------------------------------------------------------------------------
let disposedRect;
let disposedRects;
let disposedOpts;
{
  using rect = new RECT({ left: 10, top: 20, right: 110, bottom: 220 });
  disposedRect = rect;
  assert.equal(rect.left, 10);
  assert.equal(rect.top, 20);
  assert.equal(rect.right, 110);
  assert.equal(rect.bottom, 220);
  rect.right = 150;
  assert.equal(rect.right, 150);
  assert.equal(rect.bytes.readInt32LE(0), 10);
  assert.equal(rect.bytes.readInt32LE(8), 150);
  assert.equal(rect.nativeStruct.byteSize, 16);

  using rects = new RECTArray(2);
  disposedRects = rects;
  const firstView = rects.at(0);
  firstView.left = 42;
  firstView.bottom = 99;
  assert.equal(rects.at(0).left, 42);
  assert.equal(rects.at(0).bottom, 99);
  assert.equal(rects.bytes.readInt32LE(0), 42);
  assert.equal(rects.bytes.readInt32LE(12), 99);
  assert.equal(rects.nativeArray.count, 2);

  using opts = new BIND_OPTS({ grfFlags: 1, grfMode: 2, dwTickCountDeadline: 500 });
  disposedOpts = opts;
  assert.equal(opts.cbStruct, 16);
  assert.equal(opts.cbStruct, opts.byteSize);
  assert.equal(opts.grfFlags, 1);
  assert.equal(opts.grfMode, 2);
  assert.equal(opts.dwTickCountDeadline, 500);
  assert.throws(() => {
    // @ts-expect-error runtime readonly check in strict ESM
    opts.cbStruct = 8;
  }, TypeError);
  assert.throws(() => opts.nativeStruct.setField('cbStruct', 8));
  assert.equal(opts.cbStruct, 16);

  // Cross-layout identity mismatch must fail closed.
  assert.throws(() => RECT._fromNative(opts.nativeStruct), /layout mismatch|incompatible/i);

  using optsArr = new BIND_OPTSArray(2);
  assert.equal(optsArr.at(0).cbStruct, 16);
  assert.equal(optsArr.at(1).cbStruct, 16);
}
assert.equal(disposedRect.released, true);
assert.equal(disposedRects.released, true);
assert.equal(disposedOpts.released, true);

// --------------------------------------------------------------------------
// 2. Live nested POD sub-view (WIN32_FIND_DATAW.ftCreationTime) + IShellLinkW + IPropertyStore
// --------------------------------------------------------------------------
{
  const rawLink = DynCom.coCreateInstance(CLSID_SHELL_LINK, IID_IShellLinkW);
  let link;
  try {
    link = IShellLinkW._fromNative(rawLink);
  } finally {
    rawLink.release();
  }
  using _link = link;
  link.setPath(process.execPath);

  using fd = new WIN32_FIND_DATAW();
  // Live nested sub-view writes straight into parent storage.
  fd.ftCreationTime.dwLowDateTime = 0x12345678;
  fd.ftCreationTime.dwHighDateTime = 0x01d9abcd;
  assert.equal(fd.ftCreationTime.dwLowDateTime, 0x12345678);
  assert.equal(fd.ftCreationTime.dwHighDateTime, 0x01d9abcd);

  const [actualPath, returnedFd] = link.getPath(32768, fd, SLGP_RAWPATH);
  using _returnedFd = returnedFd;
  assert.equal(actualPath.toLowerCase(), process.execPath.toLowerCase());
  assert.equal(returnedFd.cFileNameText.toLowerCase(), basename(process.execPath).toLowerCase());

  // Live IPropertyStore round-trip with PROPERTYKEY named fields.
  using pkey = new PROPERTYKEY({ fmtid: PKEY_APP_USER_MODEL_ID_FMTID, pid: 5 });
  assert.equal(pkey.fmtid.toLowerCase(), PKEY_APP_USER_MODEL_ID_FMTID);
  assert.equal(pkey.pid, 5);
  using store = projectAs(link, IPropertyStore);
  using pvIn = DynComPropVariant.string('Microsoft.DynWinRT.Wave8.E2E');
  store.setValue(pkey, pvIn);
  using pvOut = store.getValue(pkey);
  assert.equal(pvOut.toStringValue(), 'Microsoft.DynWinRT.Wave8.E2E');
  store.commit();
}

// --------------------------------------------------------------------------
// 3. Branded Win32 handles (HWND Electron Buffer, HICON, HBITMAP)
// --------------------------------------------------------------------------
{
  const hwndBig = acquireHwndBigInt();
  const ptrSize = process.arch === 'ia32' ? 4 : 8;
  const hwndBuf = Buffer.alloc(ptrSize);
  if (ptrSize === 8) {
    hwndBuf.writeBigUInt64LE(hwndBig, 0);
  } else {
    hwndBuf.writeUInt32LE(Number(hwndBig), 0);
  }

  const hwnd = asHwnd(hwndBuf);
  assert.equal(hwnd, hwndBig);
  // Buffer/Uint8Array is restricted to HWND via asHwnd(), never generic asHandle().
  assert.throws(() => asHandle(hwndBuf), TypeError);

  const hiconRes = loadIconW.invoke([
    DynWin32.handle(0n),
    DynWin32.handle(IDI_APPLICATION),
  ]);
  const hiconApp = asHandle(DynWin32.toBigint(hiconRes.returnValue));
  assert.notEqual(hiconApp, 0n);

  using btn = new THUMBBUTTON({
    dwMask: THB_ICON | THB_TOOLTIP | THB_FLAGS,
    iId: 7,
    hIcon: hiconApp,
    szTipText: 'Wave8',
    dwFlags: 0,
  });
  assert.equal(btn.hIcon, hiconApp);
  assert.equal(btn.szTipText, 'Wave8');

  using buttons = THUMBBUTTONArray.from([btn]);
  assert.equal(buttons.at(0).hIcon, hiconApp);
  assert.equal(buttons.at(0).szTipText, 'Wave8');
  buttons.at(0).szTipText = 'Updated';
  assert.equal(buttons.at(0).szTipText, 'Updated');

  using taskbar = new TaskbarList();
  using t3 = projectAs(taskbar, ITaskbarList3);
  t3.hrInit();
  t3.setProgressState(hwnd, TBPFLAG.TBPF_NORMAL);
  t3.setOverlayIcon(hwnd, hiconApp, 'Wave8');
  using clip = new RECT({ left: 0, top: 0, right: 32, bottom: 32 });
  t3.setThumbnailClip(hwnd, clip);
  t3.setProgressState(hwnd, TBPFLAG.TBPF_NOPROGRESS);

  // Live GDI HBITMAP handle round-trip + deterministic DeleteObject cleanup.
  const bmpRes = createBitmap.invoke([
    DynWin32.i32(2),
    DynWin32.i32(2),
    DynWin32.u32(1),
    DynWin32.u32(32),
    DynWin32.nullPointer(),
  ]);
  const hbmp = asHandle(DynWin32.toBigint(bmpRes.returnValue));
  assert.notEqual(hbmp, 0n);
  let deleted = false;
  try {
    const bmpInfo = Buffer.alloc(64);
    assert.ok(
      getObjectW.invokeI32([
        DynWin32.handle(hbmp),
        DynWin32.i32(64),
        DynWin32.dataPointer(bmpInfo),
      ]) > 0,
    );
    DynComRawCleanup.deleteObject(DynComRawPointer.fromAddress(hbmp));
    deleted = true;
    assert.equal(
      getObjectW.invokeI32([
        DynWin32.handle(hbmp),
        DynWin32.i32(64),
        DynWin32.dataPointer(bmpInfo),
      ]),
      0,
    );
    assert.throws(() => DynComRawCleanup.deleteObject(DynComRawPointer.fromAddress(hbmp)));
  } finally {
    if (!deleted) {
      DynComRawCleanup.deleteObject(DynComRawPointer.fromAddress(hbmp));
    }
  }
}

// --------------------------------------------------------------------------
// 4. Deterministic `using` disposal of DynComDispatchInvokeResult (promoted to /com)
// --------------------------------------------------------------------------
{
  const dispatchIface = DynCom.registerIUnknownInterface(
    'Windows.Win32.System.Com.IDispatch',
    IID_IDispatch,
  ).addMethodAt(
    6,
    'Invoke',
    new DynComMethodSig()
      .addIn(DynCom.i32Type())
      .addIn(DynCom.pointerType())
      .addIn(DynCom.u32Type())
      .addIn(DynCom.u16Type())
      .addIn(DynCom.dispatchParamsType())
      .addOptionalOut(DynCom.variantType())
      .addOptionalOut(DynCom.excepInfoType())
      .addOptionalOut(DynCom.u32Type())
      .captureDispatchInvokeHresult(),
  );

  const rawDoc = DynCom.coCreateInstance(CLSID_DOM_DOCUMENT_60, IID_IDispatch);
  try {
    using doc = IDispatch._fromNative(rawDoc);
    const [dispidLoadXml] = doc.getIDsOfNames(IID_NULL, ['loadXML'], 0);
    const iidNull = WinGuid.parse(IID_NULL);

    let disposedInvokeResult;
    {
      using xmlArg = DynComVariant.bstr('<root><w8>ok</w8></root>');
      using params = new DynComDispatchParams([xmlArg]);
      using invResult = dispatchIface.method(6).invokeDispatch(rawDoc, [
        DynCom.i32(dispidLoadXml),
        DynCom.iidPointer(iidNull),
        DynCom.u32(0),
        DynCom.u16(DISPATCH_METHOD),
        DynCom.dispatchParams(params),
        DynCom.boolValue(true),
        DynCom.boolValue(true),
        DynCom.boolValue(true),
      ]);
      disposedInvokeResult = invResult;
      assert.ok(invResult instanceof DynComDispatchInvokeResult);
      assert.equal(invResult.released, false);
      assert.equal(invResult.hresult, 0);
      const rawResultVar = invResult.takeResult();
      assert.ok(rawResultVar);
      let resultVar;
      try {
        resultVar = DynCom.takeVariant(rawResultVar);
      } finally {
        rawResultVar.release();
      }
      using _resultVar = resultVar;
      assert.equal(resultVar.toBool(), true);
    }
    assert.equal(disposedInvokeResult.released, true);
    assert.throws(() => disposedInvokeResult.takeResult(), /released/i);
  } finally {
    rawDoc.release();
  }

  // Also verify DynComRawMemory `using` disposal.
  let disposedMem;
  {
    using mem = DynComRawMemory.allocate(16, 8);
    disposedMem = mem;
    mem.writeU32(0, 0xdeadbeef);
    assert.equal(mem.readU32(0), 0xdeadbeef);
  }
  assert.equal(disposedMem.released, true);
}

console.log('wave8-pod-handles-disposal ok');
