// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import test from 'ava'
import { execFileSync } from 'node:child_process'

import {
  AsyncStatus,
  DynWinRtError,
  DynWinRtMethodSig,
  DynWinRtType,
  DynWinRtValue,
  WinAppSdkInitializeOptions,
  WinGuid,
  createGraphicsCaptureItemForMonitor,
  createGraphicsCaptureItemForWindow,
  getDataTransferManagerForWindow,
  getForWindow,
  getSystemMediaTransportControlsForWindow,
  getWindowNativeHandle,
  showShareUiForWindow,
  unwrapNativeValue,
  enterWinappsdk,
  getDisplayIdFromMonitor,
  getIconFromIconId,
  getIconIdFromIcon,
  getMonitorFromDisplayId,
  getWindowFromWindowId,
  getWindowIdFromWindow,
  getWinappsdkResourcePriPath,
  initWinappsdk,
  initializeWithWindow,
  sameWinrtObject,
  shutdownWinappsdk,
  toWinrtObject,
} from '../dist/winrt.js'
import { DynCom } from '../dist/com-unsafe.js'

const E_NOINTERFACE = 0x80004002 | 0
const HRESULT_ERROR_MOD_NOT_FOUND = 0x8007007e | 0
const POINTER_WIDTH = process.arch === 'ia32' ? 4 : 8
const POINTER_MAX = (1n << BigInt(POINTER_WIDTH * 8)) - 1n

// Set DYNWINRT_DESKTOP_JS to the generated SDK directory on an interactive desktop.
if (process.env.DYNWINRT_DESKTOP_JS) {
  test('projectAs wraps desktop factory results without activating a new instance', (t) => {
    // Run the generated CommonJS outside AVA's TypeScript module loader.
    const script = `
      const assert = require('node:assert/strict')
      const runtime = require('@microsoft/dynwinrt')
      const sdk = require(process.env.DYNWINRT_DESKTOP_JS)
      const { DynWin32MessageWindow } = require('@microsoft/dynwinrt/win32')
      function check(raw, type) {
        const item = sdk.projectAs(raw, type)
        raw.release()
        const copy = runtime.unwrapNativeValue(item)
        assert(runtime.sameWinrtObject(copy, item))
        copy.release()
        if (type === sdk.GraphicsCaptureItem) assert(item.size.width > 0)
        sdk.releaseProjected(item)
        assert.throws(() => runtime.unwrapNativeValue(item), /released/)
      }
      const window = new DynWin32MessageWindow(() => {})
      try {
        check(runtime.getDataTransferManagerForWindow(window.hwnd), sdk.DataTransferManager)
        check(runtime.getSystemMediaTransportControlsForWindow(window.hwnd), sdk.SystemMediaTransportControls)
        if (process.env.DYNWINRT_HMONITOR) {
          check(runtime.createGraphicsCaptureItemForMonitor(BigInt(process.env.DYNWINRT_HMONITOR)), sdk.GraphicsCaptureItem)
        }
      } finally {
        window.close()
      }
    `
    t.notThrows(() => execFileSync(process.execPath, ['-e', script]))
  })
}

function encodePointerLE(value: bigint): Buffer {
  const buf = Buffer.alloc(POINTER_WIDTH)
  if (POINTER_WIDTH === 8) {
    buf.writeBigUInt64LE(value, 0)
  } else {
    buf.writeUInt32LE(Number(value), 0)
  }
  return buf
}

function createUri(): DynWinRtValue {
  const factory = DynWinRtValue.activationFactory('Windows.Foundation.Uri')
  const iid = WinGuid.parse('44A9796F-723E-4FDF-A218-033E75B0C084')
  const iface = DynWinRtType.registerInterface('IUriRuntimeClassFactory', iid)
  iface.addMethod(
    'CreateUri',
    new DynWinRtMethodSig().addIn(DynWinRtType.hstring()).addOut(DynWinRtType.object()),
  )
  const castFactory = factory.cast(iid)
  return iface.method(6).invoke(castFactory, [DynWinRtValue.hstring('https://example.com')])
}

