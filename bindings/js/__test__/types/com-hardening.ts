// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import {
  COM_APARTMENT_MTA,
  COM_APARTMENT_STA,
  DynComAllocation,
  DynComApartment,
  DynComAudioFormat,
  DynComClsCtx,
  type DynComDecimal,
  DynComDispatch,
  DynComDispatchInvokeResult,
  DynComDispatchParams,
  DynComError,
  DynComExcepInfo,
  DynComFormatEtc,
  DynComOwnedHandle,
  DynComPropVariant,
  DynComSafeArray,
  DynComSink,
  DynComStatStg,
  DynComStgMedium,
  DynComVariant,
  WinGuid,
  coGetObject,
  getRunningObjectTable,
  coUninitialize,
  enterComApartment,
  getErrorInfo,
  initializeCom,
} from '../../dist/com.js'

import {
  DynCom,
  DynComBorrowedCopyPlan,
  DynComInterface,
  DynComMethodHandle,
  DynComMethodSig,
  DynComType,
  __activateAudioInterfaceAsync,
  __comProjectionIid,
  __registerComProjection,
} from '../../dist/com-abi.js'
import {
  DynComRawMemory,
  DynComRawOwnedComPointer,
  DynComRawStructLayout,
  DynComRawUnionLayout,
  DynComUnsafe,
} from '../../dist/com-unsafe.js'
import {
  DynComRawMemory as AliasRawMemory,
  DynComRawOwnedComPointer as AliasRawOwnedComPointer,
} from '../../dist/com-unsafe-raw.js'

import type * as WinRtRoot from '../../dist/winrt.js'
import type * as ComTier1 from '../../dist/com.js'
import type * as ComAbiTier2 from '../../dist/com-abi.js'

export function useDispatch(value: ComTier1.DynWinRtValue) {
  using dispatch = new DynComDispatch(value)
  using item: DynComVariant | null = dispatch.get('Item', 'key')
  dispatch.put('Item', item, 'key')
  dispatch.putRef('Item', dispatch, 'key')
  dispatch.dispose()
  // @ts-expect-error dispose takes no arguments
  dispatch.dispose(true)
  // @ts-expect-error Raw pointer values are not COM objects
  new DynComDispatch(1n)
  // @ts-expect-error Use an explicit SAFEARRAY, not a host array
  dispatch.call('Add', 'key', [])
}

