// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import {
  DynWin32 as SafeDynWin32,
  DynWin32CallError,
  DynWin32NativeStruct,
  DynWin32OverlappedOperation,
  DynWin32Resource,
  DynWin32SelectedBitmap,
  readBitmapBgra,
  selectBitmap,
  type DynWin32BitmapBgra,
  DynWin32SubsystemContext,
  DynWin32Value,
  DynWinRtValue,
  asWin32Handle,
  asWin32Hwnd,
  type DynWin32BrandedNativeStruct,
  type DynWin32CleanupFailure,
  type DynWin32Handle,
  type DynWin32HandleInput,
  type DynWin32HwndInput,
  type DynWin32ResultTarget,
} from '../../dist/win32.js'
import {
  DynWin32 as AbiDynWin32,
  DynWin32CallResult,
  DynWin32Function,
  type DynWin32FunctionSpec,
  type DynWin32ParameterSpec,
  type DynWin32Resource as AbiResource,
  type DynWin32SubsystemContext as AbiSubsystemContext,
} from '../../dist/win32-abi.js'
import {
  DynWin32 as UnsafeDynWin32,
  DynWin32Unsafe,
  type DynWin32Resource as UnsafeResource,
  type DynWin32SubsystemContext as UnsafeSubsystemContext,
} from '../../dist/win32-unsafe.js'

import type * as Win32Tier1 from '../../dist/win32.js'
import type * as Win32AbiTier2 from '../../dist/win32-abi.js'

{
  using callback = DynWin32Unsafe.createCallback({ parameters: ['handle', 'pointer'], returnType: 'bool32' }, () => 0)
  const address: bigint = callback.address
  const error: string | null = callback.takeError()
  void [address, error]
  // @ts-expect-error void is not a parameter ABI
  DynWin32Unsafe.createCallback({ parameters: ['void'], returnType: 'void' }, () => {})
  // @ts-expect-error callbacks are not available on the safe facade
  SafeDynWin32.createCallback({ parameters: [], returnType: 'void' }, () => {})
}

function bitmapUsage(dc: DynWin32Resource<'HDC'>, bitmap: DynWin32Resource<'HBITMAP'>): void {
  {
    using guard: DynWin32SelectedBitmap = selectBitmap(dc, bitmap)
    const restored: boolean = guard.restored
    if (!restored) guard.restore()
    guard.close()
  }
  SafeDynWin32.selectBitmap(dc, bitmap).dispose()
  const image: DynWin32BitmapBgra = readBitmapBgra(dc, bitmap)
  const pixels: Buffer = SafeDynWin32.readBitmapBgra(dc.value, bitmap).pixels
  void [image.width, image.height, image.stride, pixels]
  // @ts-expect-error only managed DCs can be selected
  selectBitmap(dc.value, bitmap)
  // @ts-expect-error a bitmap cannot stand in for a DC
  SafeDynWin32.selectBitmap(bitmap, dc)
  // @ts-expect-error borrowed bitmaps cannot be leased
  readBitmapBgra(dc, bitmap.value)
  // @ts-expect-error wrong borrowed handle brand
  SafeDynWin32.readBitmapBgra(bitmap.value, bitmap)
  // @ts-expect-error guards must originate from selectBitmap
  new DynWin32SelectedBitmap()
}