function createFileOpenPicker(): DynWinRtValue {
  const factory = DynWinRtValue.activationFactory('Windows.Storage.Pickers.FileOpenPicker')
  const iid = WinGuid.parse('00000035-0000-0000-C000-000000000046')
  const iface = DynWinRtType.registerInterface('IActivationFactory', iid)
  iface.addMethod('ActivateInstance', new DynWinRtMethodSig().addOut(DynWinRtType.object()))
  return iface.method(6).invoke(factory, [])
}

test('native copies own independent handles and validate live receivers', (t) => {
  const uri = createUri()
  const wrapper = { _obj: uri }
  const copy = unwrapNativeValue(wrapper)
  t.not(copy, uri)
  t.true(sameWinrtObject(copy, uri))
  unwrapNativeValue(copy).release()
  const err = t.throws(() => getWindowNativeHandle(wrapper)) as DynWinRtError
  t.is(err.hresult, E_NOINTERFACE)
  uri.release()
  t.throws(() => unwrapNativeValue(wrapper), { message: /released/ })
  t.throws(() => unwrapNativeValue(DynCom.bstr('not WinRT')), { message: /Classic COM/ })
  t.throws(() => unwrapNativeValue(DynCom.pointer(Buffer.alloc(8))), { message: /pointer storage/ })
  t.is(unwrapNativeValue(DynWinRtValue.i32(42)).toNumber(), 42)
  t.false(copy.isNull())
  copy.release()
})

test('desktop factories validate handles and reject wrong ABI slots before dispatch', (t) => {
  const iid = WinGuid.parse('3a3dcd6c-3eab-43dc-bcde-45671ce800c8')
  for (const fn of [
    createGraphicsCaptureItemForMonitor,
    createGraphicsCaptureItemForWindow,
    getDataTransferManagerForWindow,
    getSystemMediaTransportControlsForWindow,
    showShareUiForWindow,
  ]) {
    for (const input of [0, 0n, encodePointerLE(0n), new Uint8Array(POINTER_WIDTH)]) {
      const err = t.throws(() => fn(input)) as DynWinRtError
      t.is(err.hresult, 0x80070057 | 0)
    }
    t.throws(() => fn(POINTER_MAX + 1n))
    t.throws(() => fn(Buffer.alloc(POINTER_WIDTH - 1)))
  }
  for (const slot of [4, 6, 3.5, 2 ** 32 + 3]) {
    t.throws(() => getForWindow('Windows.ApplicationModel.DataTransfer.DataTransferManager', iid, 1, iid, slot))
  }
})

test('initializeWithWindow succeeds on stock Windows FileOpenPicker with raw, wrapper, bigint, number, and Electron Buffer/Uint8Array HWNDs', (t) => {
  const picker = createFileOpenPicker()
  try {
    t.notThrows(() => initializeWithWindow(picker, 0))
    t.notThrows(() => initializeWithWindow(picker, 0x00010000))
    t.notThrows(() => initializeWithWindow(picker, 0x00010000n))
    t.notThrows(() => initializeWithWindow({ _obj: picker }, encodePointerLE(0x00010000n)))
    t.notThrows(() =>
      initializeWithWindow({ _obj: picker }, new Uint8Array(encodePointerLE(0x00010000n))),
    )
  } finally {
    picker.release()
  }
})

test('initializeWithWindow surfaces E_NOINTERFACE on Uri with DynWinRtError.hresult', (t) => {
  const uri = createUri()
  try {
    const err = t.throws(() => initializeWithWindow(uri, 0x10000)) as DynWinRtError
    t.is(err.hresult, E_NOINTERFACE)
    t.is(err.code, 'GenericFailure')

    const wrapperErr = t.throws(() =>
      initializeWithWindow({ _obj: uri }, encodePointerLE(0x10000n)),
    ) as DynWinRtError
    t.is(wrapperErr.hresult, E_NOINTERFACE)
  } finally {
    uri.release()
  }
})

