// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import {
  DynWin32 as SafeDynWin32,
  DynWin32CallError,
  DynWin32NativeStruct,
  DynWin32OverlappedOperation,
  DynWin32Resource,
  DynWin32SubsystemContext,
  DynWin32Value,
  DynWinRtValue,
  type DynWin32CleanupFailure,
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
  const num: number = SafeDynWin32.toNumber(val)
  const failures: readonly DynWin32CleanupFailure[] = callError.cleanupFailures
  const target: DynWin32ResultTarget = failures[0].target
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
    rawAddr,
  ]
}

function negativeUsage(
  win32Tier1: typeof Win32Tier1,
  win32AbiTier2: typeof Win32AbiTier2,
  nativeStruct: DynWin32NativeStruct,
  value: DynWin32Value,
): void {
  // Tier 1 /win32 excludes ABI & unsafe plumbing
  // @ts-expect-error Tier 1 /win32 must not expose DynWin32Function
  void win32Tier1.DynWin32Function
  // @ts-expect-error Tier 1 /win32 must not expose DynWin32CallResult
  void win32Tier1.DynWin32CallResult
  // @ts-expect-error Tier 1 /win32 must not expose DynWin32Unsafe
  void win32Tier1.DynWin32Unsafe
  // @ts-expect-error Tier 1 /win32 DynWin32 must not expose createNativeStruct
  void win32Tier1.DynWin32.createNativeStruct
  // @ts-expect-error Tier 1 /win32 DynWin32 must not expose initializeMapiUtilities
  void win32Tier1.DynWin32.initializeMapiUtilities
  // @ts-expect-error Tier 1 /win32 DynWin32 must not expose markNativeStructCallResult
  void win32Tier1.DynWin32.markNativeStructCallResult
  // @ts-expect-error Tier 1 /win32 DynWin32 must not expose prepareNativeStructCall
  void win32Tier1.DynWin32.prepareNativeStructCall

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

void [positiveUsage, negativeUsage]