function positiveUsage(
  iface: DynComInterface,
  allocation: DynComAllocation,
  excepInfo: DynComExcepInfo,
  statStg: DynComStatStg,
  ownedHandle: DynComOwnedHandle,
  invokeResult: DynComDispatchInvokeResult,
  err: DynComError,
): void {
  initializeCom()
  coUninitialize()
  initializeCom(COM_APARTMENT_STA)
  coUninitialize()
  DynCom.initialize(COM_APARTMENT_MTA)
  coUninitialize()
  enterComApartment(COM_APARTMENT_MTA).dispose()
  initializeCom(0)
  coUninitialize()
  const errInfo = getErrorInfo()
  const iid = '00000001-0000-0000-c000-000000000046'
  const name = 'clsid:00021401-0000-0000-c000-000000000046'
  const rot: ComTier1.DynWinRtValue = getRunningObjectTable()
  rot.release()
  coGetObject(name, iid).release()
  DynCom.coGetObject(name, WinGuid.parse(iid)).release()
  DynCom.getRunningObjectTable().release()

  const apt: DynComApartment = enterComApartment(1)
  const aptType: number = apt.apartmentType
  const aptDisposed: boolean = apt.disposed
  apt.dispose()

  const clsctx: DynComClsCtx = DynComClsCtx.All
  const obj = DynCom.coCreateInstance('00021401-0000-0000-c000-000000000046', WinGuid.parse('00000000-0000-0000-c000-000000000046'), clsctx)
  const factory = DynCom.coGetClassObject('00021401-0000-0000-c000-000000000046', WinGuid.parse('00000000-0000-0000-c000-000000000046'), DynComClsCtx.LocalServer)

  const sink: DynComSink = DynCom.createIUnknownSinkHandle(iface, () => 0)
  const sinkClosed: boolean = sink.isClosed
  const sinkErr: string | null = sink.takeError()
  const sinkVal = sink.toValue()
  sink.disconnect()
  sink.dispose()
  DynCom.disconnectSink(sinkVal)
  const rawSinkErr: string | null = DynCom.takeSinkError(sinkVal)

  // Uint8Array inputs accepted alongside Buffer.
  const u8 = new Uint8Array([1, 2, 3, 4])
  const medium = DynComStgMedium.hglobal(u8)
  const fileFormat: DynComFormatEtc = DynComFormatEtc.file(13)
  const streamFormat: DynComFormatEtc = DynComFormatEtc.stream(13, 1, -1)
  using file = DynComStgMedium.fromOwnedFile('C:\\scratch\\disposable.bin')
  const path: string = file.filePath()
  using stream = DynComStgMedium.fromStream(obj)
  const tag: number = stream.tymed
  const raw: ComTier1.DynWinRtValue = stream.toStream()
  const carrier = DynCom.stgMedium(stream)
  DynCom.takeStgMedium(carrier).release()
  void [fileFormat, streamFormat, path, tag, raw]
  // @ts-expect-error Only managed interface values can supply an IStream.
  DynComStgMedium.fromStream(u8)
  // @ts-expect-error STGMEDIUM has no uninitialized constructor.
  new DynComStgMedium()
  // @ts-expect-error PROPVARIANT requires an explicit factory.
  new DynComPropVariant()
  // @ts-expect-error An owned file must have a string path.
  DynComStgMedium.fromOwnedFile(1n)
  // @ts-expect-error FORMATETC does not accept a caller-supplied TYMED mask.
  DynComFormatEtc.stream(13, 1, -1, 3)
  const numbers: number[] = DynComPropVariant.u32Vector([1]).toNumbers()
  const times: bigint[] = DynComPropVariant.filetimeVector([1n]).toBigints()
  const flags: boolean[] = DynComPropVariant.boolVector([true]).toBools()
  const strings: string[] = DynComPropVariant.stringVector(['x']).toStrings()
  const guids: WinGuid[] = DynComPropVariant.guidVector([WinGuid.parse(iid)]).toGuids()
  void [numbers, times, flags, strings, guids]
  // @ts-expect-error 64-bit vector elements must not lose precision.
  DynComPropVariant.u64Vector([1])
  // @ts-expect-error GUID vectors take typed WinGuid objects.
  DynComPropVariant.guidVector([iid])
  // @ts-expect-error Each vector element must match its tag.
  DynComPropVariant.boolVector([1])
  const audio = DynComAudioFormat.fromBuffer(u8)
  const audioEx = DynComAudioFormat.waveFormatEx(1, 2, 48000, 192000, 4, 16, u8)
  const prop = DynComPropVariant.blob(u8)
  using mem = DynComRawMemory.allocate(16, 8)
  mem.writeBytes(0, u8)
  const rawStruct = DynComRawStructLayout.fromDescriptor('{}').createValue(u8)
  const rawUnion = DynComRawUnionLayout.fromDescriptor('{}').createValue('f', u8)

  // Dispose methods & `using` on COM resources (including promoted DynComDispatchInvokeResult).
  allocation.dispose()
  excepInfo.dispose()
  statStg.dispose()
  ownedHandle.dispose()
  prop.dispose()
  const invokeReleased: boolean = invokeResult.released
  invokeResult.release()
  invokeResult.dispose()
  {
    using disposableInvoke: DynComDispatchInvokeResult = invokeResult
    using disposableRawMem: AliasRawMemory = AliasRawMemory.allocate(8, 8)
    using disposableOwned: AliasRawOwnedComPointer = AliasRawOwnedComPointer.addRef(obj)
    void [disposableInvoke, disposableRawMem, disposableOwned]
  }
  const v = DynComVariant.i32(1)
  const vt: number = v.vt
  const date: number = DynComVariant.date(-1.25).toDate()
  const currency: bigint = DynComVariant.currency(-10000n).toCurrency()
  const decimal: DynComDecimal = DynComVariant.decimal(28, true, 1, 2n).toDecimal()
  const parts: { scale: number; sign: boolean; hi32: number; lo64: bigint } = decimal
  const scode: number = DynComVariant.error(-1).toError()
  const missing: DynComVariant = DynComVariant.missing()
  void [vt, date, currency, parts, scode, missing]
  const sa = DynComSafeArray.i32([1])
  const dp = new DynComDispatchParams([v])
  using owned = DynComRawOwnedComPointer.addRef(obj)
  v.dispose()
  sa.dispose()
  dp.dispose()
  owned.dispose()

  const hr: number | undefined = err.hresult
  const code: string | undefined = err.code
  const stage: string | undefined = err.stage

  void [
    errInfo,
    aptType,
    aptDisposed,
    factory,
    sinkClosed,
    sinkErr,
    rawSinkErr,
    medium,
    audio,
    audioEx,
    rawStruct,
    rawUnion,
    invokeReleased,
    hr,
    code,
    stage,
    DynComBorrowedCopyPlan,
    DynComMethodHandle,
    DynComMethodSig,
    DynComType,
    DynComUnsafe,
    __registerComProjection,
    __comProjectionIid,
    __activateAudioInterfaceAsync,
  ]
}