test('initializeWithWindow validates receivers and pointer-width HWND inputs strictly', (t) => {
  const picker = createFileOpenPicker()
  try {
    // Bad receivers
    t.throws(() => initializeWithWindow(null as unknown as DynWinRtValue, 0))
    t.throws(() => initializeWithWindow({} as unknown as DynWinRtValue, 0))
    t.throws(() => initializeWithWindow({ _obj: 'not-a-value' as unknown as DynWinRtValue }, 0))
    t.throws(() => initializeWithWindow(DynWinRtValue.i32(1), 0))
    t.throws(() => initializeWithWindow(DynWinRtValue.nullValue(), 0))
    t.throws(() => initializeWithWindow(DynCom.nullComValue(), 0))

    // Bad HWNDs
    t.throws(() => initializeWithWindow(picker, -1))
    t.throws(() => initializeWithWindow(picker, -1n))
    t.throws(() => initializeWithWindow(picker, 1.5))
    t.throws(() => initializeWithWindow(picker, Number.NaN))
    t.throws(() => initializeWithWindow(picker, Number.POSITIVE_INFINITY))
    t.throws(() => initializeWithWindow(picker, Number.MAX_SAFE_INTEGER + 1))
    t.throws(() => initializeWithWindow(picker, POINTER_MAX + 1n))
    t.throws(() => initializeWithWindow(picker, Buffer.alloc(POINTER_WIDTH - 1)))
    t.throws(() => initializeWithWindow(picker, Buffer.alloc(POINTER_WIDTH + 1)))
    t.throws(() => initializeWithWindow(picker, new Uint8Array(new SharedArrayBuffer(POINTER_WIDTH))))
    t.throws(() => initializeWithWindow(picker, '0x1000' as unknown as number))
  } finally {
    picker.release()
  }

  // Released receiver becomes null and must fail before COM dispatch.
  t.throws(() => initializeWithWindow(picker, 0))
})

test('Microsoft.UI.Interop handle-to-ID helpers enforce HWND vs numeric handle contracts and fail closed when uninitialized', (t) => {
  // HWND accepts Buffer/Uint8Array of exact pointer width, bigint, number
  for (const input of [0x1000c, 0x1000cn, encodePointerLE(0x1000cn)]) {
    const err = t.throws(() => getWindowIdFromWindow(input)) as DynWinRtError
    t.is(err.hresult, HRESULT_ERROR_MOD_NOT_FOUND)
    t.regex(err.message, /Microsoft\.Internal\.FrameworkUdk\.dll/)
  }
  t.throws(() => getWindowIdFromWindow(Buffer.alloc(2)))
  t.throws(() => getWindowIdFromWindow(-1))
  t.throws(() => getWindowIdFromWindow(POINTER_MAX + 1n))

  // HMONITOR and HICON reject Buffers (only HWND accepts Buffer/Uint8Array)
  for (const fn of [getDisplayIdFromMonitor, getIconIdFromIcon]) {
    t.throws(() => fn(encodePointerLE(0x10001n) as unknown as bigint))
    t.throws(() => fn(-1))
    t.throws(() => fn(1.5))
    t.throws(() => fn(POINTER_MAX + 1n))
    const err = t.throws(() => fn(0x10001)) as DynWinRtError
    t.is(err.hresult, HRESULT_ERROR_MOD_NOT_FOUND)
  }
})

test('Microsoft.UI.Interop ID-to-handle helpers accept { value: bigint }, bigint, number and fail closed when uninitialized', (t) => {
  for (const fn of [getWindowFromWindowId, getMonitorFromDisplayId, getIconFromIconId]) {
    t.throws(() => fn(-1))
    t.throws(() => fn(-1n))
    t.throws(() => fn(1n << 64n))
    t.throws(() => fn({ value: -1n }))
    t.throws(() => fn({ value: 1n << 64n }))
    t.throws(() => fn('123' as unknown as bigint))
    t.throws(() => fn([] as unknown as bigint))

    for (const candidate of [0, 0x1000cn, { value: 0x1000cn }]) {
      const err = t.throws(() => fn(candidate)) as DynWinRtError
      t.is(err.hresult, HRESULT_ERROR_MOD_NOT_FOUND)
      t.regex(err.message, /Microsoft\.Internal\.FrameworkUdk\.dll/)
    }
  }
})

