// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import {
  AsyncStatus,
  DynWinRtImplementation,
  DynWinRtImplementationHandle,
  DynWinRtObject,
  DynWinRtValue,
  DynWinRtWinAppSdkContext,
  WinAppSdkBootstrapOptions,
  WinAppSdkInitializeOptions,
  WinRtDisplayId,
  WinRtIconId,
  WinRtObject,
  WinRtObjectInput,
  WinRtUnboxedObject,
  WinRtWindowId,
  WinGuid,
  getForWindow,
  getWindowNativeHandle,
  createGraphicsCaptureItemForMonitor,
  unwrapNativeValue,
  enterWinappsdk,
  findWinappsdkBootstrapDll,
  getDisplayIdFromMonitor,
  getIconFromIconId,
  getIconIdFromIcon,
  getMonitorFromDisplayId,
  getWindowFromWindowId,
  getWindowIdFromWindow,
  initWinappsdk,
  initializeWithWindow,
  sameWinrtObject,
  shutdownWinappsdk,
} from '../../dist/winrt.js'

function positiveUsage(value: DynWinRtValue, wrapper: DynWinRtObject, hwndBuf: Buffer): void {
  const interop = WinGuid.parse('3a3dcd6c-3eab-43dc-bcde-45671ce800c8')
  const target = WinGuid.parse('a5caee9b-8708-49d1-8d36-67d25a8da00c')
  const raw: DynWinRtValue = getForWindow(
    'Windows.ApplicationModel.DataTransfer.DataTransferManager',
    interop,
    getWindowNativeHandle(wrapper),
    target,
    3,
  )
  unwrapNativeValue(raw).release()
  unwrapNativeValue(wrapper).release()
  createGraphicsCaptureItemForMonitor(hwndBuf).release()
  // @ts-expect-error string handles are not native handles
  createGraphicsCaptureItemForMonitor('1')
  // @ts-expect-error a numeric handle is not a WinRT object
  unwrapNativeValue(1n)

  const dll: string | null = findWinappsdkBootstrapDll({ major: 2, minor: 2, arch: 'arm64', searchRoots: ['.'] })
  if (dll) initWinappsdk(2, 2, dll)
  // @ts-expect-error unsupported bootstrap architecture
  findWinappsdkBootstrapDll({ arch: 'x86' })
  initializeWithWindow(value, 0x10000)
  initializeWithWindow(value, 0x10000n)
  initializeWithWindow(wrapper, hwndBuf)
  initializeWithWindow(wrapper, new Uint8Array(8))

  const wid: WinRtWindowId = getWindowIdFromWindow(hwndBuf)
  const widFromNum: WinRtWindowId = getWindowIdFromWindow(0x10000)
  const widFromBigInt: WinRtWindowId = getWindowIdFromWindow(0x10000n)
  const hwnd1: bigint = getWindowFromWindowId(wid)
  const hwnd2: bigint = getWindowFromWindowId(wid.value)
  const hwnd3: bigint = getWindowFromWindowId(0x10000)

  const did: WinRtDisplayId = getDisplayIdFromMonitor(0x10001)
  const didFromBigInt: WinRtDisplayId = getDisplayIdFromMonitor(0x10001n)
  const hmon1: bigint = getMonitorFromDisplayId(did)
  const hmon2: bigint = getMonitorFromDisplayId(0x10001n)

  const iid: WinRtIconId = getIconIdFromIcon(0x1002b)
  const iidFromBigInt: WinRtIconId = getIconIdFromIcon(0x1002bn)
  const hicon1: bigint = getIconFromIconId(iid)
  const hicon2: bigint = getIconFromIconId(0x1002bn)

  const opts: WinAppSdkBootstrapOptions = {
    major: 1,
    minor: 8,
    versionTag: 'preview1',
    minVersion: [8000, 616, 304, 0],
    options:
      WinAppSdkInitializeOptions.OnNoMatchShowUi |
      WinAppSdkInitializeOptions.OnPackageIdentityNoop,
  }
  initWinappsdk()
  initWinappsdk(1, 8)
  initWinappsdk(1, 8, 'C:\\path\\Bootstrap.dll')
  initWinappsdk(opts)
  shutdownWinappsdk()

  const ctx: DynWinRtWinAppSdkContext = enterWinappsdk(opts)
  const _disposed: boolean = ctx.disposed
  const _pri: string = ctx.resourcePriPath()
  ctx.shutdown()
  ctx.dispose()

  const asyncId: number = value.asyncId()
  const asyncStatus: AsyncStatus = value.asyncStatus()
  const asyncErrorCode: number = value.asyncErrorCode()
  const startedStatus: AsyncStatus = AsyncStatus.Started
  const runtimeClassName: string | null = value.getRuntimeClassName()
  const unboxedDirect: WinRtUnboxedObject = value.unbox()
  const unboxedPreserved: WinRtUnboxedObject = value.unbox({ preserveType: true })
  const asWinRtObj: WinRtObject = wrapper
  const asLegacyObj: DynWinRtObject = asWinRtObj
  const asInput: WinRtObjectInput = asWinRtObj
  const same1: boolean = sameWinrtObject(value, wrapper)
  const same2: boolean = sameWinrtObject(wrapper, null)
  const same3: boolean = sameWinrtObject(undefined, null)
  const same4: boolean = sameWinrtObject(value, undefined)
  void [runtimeClassName, unboxedDirect, unboxedPreserved, asLegacyObj, asInput, same1, same2, same3, same4]

  function checkDisposable(
    impl: DynWinRtImplementation,
    handle: DynWinRtImplementationHandle<DynWinRtObject>,
  ): void {
    const _d1: Disposable = impl
    const _d2: Disposable = handle
    void [_d1, _d2]
  }

  void [
    widFromNum,
    widFromBigInt,
    hwnd1,
    hwnd2,
    hwnd3,
    didFromBigInt,
    hmon1,
    hmon2,
    iidFromBigInt,
    hicon1,
    hicon2,
    _disposed,
    _pri,
    asyncId,
    asyncStatus,
    asyncErrorCode,
    startedStatus,
    checkDisposable,
  ]
}