function positiveUsage(
  resource: DynWin32Resource,
  abiResource: AbiResource,
  unsafeResource: UnsafeResource,
  subsystem: DynWin32SubsystemContext,
  abiSubsystem: AbiSubsystemContext,
  unsafeSubsystem: UnsafeSubsystemContext,
  nativeStruct: DynWin32NativeStruct,
  overlapped: DynWin32OverlappedOperation,
  callError: DynWin32CallError,
  winrtValue: DynWinRtValue,
  descriptor: string,
): void {
  // Safe tier helpers & disposal
  const val: DynWin32Value = SafeDynWin32.u32(42)
  const managed: DynWinRtValue | null = SafeDynWin32.toComObject(val)
  managed?.release()
  // @ts-expect-error Win32 COM results are nullable, never numeric handles.
  const invalidHandle: bigint = SafeDynWin32.toComObject(val)
  void invalidHandle
  const num: number = SafeDynWin32.toNumber(val)
  const failures: readonly DynWin32CleanupFailure[] = callError.cleanupFailures
  const target: DynWin32ResultTarget = failures[0].target
  const connect: DynWin32OverlappedOperation = SafeDynWin32.beginConnectNamedPipe(resource)
  const changes: DynWin32OverlappedOperation = SafeDynWin32.beginReadDirectoryChanges(
    resource,
    Buffer.alloc(128),
    false,
    1,
  )
  connect.cancel()
  changes.cancel()
  resource.close()
  resource.dispose()
  subsystem.close()
  subsystem.dispose()

  {
    using d1: DynWin32Resource = resource
    using d2: AbiResource = abiResource
    using d3: UnsafeResource = unsafeResource
    using s1: DynWin32SubsystemContext = subsystem
    using s2: AbiSubsystemContext = abiSubsystem
    using s3: UnsafeSubsystemContext = unsafeSubsystem
    using ws = SafeDynWin32.initializeWinsock()
    using gdi = AbiDynWin32.initializeGdiPlus()
    using mf = UnsafeDynWin32.initializeMediaFoundation()
    void [d1, d2, d3, s1, s2, s3, ws, gdi, mf]
  }

  // ABI tier plumbing (generated Apis.js surface, without unsafe escape hatches)
  const paramSpec: DynWin32ParameterSpec = { type: 'u32', direction: 'in' }
  const fnSpec: DynWin32FunctionSpec = {
    dll: 'kernel32.dll',
    entryPoint: 'GetTickCount',
    parameters: [paramSpec],
    returnType: 'u32',
  }
  const bound: DynWin32Function = DynWin32Function.bind(fnSpec)
  const callResult: DynWin32CallResult = bound.invoke([val])
  const created: DynWin32NativeStruct = AbiDynWin32.createNativeStruct(descriptor)
  AbiDynWin32.setNativeStructU32(created, descriptor, 'cb', created.length)
  AbiDynWin32.setNativeStructBool32(created, descriptor, 'flag', true)
  AbiDynWin32.setNativeStructPointer(created, descriptor, 'ptr', AbiDynWin32.nullPointer())
  const fieldU32: number = AbiDynWin32.getNativeStructU32(created, descriptor, 'cb')
  const taken: DynWin32Resource | null = AbiDynWin32.takeNativeStructResource(
    created,
    descriptor,
    'hProcess',
    'closeHandle',
  )
  const structPtr: DynWin32Value = AbiDynWin32.nativeStruct(created, descriptor, false)
  const structVal: DynWin32Value = AbiDynWin32.nativeStructValue(created, descriptor)
  const roundtrip: DynWin32NativeStruct = AbiDynWin32.toNativeStruct(val, descriptor)
  AbiDynWin32.assertNativeStructLayout(created, descriptor)
  const fieldAny: unknown = AbiDynWin32.getNativeStructField(created, descriptor, 0)
  AbiDynWin32.setNativeStructField(created, descriptor, 'cb', 16)
  const nestedView: DynWin32NativeStruct = AbiDynWin32.getNativeStructNestedView(
    created,
    descriptor,
    'inner',
  )
  const wideText: string = AbiDynWin32.readNativeStructUtf16Field(created, descriptor, 'title')
  AbiDynWin32.writeNativeStructUtf16Field(created, descriptor, 'title', 'ok')
  const ansiText: string = AbiDynWin32.readNativeStructAnsiField(created, descriptor, 'ansi')
  AbiDynWin32.writeNativeStructAnsiField(created, descriptor, 'ansi', 'ok')
  const cloned: DynWin32NativeStruct = AbiDynWin32.cloneNativeStruct(created, descriptor)
  const structAlign: number = created.alignment
  const structByteSize: number = created.byteSize
  const structFields: string[] = created.fieldNames
  const directClone: DynWin32NativeStruct = created.clone()

  // Branded Win32 handles, resources, and POD nominal structs
  type HKEY = DynWin32Handle<'HKEY'>
  type HWND = DynWin32Handle<'HWND'>
  type HICON = DynWin32Handle<'HICON'>
  const hkeyLocalMachine: HKEY = asWin32Handle<'HKEY'>(-2147483646n)
  const hwnd: HWND = asWin32Hwnd(Buffer.alloc(8))
  const hwndFromNum: HWND = asWin32Hwnd(0)
  const hicon: HICON = asWin32Handle<'HICON'>(123n)
  const acceptHwnd = (h: DynWin32HandleInput<'HWND'>) => void h
  const acceptHkey = (h: DynWin32HandleInput<'HKEY'>) => void h
  const acceptHwndHelper = (h: DynWin32HwndInput) => asWin32Hwnd(h)
  acceptHwnd(hwnd)
  acceptHwnd(hwndFromNum)
  acceptHwnd(0n)
  acceptHwnd(0)
  acceptHkey(hkeyLocalMachine)
  acceptHkey(0n)
  acceptHkey(0)
  acceptHwndHelper(Buffer.alloc(8))
  const typedHkeyRes = resource as unknown as DynWin32Resource<'HKEY'>
  const typedHkeyVal: HKEY = typedHkeyRes.value
  acceptHkey(typedHkeyRes)
  const brandedStruct = nativeStruct as unknown as DynWin32BrandedNativeStruct<'Tests.STARTUPINFOW'>
  const asRaw: DynWin32NativeStruct = brandedStruct

  // Unsafe tier retains manual unsafe escape hatches and legacy struct hooks
  const rawPtr: DynWin32Value = DynWin32Unsafe.pointer(0x1234n)
  const rawAddr: bigint = DynWin32Unsafe.pointerAddress(rawPtr)
  const mapi = UnsafeDynWin32.initializeMapiUtilities()
  UnsafeDynWin32.prepareNativeStructCall(nativeStruct, descriptor)
  UnsafeDynWin32.markNativeStructCallResult(nativeStruct, descriptor, true)
  mapi.dispose()

  void [
    num,
    target,
    overlapped,
    winrtValue,
    callResult,
    fieldU32,
    taken,
    structPtr,
    structVal,
    roundtrip,
    fieldAny,
    nestedView,
    wideText,
    ansiText,
    cloned,
    structAlign,
    structByteSize,
    structFields,
    directClone,
    hicon,
    typedHkeyVal,
    asRaw,
    rawAddr,
  ]
}