test('WinAppSDK bootstrap shutdown and option validation work cleanly without WinAppSDK DLLs', (t) => {
  t.is(WinAppSdkInitializeOptions.None, 0)
  t.is(WinAppSdkInitializeOptions.OnErrorDebugBreak, 1)
  t.is(WinAppSdkInitializeOptions.OnErrorDebugBreakIfDebuggerAttached, 2)
  t.is(WinAppSdkInitializeOptions.OnErrorFailFast, 4)
  t.is(WinAppSdkInitializeOptions.OnNoMatchShowUi, 8)
  t.is(WinAppSdkInitializeOptions.OnPackageIdentityNoop, 16)

  // Uninitialized shutdownWinappsdk() is an idempotent no-op.
  t.notThrows(() => shutdownWinappsdk())
  t.notThrows(() => shutdownWinappsdk())

  const prev = process.env.WINAPPSDK_BOOTSTRAP_DLL_PATH
  delete process.env.WINAPPSDK_BOOTSTRAP_DLL_PATH
  try {
    t.throws(() => initWinappsdk(1.5, 8), { message: /u16 range/ })
    t.throws(() => initWinappsdk(1, Number.NaN), { message: /u16 range/ })
    t.throws(() => initWinappsdk(Number.POSITIVE_INFINITY, 8), { message: /u16 range/ })
    t.throws(() => initWinappsdk(-1, 8), { message: /u16 range/ })
    t.throws(() => initWinappsdk(65536, 0), { message: /u16 range/ })
    t.throws(() => enterWinappsdk(1.5, 8), { message: /u16 range/ })
    t.throws(() => initWinappsdk({ major: 1, minor: 8, options: 1.5 }), { message: /u32 range/ })
    t.throws(() => initWinappsdk({ major: 1, minor: 8, options: Number.NaN }), {
      message: /u32 range/,
    })
    t.throws(() => initWinappsdk({ major: 1, minor: 8, options: Number.POSITIVE_INFINITY }), {
      message: /u32 range/,
    })
    t.throws(() => initWinappsdk({ major: 1, minor: 8, minVersion: '1.2.3' }), {
      message: /four dot-separated/,
    })
    t.throws(
      () =>
        initWinappsdk({
          major: 1,
          minor: 8,
          minVersion: [1, 2, 3] as unknown as readonly [number, number, number, number],
        }),
      { message: /4 components/ },
    )
    t.throws(() => initWinappsdk({ major: 1, minor: 8, minVersion: -1n }), {
      message: /unsigned 64-bit/,
    })
    t.throws(() => initWinappsdk({ major: 1, minor: 8, options: -1 }), {
      message: /u32 range/,
    })
    t.throws(() => initWinappsdk({ major: 1, minor: 8, versionTag: 'bad\0tag' }), {
      message: /NUL/,
    })
    t.throws(
      () =>
        enterWinappsdk({
          major: 1,
          minor: 8,
          versionTag: 'preview1',
          minVersion: [8000, 1, 2, 3],
          options: WinAppSdkInitializeOptions.OnPackageIdentityNoop,
        }),
      { message: /bootstrap DLL path is required/ },
    )
  } finally {
    if (prev !== undefined) process.env.WINAPPSDK_BOOTSTRAP_DLL_PATH = prev
  }
})

test('getWinappsdkResourcePriPath delegates to the Windows package graph instead of requiring global initWinappsdk', (t) => {
  // Without any WinAppSDK initialization on an unpackaged process, the native
  // package-graph query fails with a structured DynWinRtError (with HRESULT),
  // never the legacy JS-global-slot error message.
  const err = t.throws(() => getWinappsdkResourcePriPath()) as DynWinRtError
  t.is(typeof err.hresult, 'number')
  t.notRegex(err.message, /call initWinappsdk before requesting its resources/i)
})

