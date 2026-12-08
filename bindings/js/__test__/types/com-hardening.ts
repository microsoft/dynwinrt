// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import {
  DynComAllocation,
  DynComApartment,
  DynComAudioFormat,
  DynComClsCtx,
  DynComDispatchParams,
  DynComError,
  DynComExcepInfo,
  DynComOwnedHandle,
  DynComPropVariant,
  DynComSafeArray,
  DynComStatStg,
  DynComStgMedium,
  DynComVariant,
  WinGuid,
  coUninitialize,
  enterComApartment,
  initializeCom,
} from '../../dist/com.js'
import { DynCom, DynComInterface, DynComSink } from '../../dist/com-unsafe.js'
import {
  DynComRawMemory,
  DynComRawOwnedComPointer,
  DynComRawStructLayout,
  DynComRawUnionLayout,
} from '../../dist/com-unsafe-raw.js'

function positiveUsage(
  iface: DynComInterface,
  allocation: DynComAllocation,
  excepInfo: DynComExcepInfo,
  statStg: DynComStatStg,
  ownedHandle: DynComOwnedHandle,
  err: DynComError,
): void {
  initializeCom()
  initializeCom(0)
  coUninitialize()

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
  const audio = DynComAudioFormat.fromBuffer(u8)
  const audioEx = DynComAudioFormat.waveFormatEx(1, 2, 48000, 192000, 4, 16, u8)
  const prop = DynComPropVariant.blob(u8)
  const mem = DynComRawMemory.allocate(16, 8)
  mem.writeBytes(0, u8)
  const rawStruct = DynComRawStructLayout.fromDescriptor('{}').createValue(u8)
  const rawUnion = DynComRawUnionLayout.fromDescriptor('{}').createValue('f', u8)

  // Dispose methods on COM resources.
  allocation.dispose()
  excepInfo.dispose()
  statStg.dispose()
  ownedHandle.dispose()
  prop.dispose()
  mem.dispose()
  const v = DynComVariant.i32(1)
  const sa = DynComSafeArray.i32([1])
  const dp = new DynComDispatchParams([v])
  const owned = DynComRawOwnedComPointer.addRef(obj)
  v.dispose()
  sa.dispose()
  dp.dispose()
  owned.dispose()

  const hr: number | undefined = err.hresult
  const code: string | undefined = err.code
  const stage: string | undefined = err.stage

  void [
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
    hr,
    code,
    stage,
  ]
}

function negativeUsage(): void {
  // @ts-expect-error DynComApartment has no public runtime constructor.
  new DynComApartment()
  // @ts-expect-error DynComSink has no public runtime constructor.
  new DynComSink()
  // @ts-expect-error clsctx must be a number, not a string.
  DynCom.coCreateInstance('00021401-0000-0000-c000-000000000046', WinGuid.parse('00000000-0000-0000-c000-000000000046'), 'CLSCTX_ALL')
  // @ts-expect-error initializeCom rejects string apartment mode.
  initializeCom('MTA')
  // @ts-expect-error enterComApartment rejects string apartment mode.
  enterComApartment('STA')
}

void [positiveUsage, negativeUsage]