function negativeUsage(
  winrtRoot: typeof WinRtRoot,
  comTier1: typeof ComTier1,
  comAbiTier2: typeof ComAbiTier2,
): void {
  // @ts-expect-error DynComApartment has no public runtime constructor.
  new DynComApartment()
  // @ts-expect-error DynComSink has no public runtime constructor.
  new DynComSink()
  // @ts-expect-error DynComDispatchInvokeResult has no public runtime constructor.
  new DynComDispatchInvokeResult()
  // @ts-expect-error clsctx must be a number, not a string.
  DynCom.coCreateInstance('00021401-0000-0000-c000-000000000046', WinGuid.parse('00000000-0000-0000-c000-000000000046'), 'CLSCTX_ALL')
  // @ts-expect-error A numeric IID is not a GUID.
  coGetObject('name', 1)
  // @ts-expect-error ROT reserved argument is not exposed.
  getRunningObjectTable(0)
  // @ts-expect-error initializeCom rejects string apartment mode.
  initializeCom('MTA')
  // @ts-expect-error enterComApartment rejects string apartment mode.
  enterComApartment('STA')
  // @ts-expect-error DATE is a raw Automation number, not a JS Date.
  DynComVariant.date(new Date())
  // @ts-expect-error CY requires an exact bigint.
  DynComVariant.currency(10000)
  // @ts-expect-error DECIMAL sign is boolean, not a native flag.
  DynComVariant.decimal(2, 128, 0, 1n)
  // @ts-expect-error DECIMAL lo64 requires an exact bigint.
  DynComVariant.decimal(2, false, 0, 1)
  // @ts-expect-error DECIMAL lo64 is not a lossy JS number.
  const low: number = DynComVariant.empty().toDecimal().lo64
  void low
  // @ts-expect-error SCODE is a signed 32-bit number.
  DynComVariant.error(1n)
  // @ts-expect-error missing has a fixed error code.
  DynComVariant.missing(1)
  // @ts-expect-error The native VARTYPE cannot be reassigned.
  DynComVariant.empty().vt = 10

  // @ts-expect-error WinRT root must not expose Classic COM symbols.
  void winrtRoot.DynCom
  // @ts-expect-error WinRT root must not expose getErrorInfo.
  void winrtRoot.getErrorInfo
  // @ts-expect-error WinRT root must not expose DynComSink.
  void winrtRoot.DynComSink
  // @ts-expect-error WinRT root must not expose DynComDispatchInvokeResult.
  void winrtRoot.DynComDispatchInvokeResult
  // @ts-expect-error Tier 1 /com must not expose Tier 2 DynCom ABI plumbing.
  void comTier1.DynCom
  // @ts-expect-error Tier 1 /com must not expose Tier 3 DynComUnsafe.
  void comTier1.DynComUnsafe
  // @ts-expect-error Tier 1 /com must not expose Tier 3 DynComRawMemory.
  void comTier1.DynComRawMemory
  // @ts-expect-error Tier 2 /com/abi must not expose Tier 3 DynComUnsafe.
  void comAbiTier2.DynComUnsafe
  // @ts-expect-error Tier 2 /com/abi must not expose Tier 3 DynComUnsafeInterface.
  void comAbiTier2.DynComUnsafeInterface
  // @ts-expect-error Tier 2 /com/abi must not expose Tier 3 DynComRawMemory.
  void comAbiTier2.DynComRawMemory
  // @ts-expect-error Tier 2 /com/abi must not expose Tier 3 DynComRawOwnedComPointer.
  void comAbiTier2.DynComRawOwnedComPointer
}

void [positiveUsage, negativeUsage]