test('DynWinRtValue exposes IAsyncInfo asyncId, asyncStatus, asyncErrorCode and AsyncStatus constants', async (t) => {
  t.is(AsyncStatus.Started, 0)
  t.is(AsyncStatus.Completed, 1)
  t.is(AsyncStatus.Canceled, 2)
  t.is(AsyncStatus.Error, 3)

  // Non-async values fail cleanly with explicit errors.
  const scalar = DynWinRtValue.i32(42)
  t.throws(() => scalar.asyncId(), { message: /not an async value/i })
  t.throws(() => scalar.asyncStatus(), { message: /not an async value/i })
  t.throws(() => scalar.asyncErrorCode(), { message: /not an async value/i })

  // Real WinRT IAsyncOperation<bool>: InMemoryRandomAccessStream.FlushAsync()
  const activationIid = WinGuid.parse('00000035-0000-0000-C000-000000000046')
  const outputIid = WinGuid.parse('905a0fe6-bc53-11df-8c49-001e4fc686da')
  const closableIid = WinGuid.parse('30d5a829-7fa4-4026-83bb-d75bae4ea99e')
  const activation = DynWinRtType.registerInterface('IActivationFactory', activationIid)
    .addMethod('ActivateInstance', new DynWinRtMethodSig().addOut(DynWinRtType.object()))
    .method(6)
  const outputType = DynWinRtType.registerInterface('Windows.Storage.Streams.IOutputStream', outputIid)
    .addMethod(
      'WriteAsync',
      new DynWinRtMethodSig()
        .addIn(DynWinRtType.interface(WinGuid.parse('905a0fe0-bc53-11df-8c49-001e4fc686da')))
        .addOut(DynWinRtType.iAsyncOperationWithProgress(DynWinRtType.u32(), DynWinRtType.u32())),
    )
    .addMethod(
      'FlushAsync',
      new DynWinRtMethodSig().addOut(DynWinRtType.iAsyncOperation(DynWinRtType.boolType())),
    )
  const closeMethod = DynWinRtType.registerInterface('Windows.Foundation.IClosable', closableIid)
    .addMethod('Close', new DynWinRtMethodSig())
    .method(6)

  const rawFactory = DynWinRtValue.activationFactory('Windows.Storage.Streams.InMemoryRandomAccessStream')
  const factory = rawFactory.cast(activationIid)
  rawFactory.release()
  const stream = activation.invoke(factory, [])
  factory.release()
  const output = stream.cast(outputIid)
  const closable = stream.cast(closableIid)
  stream.release()
  try {
    const op = outputType.method(7).invoke(output, [])
    try {
      t.throws(() => unwrapNativeValue(op), { message: /single-shot WinRT async operation/ })
      const id = op.asyncId()
      t.is(typeof id, 'number')
      t.true(Number.isInteger(id) && id >= 0)
      const beforeStatus = op.asyncStatus()
      t.true(beforeStatus === AsyncStatus.Started || beforeStatus === AsyncStatus.Completed)
      const result = await op.toPromise()
      t.true(result.toBool())
      t.is(op.asyncStatus(), AsyncStatus.Completed)
      t.is(op.asyncErrorCode(), 0)
    } finally {
      op.release()
    }
  } finally {
    closeMethod.invokeAll(closable, [])
    closable.release()
    output.release()
  }
})