function negativeUsage(value: DynWinRtValue, buf: Buffer): void {
  // @ts-expect-error AsyncStatus only allows 0 | 1 | 2 | 3
  const _badStatus: AsyncStatus = 99
  void _badStatus
  // @ts-expect-error initializeWithWindow rejects string HWND
  initializeWithWindow(value, '0x10000')
  // @ts-expect-error initializeWithWindow rejects null receiver
  initializeWithWindow(null, 0)

  // @ts-expect-error HMONITOR is numeric-only (Buffer is only allowed for HWND)
  getDisplayIdFromMonitor(buf)
  // @ts-expect-error HICON is numeric-only (Buffer is only allowed for HWND)
  getIconIdFromIcon(buf)
  // @ts-expect-error getWindowFromWindowId rejects string
  getWindowFromWindowId('123')
  // @ts-expect-error getWindowIdFromWindow rejects string
  getWindowIdFromWindow('123')

  // @ts-expect-error minVersion tuple must have 4 elements
  initWinappsdk({ major: 1, minor: 8, minVersion: [1, 2, 3] })
  // @ts-expect-error initWinappsdk requires both major and minor
  initWinappsdk(1)
  // @ts-expect-error DynWinRtWinAppSdkContext has a private constructor
  new DynWinRtWinAppSdkContext()
  // @ts-expect-error sameWinrtObject rejects string primitive
  sameWinrtObject('not-an-object', value)
  // @ts-expect-error sameWinrtObject rejects plain object without _obj
  sameWinrtObject(value, {})
  // @ts-expect-error sameWinrtObject rejects numeric primitive
  sameWinrtObject(123, null)
}

void [positiveUsage, negativeUsage]
