// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import test from 'ava'

import {
  DynWinRtError,
  DynWinRtMethodSig,
  DynWinRtType,
  DynWinRtValue,
  WinAppSdkInitializeOptions,
  WinGuid,
  enterWinappsdk,
  getDisplayIdFromMonitor,
  getIconFromIconId,
  getIconIdFromIcon,
  getMonitorFromDisplayId,
  getWindowFromWindowId,
  getWindowIdFromWindow,
  initWinappsdk,
  initializeWithWindow,
  shutdownWinappsdk,
} from '../dist/winrt.js'
import { DynCom } from '../dist/com-unsafe.js'

const E_NOINTERFACE = 0x80004002 | 0
const HRESULT_ERROR_MOD_NOT_FOUND = 0x8007007e | 0
const POINTER_WIDTH = process.arch === 'ia32' ? 4 : 8
const POINTER_MAX = (1n << BigInt(POINTER_WIDTH * 8)) - 1n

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