test('sameWinrtObject compares canonical COM IUnknown identity across views, wrappers, nulls, and rejects invalid/released inputs', (t) => {
  const uri1 = createUri()
  const uri2 = createUri()
  const iuriIid = WinGuid.parse('9E365E57-48B2-4160-956F-C7385120BBFC')
  const istringableIid = WinGuid.parse('96369F54-8EB6-48F0-ABCE-C1B211E627C3')
  const iuriView = uri1.cast(iuriIid)
  const stringableView = uri1.cast(istringableIid)
  const boxed = toWinrtObject('hello-identity')
  const ipropIid = WinGuid.parse('4BD682DD-7554-40E9-9A9B-82654EDE7E62')
  const propView = boxed.cast(ipropIid)
  const nullVal = DynWinRtValue.nullValue()
  const xmlFactory = DynWinRtValue.activationFactory('Windows.Data.Xml.Dom.XmlDocument')
  const activationIid = WinGuid.parse('00000035-0000-0000-C000-000000000046')
  const activation = DynWinRtType.registerInterface('IActivationFactory', activationIid)
    .addMethod('ActivateInstance', new DynWinRtMethodSig().addOut(DynWinRtType.object()))
    .method(6)
  const xmlDoc = activation.invoke(xmlFactory, [])
  const xmlNodeIid = WinGuid.parse('1C741D59-2122-47D5-A856-83F3D4214875')
  const xmlNodeView = xmlDoc.cast(xmlNodeIid)

  try {
    // Null / undefined equivalence
    const nullCom = DynCom.nullComValue()
    try {
      t.true(sameWinrtObject(null, null))
      t.true(sameWinrtObject(undefined, undefined))
      t.true(sameWinrtObject(null, undefined))
      t.true(sameWinrtObject(nullVal, null))
      t.true(sameWinrtObject(undefined, nullVal))
      t.true(sameWinrtObject({ _obj: nullVal }, null))
      t.true(sameWinrtObject(nullCom, null))
    } finally {
      nullCom.release()
    }

    // Live vs null
    t.false(sameWinrtObject(uri1, null))
    t.false(sameWinrtObject(null, uri1))
    t.false(sameWinrtObject(uri1, undefined))
    t.false(sameWinrtObject({ _obj: uri1 }, nullVal))

    // Same COM object across distinct interface views & wrapper objects
    t.true(sameWinrtObject(uri1, uri1))
    t.true(sameWinrtObject(uri1, iuriView))
    t.true(sameWinrtObject(iuriView, stringableView))
    t.true(sameWinrtObject({ _obj: iuriView }, { _obj: stringableView }))
    t.true(sameWinrtObject(uri1, { _obj: stringableView }))
    t.true(sameWinrtObject(boxed, propView))
    t.true(sameWinrtObject(xmlDoc, xmlNodeView))

    // Callable wrapper (function with _obj, like generated delegates)
    const fnWrapper = Object.assign(() => {}, { _obj: stringableView })
    t.true(sameWinrtObject(fnWrapper, iuriView))

    // Distinct COM objects
    t.false(sameWinrtObject(uri1, uri2))
    t.false(sameWinrtObject({ _obj: iuriView }, { _obj: uri2 }))
    t.false(sameWinrtObject(uri1, xmlDoc))
    t.false(sameWinrtObject(boxed, uri1))

    // Invalid JS inputs throw TypeError (including when the other operand is null)
    const comBstr = DynCom.bstr('classic-com')
    const comBuf = DynCom.buffer(Buffer.from([1, 2, 3, 4]))
    try {
      for (const bad of [
        42,
        'str',
        true,
        1n,
        Symbol('s'),
        {},
        Object.create(null),
        () => {},
        { _obj: null },
        { _obj: 'not-a-value' },
        DynWinRtValue.i32(7),
        DynWinRtValue.hstring('abc'),
        comBstr,
        comBuf,
      ]) {
        t.throws(() => sameWinrtObject(bad as unknown as DynWinRtValue, uri1), {
          instanceOf: TypeError,
        })
        t.throws(() => sameWinrtObject(null, bad as unknown as DynWinRtValue), {
          instanceOf: TypeError,
        })
      }
    } finally {
      comBuf.release()
      comBstr.release()
    }

    // Released DynWinRtValue handles are rejected cleanly
    const temp = createUri()
    temp.release()
    t.throws(() => sameWinrtObject(temp, uri1), { message: /released/i })
    t.throws(() => sameWinrtObject(null, temp), { message: /released/i })
    t.throws(() => sameWinrtObject({ _obj: temp }, null), { message: /released/i })
    t.throws(() => sameWinrtObject(temp, temp), { message: /released/i })

    const releasedNull = DynWinRtValue.nullValue()
    releasedNull.release()
    t.throws(() => sameWinrtObject(releasedNull, null), { message: /released/i })
  } finally {
    xmlNodeView.release()
    xmlDoc.release()
    xmlFactory.release()
    nullVal.release()
    propView.release()
    boxed.release()
    stringableView.release()
    iuriView.release()
    uri2.release()
    uri1.release()
  }
})