declare class SamplePOINT {
  private readonly __dynWin32NativeStructLayout: 'Windows.Win32.Foundation.POINT'
  x: number
  y: number
}
declare class SampleRECT {
  private readonly __dynWin32NativeStructLayout: 'Windows.Win32.Foundation.RECT'
  left: number
  top: number
  right: number
  bottom: number
}

function negativeUsage(
  win32Tier1: typeof Win32Tier1,
  win32AbiTier2: typeof Win32AbiTier2,
  nativeStruct: DynWin32NativeStruct,
  value: DynWin32Value,
  hkey: DynWin32Handle<'HKEY'>,
  hwnd: DynWin32Handle<'HWND'>,
  hicon: DynWin32Handle<'HICON'>,
  hkeyRes: DynWin32Resource<'HKEY'>,
  point: SamplePOINT,
  rect: SampleRECT,
): void {
  // @ts-expect-error a pipe operation needs a managed resource, not a raw handle
  SafeDynWin32.beginConnectNamedPipe(0n)
  // @ts-expect-error watchSubtree is a boolean
  SafeDynWin32.beginReadDirectoryChanges(hkeyRes, Buffer.alloc(128), 1, 1)
  // @ts-expect-error notifyFilter is a number, not a bigint
  SafeDynWin32.beginReadDirectoryChanges(hkeyRes, Buffer.alloc(128), false, 1n)
  // Tier 1 /win32 excludes ABI & unsafe plumbing
  // @ts-expect-error Tier 1 /win32 must not expose DynWin32Function
  void win32Tier1.DynWin32Function
  // @ts-expect-error Tier 1 /win32 must not expose DynWin32CallResult
  void win32Tier1.DynWin32CallResult
  // @ts-expect-error Tier 1 /win32 must not expose DynWin32Unsafe
  void win32Tier1.DynWin32Unsafe
  // @ts-expect-error Tier 1 /win32 DynWin32 must not expose createNativeStruct
  void win32Tier1.DynWin32.createNativeStruct
  // @ts-expect-error Tier 1 /win32 DynWin32 must not expose assertNativeStructLayout
  void win32Tier1.DynWin32.assertNativeStructLayout
  // @ts-expect-error Tier 1 /win32 DynWin32 must not expose getNativeStructField
  void win32Tier1.DynWin32.getNativeStructField
  // @ts-expect-error Tier 1 /win32 DynWin32 must not expose setNativeStructField
  void win32Tier1.DynWin32.setNativeStructField
  // @ts-expect-error Tier 1 /win32 DynWin32 must not expose getNativeStructNestedView
  void win32Tier1.DynWin32.getNativeStructNestedView
  // @ts-expect-error Tier 1 /win32 DynWin32 must not expose cloneNativeStruct
  void win32Tier1.DynWin32.cloneNativeStruct
  // @ts-expect-error Tier 1 /win32 DynWin32 must not expose initializeMapiUtilities
  void win32Tier1.DynWin32.initializeMapiUtilities
  // @ts-expect-error Tier 1 /win32 DynWin32 must not expose markNativeStructCallResult
  void win32Tier1.DynWin32.markNativeStructCallResult
  // @ts-expect-error Tier 1 /win32 DynWin32 must not expose prepareNativeStructCall
  void win32Tier1.DynWin32.prepareNativeStructCall

  // Branded handle anti-widening checks
  const takeHwnd = (h: DynWin32HandleInput<'HWND'>) => void h
  const takeHkey = (h: DynWin32HandleInput<'HKEY'>) => void h
  const takeFileRes = (r: DynWin32Resource<'HANDLE'>) => void r
  const takeRect = (r: SampleRECT | DynWin32NativeStruct) => void r
  // @ts-expect-error HKEY must be rejected where HWND is expected
  takeHwnd(hkey)
  // @ts-expect-error HICON must be rejected where HWND is expected
  takeHwnd(hicon)
  // @ts-expect-error DynWin32Resource<'HKEY'> must be rejected where HWND is expected
  takeHwnd(hkeyRes)
  // @ts-expect-error HWND must be rejected where HKEY is expected
  takeHkey(hwnd)
  // @ts-expect-error DynWin32Resource<'HKEY'> must be rejected where DynWin32Resource<'HANDLE'> is expected
  takeFileRes(hkeyRes)
  // @ts-expect-error asWin32Handle rejects Buffer (HWND-only via asWin32Hwnd)
  asWin32Handle<'HKEY'>(Buffer.alloc(8))
  // @ts-expect-error asWin32Hwnd rejects HKEY
  asWin32Hwnd(hkey)
  // @ts-expect-error POINT must be rejected where RECT | DynWin32NativeStruct is expected
  takeRect(point)
  // @ts-expect-error RECT cannot be assigned to SamplePOINT
  const badPoint: SamplePOINT = rect
  void badPoint

  // Tier 2 /win32/abi excludes unsafe escape hatches & legacy struct hooks
  // @ts-expect-error Tier 2 /win32/abi must not expose DynWin32Unsafe
  void win32AbiTier2.DynWin32Unsafe
  // @ts-expect-error Tier 2 /win32/abi DynWin32 must not expose initializeMapiUtilities
  void win32AbiTier2.DynWin32.initializeMapiUtilities
  // @ts-expect-error Tier 2 /win32/abi DynWin32 must not expose markNativeStructCallResult
  void win32AbiTier2.DynWin32.markNativeStructCallResult
  // @ts-expect-error Tier 2 /win32/abi DynWin32 must not expose prepareNativeStructCall
  void win32AbiTier2.DynWin32.prepareNativeStructCall

  // Carriers remain non-constructible and non-disposable carriers reject `using`
  // @ts-expect-error DynWin32Resource has a private constructor
  new DynWin32Resource()
  // @ts-expect-error DynWin32SubsystemContext has a private constructor
  new DynWin32SubsystemContext()
  // @ts-expect-error DynWin32NativeStruct is not a Symbol.dispose resource
  using badStruct = nativeStruct
  // @ts-expect-error DynWin32Value is not a Symbol.dispose resource
  using badValue = value
  void [badStruct, badValue]
}

void [positiveUsage, negativeUsage, bitmapUsage]
