// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import vm from 'node:vm'
import test, { type ExecutionContext } from 'ava'
import {
  DynWinRtArray,
  DynWinRtMethodSig,
  DynWinRtStruct,
  DynWinRtType,
  DynWinRtValue,
  PropertyType,
  WINRT_EPOCH_OFFSET_TICKS,
  WINRT_TICKS_PER_MILLISECOND,
  WINRT_TICKS_PER_SECOND,
  WinGuid,
  WinRtPropertyValue,
  dateToWinrtDateTime,
  isTypedPropertyValue,
  msToWinrtTimeSpan,
  objectValueView,
  roInitialize,
  toWinrtObject,
  toWinrtObjectWithOwnership,
  typedPropertyValue,
  unboxObject,
  winrtDateTimeToDate,
  winrtDateTimeToEpochMs,
  winrtTimeSpanToMs,
  type WinRtDateTime,
  type WinRtPoint,
  type WinRtRect,
  type WinRtSize,
  type WinRtTimeSpan,
} from '../dist/winrt.js'

test.before(() => roInitialize(1))

function own(t: ExecutionContext, value: InstanceType<typeof DynWinRtValue>) {
  t.teardown(() => value.release())
  return value
}

test('unsigned enums retain SDK IIDs and high-bit values across native storage', (t) => {
  const flags = DynWinRtType.enumType(
    'Windows.Gaming.Input.GamepadButtons',
    ['High', 'All'],
    [0x80000000, 0xffffffff],
    DynWinRtType.u32(),
  )
  const vector = DynWinRtType.parameterized(WinGuid.parse('913337e9-11a1-4345-a3a2-4e7f956e222d'), [flags])
  const reference = DynWinRtType.parameterized(WinGuid.parse('61c17706-2d65-11e0-9ae8-d48564015472'), [flags])
  t.is(vector.iid().toString().toLowerCase(), '2da67b4c-03d3-57c7-8257-6c30837177ac')
  t.is(reference.iid().toString().toLowerCase(), '9b7e3bfb-85a9-5b98-81b3-1af4a060a6f5')
  t.is(DynWinRtType.getEnumValue('Windows.Gaming.Input.GamepadButtons', 'All'), 0xffffffff)
  const getter = DynWinRtType.registerInterface('EnumContracts.IReferenceFlags', reference.iid())
    .addMethod('get_Value', new DynWinRtMethodSig().addOut(flags))
    .method(6)

  const values = [0, 0x80000000, 0xffffffff].map((value) => own(t, DynWinRtValue.enumValue(flags, value)))
  for (const [index, expected] of [0, 0x80000000, 0xffffffff].entries()) {
    t.is(values[index].toNumber(), expected)
    t.is(values[index].getEnumInt(), expected)
    const boxed = own(t, DynWinRtValue.boxReference(values[index], flags))
    const view = own(t, boxed.cast(reference.iid()))
    t.is(own(t, getter.invoke(view, [])).toNumber(), expected)
    t.throws(() => getter.getI32(view))
  }
  t.is(values[2].getEnumName(), 'All')
  const array = DynWinRtArray.fromObjectValues(values, flags)
  t.deepEqual(array.toU32Vec(), [0, 0x80000000, 0xffffffff])
  t.throws(() => array.toI32Vec())
  const record = DynWinRtStruct.create(DynWinRtType.structType('EnumContracts.FlagRecord', [flags]))
  record.setU32(0, 0xffffffff)
  t.is(record.getU32(0), 0xffffffff)
  t.throws(() => record.getI32(0))

  for (const value of [-1, 2 ** 32, 1.5, NaN, Infinity]) {
    t.throws(() => DynWinRtValue.enumValue(flags, value))
  }
  t.throws(() => DynWinRtValue.enumValue(DynWinRtType.u32(), 1))
  t.throws(() => DynWinRtType.enumType('Windows.Gaming.Input.GamepadButtons'), { message: /backing type/ })
  t.throws(() => DynWinRtType.enumType('EnumContracts.Bad', [], [], DynWinRtType.u64()))
  t.throws(() => DynWinRtType.enumType('EnumContracts.Range', ['Bad'], [-1], DynWinRtType.u32()))
  t.throws(() => DynWinRtType.enumType('EnumContracts.Length', ['Missing'], []))

  const signed = DynWinRtType.enumType('EnumContracts.Signed', ['Negative'], [-1])
  const negative = own(t, DynWinRtValue.enumValue(signed, -1))
  t.is(negative.toNumber(), -1)
  t.is(negative.getEnumInt(), -1)
  t.is(DynWinRtType.getEnumValue('EnumContracts.Signed', 'Negative'), -1)
  t.throws(() => DynWinRtValue.enumValue(signed, 0x80000000))

  for (const invalid of [-1, 2 ** 32, 1.5, Number.NaN, Number.POSITIVE_INFINITY]) {
    t.throws(() => DynWinRtValue.u32(invalid))
    t.throws(() => DynWinRtArray.fromU32Values([0, invalid]))
  }
})

function registerMethodAt(
  name: string,
  iid: InstanceType<typeof WinGuid>,
  slot: number,
  methodName: string,
  signature: InstanceType<typeof DynWinRtMethodSig>,
) {
  let type = DynWinRtType.registerInterface(name, iid)
  // Only the exercised method is callable; preceding slots are never dispatched.
  for (let index = 6; index < slot; index++) {
    type = type.addMethod(`Unused${index}`, new DynWinRtMethodSig())
  }
  return type.addMethod(methodName, signature).method(slot)
}

const IPROPERTY_VALUE_IID = WinGuid.parse('4bd682dd-7554-40e9-9a9b-82654ede7e62')
let registeredPropertyValueInterface: ReturnType<typeof DynWinRtType.registerInterface> | undefined
function getPropertyValueInterface() {
  if (!registeredPropertyValueInterface) {
    let iface = DynWinRtType.registerInterface('IPropertyValueMarshallingTest', IPROPERTY_VALUE_IID).addMethod(
      'get_Type',
      new DynWinRtMethodSig().addOut(DynWinRtType.i32()),
    )
    for (let index = 7; index < 29; index++) {
      iface = iface.addMethod(`Unused${index}`, new DynWinRtMethodSig())
    }
    registeredPropertyValueInterface = iface.addMethod(
      'GetInt32Array',
      new DynWinRtMethodSig().addOut(DynWinRtType.arrayType(DynWinRtType.i32())),
    )
  }
  return registeredPropertyValueInterface
}

test('round-trip WinRT arrays through PropertyValue', (t) => {
  const staticsIid = WinGuid.parse('629bdbc8-d932-4ff4-96b9-8d96c5c1e858')
  const propertyIid = IPROPERTY_VALUE_IID
  const arrayType = DynWinRtType.arrayType(DynWinRtType.i32())
  const createArray = registerMethodAt(
    'IPropertyValueStaticsArrayTest',
    staticsIid,
    29,
    'CreateInt32Array',
    new DynWinRtMethodSig().addIn(arrayType).addOut(DynWinRtType.object()),
  )
  const getArray = getPropertyValueInterface().method(29)
  const activationFactory = own(t, DynWinRtValue.activationFactory('Windows.Foundation.PropertyValue'))
  const factory = own(t, activationFactory.cast(staticsIid))

  for (const expected of [[], [10, 20, 30], [100, 200, 300, 400, 500], [-2147483648, -1, 0, 2147483647]]) {
    const input = own(t, DynWinRtArray.fromI32Values(expected).toValue())
    const boxed = own(t, createArray.invoke(factory, [input]))
    const property = own(t, boxed.cast(propertyIid))
    const returned = own(t, getArray.invoke(property, []))
    const array = returned.asArray()

    t.is(array.len(), expected.length)
    t.deepEqual(array.toI32Vec(), expected)
    t.deepEqual(
      array.toValues().map((value) => value.toNumber()),
      expected,
    )
    expected.forEach((value, index) => t.is(array.get(index).toNumber(), value))
  }
})

test('round-trip WinRT structs through Geopoint', (t) => {
  const positionType = DynWinRtType.structType('Windows.Devices.Geolocation.BasicGeoposition', [
    DynWinRtType.f64(),
    DynWinRtType.f64(),
    DynWinRtType.f64(),
  ])
  const factoryIid = WinGuid.parse('db6b8d33-76bd-4e30-8af7-a844dc37b7a0')
  const geopointIid = WinGuid.parse('6bfa00eb-e56e-49bb-9caf-cbaa78a8bcef')
  const factoryType = DynWinRtType.registerInterface('IGeopointFactoryMarshallingTest', factoryIid).addMethod(
    'Create',
    new DynWinRtMethodSig().addIn(positionType).addOut(DynWinRtType.interface(geopointIid)),
  )
  const geopointType = DynWinRtType.registerInterface('IGeopointMarshallingTest', geopointIid).addMethod(
    'get_Position',
    new DynWinRtMethodSig().addOut(positionType),
  )
  const activationFactory = own(t, DynWinRtValue.activationFactory('Windows.Devices.Geolocation.Geopoint'))
  const factory = own(t, activationFactory.cast(factoryIid))

  for (const expected of [
    [47.643, -122.131, 100],
    [-33.86, 151.21, -25],
    [0, 0, 0],
  ]) {
    const input = DynWinRtStruct.create(positionType)
    expected.forEach((value, index) => input.setF64(index, value))
    const inputValue = own(t, input.toValue())
    const point = own(t, factoryType.method(6).invoke(factory, [inputValue]))

    // BasicGeoposition is passed by value, not retained as caller-owned storage.
    expected.forEach((_, index) => input.setF64(index, 0))
    const position = own(t, geopointType.method(6).invoke(point, [])).asStruct()
    t.deepEqual([position.getF64(0), position.getF64(1), position.getF64(2)], expected)
  }
})

test('contiguous scalar and Uint8Array arrays round-trip through DataWriter', (t) => {
  t.deepEqual(DynWinRtArray.fromI8Values([-128, 0, 127]).toI8Vec(), [-128, 0, 127])
  t.deepEqual(DynWinRtArray.fromU8Values([0, 1, 255]).toU8Vec(), [0, 1, 255])
  t.deepEqual(DynWinRtArray.fromI16Values([-32768, 0, 32767]).toI16Vec(), [-32768, 0, 32767])
  t.deepEqual(DynWinRtArray.fromU16Values([0, 1000, 65535]).toU16Vec(), [0, 1000, 65535])
  t.deepEqual(DynWinRtArray.fromI32Values([-2147483648, 42, 2147483647]).toI32Vec(), [-2147483648, 42, 2147483647])
  t.deepEqual(DynWinRtArray.fromU32Values([0, 42, 0xffffffff]).toU32Vec(), [0, 42, 0xffffffff])
  t.deepEqual(DynWinRtArray.fromF32Values([-1.5, 0, 2.25]).toF32Vec(), [-1.5, 0, 2.25])
  t.deepEqual(DynWinRtArray.fromF64Values([-1.5, 0, 3.125]).toF64Vec(), [-1.5, 0, 3.125])
  t.deepEqual(DynWinRtArray.fromI64Values([-(1n << 60n), 0n, 1n << 60n]).toI64Vec(), [-(1n << 60n), 0n, 1n << 60n])
  t.deepEqual(DynWinRtArray.fromU64Values([0n, (1n << 63n) + 7n]).toU64Vec(), [0n, (1n << 63n) + 7n])
  t.deepEqual(DynWinRtArray.fromHresultValues([-2147467262, 0]).toI32Vec(), [-2147467262, 0])

  const payload = new Uint8Array(64 * 1024)
  for (let i = 0; i < payload.length; i++) {
    payload[i] = i & 0xff
  }
  const arr = DynWinRtArray.fromUint8Array(payload)
  t.deepEqual(arr.toBuffer(), Buffer.from(payload))

  const writerIid = WinGuid.parse('64b89265-d341-4922-b38a-dd4af8808c4e')
  let writerInterface = DynWinRtType.registerInterface('IDataWriterContiguousTest', writerIid)
  for (let slot = 6; slot < 12; slot++) {
    writerInterface = writerInterface.addMethod(`Unused${slot}`, new DynWinRtMethodSig())
  }
  writerInterface = writerInterface.addMethod(
    'WriteBytes',
    new DynWinRtMethodSig().addIn(DynWinRtType.arrayType(DynWinRtType.u8())),
  )
  for (let slot = 13; slot < 31; slot++) {
    writerInterface = writerInterface.addMethod(`Unused${slot}`, new DynWinRtMethodSig())
  }
  writerInterface = writerInterface.addMethod(
    'DetachBuffer',
    new DynWinRtMethodSig().addOut(DynWinRtType.object()),
  )
  const writeBytes = writerInterface.method(12)
  const detachBuffer = writerInterface.method(31)
  const activationFactoryIid = WinGuid.parse('00000035-0000-0000-c000-000000000046')
  const activateInstance = registerMethodAt(
    'IActivationFactoryDataWriterTest',
    activationFactoryIid,
    6,
    'ActivateInstance',
    new DynWinRtMethodSig().addOut(DynWinRtType.object()),
  )
  const factory = own(t, DynWinRtValue.activationFactory('Windows.Storage.Streams.DataWriter'))
  const writer = own(t, activateInstance.invoke(factory, []))
  const writerView = own(t, writer.cast(writerIid))
  const arg = own(t, arr.toValue())
  writeBytes.invoke(writerView, [arg])
  const detached = own(t, detachBuffer.invoke(writerView, []))
  t.deepEqual(detached.toBuffer(), Buffer.from(payload))
})

test('DateTime and TimeSpan conversion helpers preserve epoch, ticks, and bounds', (t) => {
  t.is(WINRT_TICKS_PER_MILLISECOND, 10_000n)
  t.is(WINRT_TICKS_PER_SECOND, 10_000_000n)
  t.is(WINRT_EPOCH_OFFSET_TICKS, 116_444_736_000_000_000n)

  const unixEpoch = dateToWinrtDateTime(new Date(0))
  t.deepEqual(unixEpoch, { universalTime: WINRT_EPOCH_OFFSET_TICKS })
  t.is(winrtDateTimeToEpochMs(unixEpoch), 0)
  t.is(winrtDateTimeToDate(unixEpoch).getTime(), 0)
  t.is(winrtDateTimeToDate(WINRT_EPOCH_OFFSET_TICKS).getTime(), 0)

  const sampleDate = new Date('2026-05-15T12:34:56.789Z')
  const dt: WinRtDateTime = dateToWinrtDateTime(sampleDate)
  t.is(winrtDateTimeToDate(dt).toISOString(), sampleDate.toISOString())
  t.is(winrtDateTimeToEpochMs(dt), sampleDate.getTime())
  t.deepEqual(dateToWinrtDateTime(sampleDate.getTime()), dt)

  // Sub-millisecond 100ns ticks truncate toward zero when converted to ms/Date.
  t.is(winrtDateTimeToEpochMs({ universalTime: dt.universalTime + 9_999n }), sampleDate.getTime())

  const span: WinRtTimeSpan = msToWinrtTimeSpan(1234.5)
  t.deepEqual(span, { duration: 12_345_000n })
  t.is(winrtTimeSpanToMs(span), 1234.5)
  t.is(winrtTimeSpanToMs(-12_345_000n), -1234.5)
  t.deepEqual(msToWinrtTimeSpan(-0.1), { duration: -1_000n })

  t.throws(() => dateToWinrtDateTime(new Date(Number.NaN)), { instanceOf: RangeError })
  t.throws(() => dateToWinrtDateTime(Number.POSITIVE_INFINITY), { instanceOf: RangeError })
  t.throws(() => msToWinrtTimeSpan(Number.NaN), { instanceOf: RangeError })
  t.throws(() => winrtDateTimeToDate((1n << 63n)), { instanceOf: RangeError })
  t.throws(() => winrtTimeSpanToMs(-(1n << 63n) - 1n), { instanceOf: RangeError })
})

test('all 10 scalar TypedArray constructors and single-memcpy exports round-trip cleanly', (t) => {
  const i8 = new Int8Array([-128, -1, 0, 127])
  t.deepEqual(DynWinRtArray.fromInt8Array(i8).toInt8Array(), i8)
  t.deepEqual(DynWinRtArray.fromInt8Array(new Int8Array(0)).toInt8Array(), new Int8Array(0))

  const u8Full = new Uint8Array([99, 0, 1, 127, 255, 88])
  const u8Sub = u8Full.subarray(1, 5)
  t.deepEqual(DynWinRtArray.fromUint8Array(u8Sub).toUint8Array(), u8Sub)
  t.deepEqual(DynWinRtArray.fromUint8Array(u8Sub).toBuffer(), Buffer.from(u8Sub))

  const i16 = new Int16Array([-32768, -5, 0, 32767])
  t.deepEqual(DynWinRtArray.fromInt16Array(i16).toInt16Array(), i16)

  const u16 = new Uint16Array([0, 1, 0xd800, 65535])
  t.deepEqual(DynWinRtArray.fromUint16Array(u16).toUint16Array(), u16)

  const i32 = new Int32Array([-2147483648, -42, 0, 2147483647])
  t.deepEqual(DynWinRtArray.fromInt32Array(i32).toInt32Array(), i32)

  const u32 = new Uint32Array([0, 42, 0x80000000, 0xffffffff])
  t.deepEqual(DynWinRtArray.fromUint32Array(u32).toUint32Array(), u32)

  const f32 = new Float32Array([-1.5, -0, 0.25, Number.POSITIVE_INFINITY, Number.NaN])
  const f32Out = DynWinRtArray.fromFloat32Array(f32).toFloat32Array()
  t.is(f32Out.length, f32.length)
  t.is(f32Out[0], -1.5)
  t.true(Object.is(f32Out[1], -0))
  t.is(f32Out[2], 0.25)
  t.is(f32Out[3], Number.POSITIVE_INFINITY)
  t.true(Number.isNaN(f32Out[4]))

  const f64 = new Float64Array([-Number.MAX_VALUE, -0, Math.PI, Number.NEGATIVE_INFINITY, Number.NaN])
  const f64Out = DynWinRtArray.fromFloat64Array(f64).toFloat64Array()
  t.is(f64Out[0], -Number.MAX_VALUE)
  t.true(Object.is(f64Out[1], -0))
  t.is(f64Out[2], Math.PI)
  t.is(f64Out[3], Number.NEGATIVE_INFINITY)
  t.true(Number.isNaN(f64Out[4]))

  const i64 = new BigInt64Array([-(1n << 63n), -1n, 0n, (1n << 63n) - 1n])
  t.deepEqual(DynWinRtArray.fromBigInt64Array(i64).toBigInt64Array(), i64)

  const u64 = new BigUint64Array([0n, 1n, (1n << 63n) + 7n, (1n << 64n) - 1n])
  t.deepEqual(DynWinRtArray.fromBigUint64Array(u64).toBigUint64Array(), u64)

  // Reject wrong TypedArray kinds, detached ArrayBuffers, SharedArrayBuffers, and mismatched exports.
  t.throws(() => DynWinRtArray.fromInt32Array(u32 as unknown as Int32Array), { message: /expected a Int32Array/ })
  t.throws(() => DynWinRtArray.fromInt32Array(i32).toFloat32Array(), { message: /cannot read an array/ })

  const transferable = new Int32Array([1, 2, 3])
  transferable.buffer.transfer()
  t.throws(() => DynWinRtArray.fromInt32Array(transferable), { message: /detached/ })

  const shared = new Int32Array(new SharedArrayBuffer(16))
  t.throws(() => DynWinRtArray.fromInt32Array(shared), { message: /SharedArrayBuffer/ })
})

test('IBuffer withByteView provides zero-copy read/write, detaches on exit, and handles transfer/exceptions safely', (t) => {
  const buf = own(t, DynWinRtValue.fromBuffer(Buffer.from([1, 2, 3, 4])))
  let leaked: Uint8Array | undefined
  const sum = buf.withByteView((view) => {
    leaked = view
    t.true(view instanceof Uint8Array)
    t.deepEqual([...view], [1, 2, 3, 4])
    view[1] = 42
    return view[0] + view[1] + view[2] + view[3]
  })
  t.is(sum, 50)
  // In-place write is visible on the WinRT IBuffer without copying back.
  t.deepEqual(buf.toBuffer(), Buffer.from([1, 42, 3, 4]))
  // View is detached immediately after callback exit.
  t.truthy(leaked)
  t.true((leaked!.buffer as ArrayBuffer).detached)
  t.is(leaked!.byteLength, 0)

  // Callback exceptions preserve the original Error and still detach the view.
  let leakedOnThrow: Uint8Array | undefined
  const sentinel = new RangeError('byte view boom')
  const thrown = t.throws(() =>
    buf.withByteView((view) => {
      leakedOnThrow = view
      throw sentinel
    }),
  )
  t.is(thrown, sentinel)
  t.true((leakedOnThrow!.buffer as ArrayBuffer).detached)

  // Nested views and releasing the caller's handle inside the callback are safe.
  const transient = DynWinRtValue.fromBuffer(Buffer.from([10, 20]))
  const nestedRead = transient.withByteView((outer) => {
    const innerVal = transient.withByteView((inner) => {
      inner[0] = 99
      return outer[0]
    })
    transient.release()
    return [innerVal, outer[0], outer[1]]
  })
  t.deepEqual(nestedRead, [99, 99, 20])

  // Empty IBuffer works and detaches on exit.
  const empty = own(t, DynWinRtValue.fromBuffer(Buffer.alloc(0)))
  let emptyLeaked: Uint8Array | undefined
  t.is(
    empty.withByteView((view) => {
      emptyLeaked = view
      return view.byteLength
    }),
    0,
  )
  t.true((emptyLeaked!.buffer as ArrayBuffer).detached)

  // ES2024 ArrayBuffer.prototype.transfer() inside callback must fail closed
  // (scoped views cannot outlive withByteView) and must never UAF on any stashed buffer.
  const transferBuf = own(t, DynWinRtValue.fromBuffer(Buffer.from([5, 6, 7, 8])))
  let transferred: ArrayBuffer | undefined
  t.throws(
    () =>
      transferBuf.withByteView((view) => {
        transferred = (view.buffer as ArrayBuffer).transfer()
      }),
    { message: /detached or transferred/ },
  )
  t.truthy(transferred)
  t.deepEqual([...new Uint8Array(transferred!)], [5, 6, 7, 8])

  // Empty buffer transfer inside callback also fails closed.
  t.throws(
    () =>
      empty.withByteView((view) => {
        ;(view.buffer as ArrayBuffer).transfer()
      }),
    { message: /detached or transferred/ },
  )

  // Compile-time checks: synchronous return types infer cleanly; Promise-returning callbacks are rejected.
  const voidCheck: void = buf.withByteView((view) => {
    void view.byteLength
  })
  const copyCheck: Uint8Array = buf.withByteView((view) => new Uint8Array(view))
  const objCheck: { a: number } = buf.withByteView((view) => ({ a: view.byteLength }))
  void [voidCheck, copyCheck, objCheck]
  // Reject async, generator, non-function, returned Promise/thenable, and non-IBuffer inputs.
  // @ts-expect-error async callback is rejected at compile time
  t.throws(() => buf.withByteView(async () => 1), {
    message: /synchronous function/,
  })
  t.throws(() => buf.withByteView((function* () {}) as unknown as (v: Uint8Array) => void), {
    message: /synchronous function/,
  })
  t.throws(() => buf.withByteView(42 as unknown as (v: Uint8Array) => void), {
    message: /synchronous function/,
  })
  // @ts-expect-error Promise-returning callback is rejected at compile time
  t.throws(() => buf.withByteView(() => Promise.resolve(1)), {
    message: /Promise\/thenable/,
  })
  // @ts-expect-error Promise-returning callback is rejected at compile time
  t.throws(() => buf.withByteView(() => Promise.reject(new Error('rejected in withByteView'))), {
    message: /Promise\/thenable/,
  })
  // oxlint-disable-next-line unicorn/no-thenable
  const customThenable = { then() {} }
  t.throws(() => buf.withByteView(() => customThenable), {
    message: /Promise\/thenable/,
  })
  const nonBuf = own(t, DynWinRtValue.u8Value(1))
  t.throws(() => nonBuf.withByteView(() => {}))
})

test('IMemoryBuffer and IMemoryBufferReference withByteView share storage and enforce close guards', (t) => {
  const factoryIid = WinGuid.parse('fbc4dd2b-245b-11e4-af98-689423260cf8')
  const memoryBufferIid = WinGuid.parse('fbc4dd2a-245b-11e4-af98-689423260cf8')
  const closableIid = WinGuid.parse('30d5a829-7fa4-4026-83bb-d75bae4ea99e')

  const createMemoryBuffer = DynWinRtType.registerInterface('IMemoryBufferFactoryByteViewTest', factoryIid)
    .addMethod('Create', new DynWinRtMethodSig().addIn(DynWinRtType.u32()).addOut(DynWinRtType.object()))
    .method(6)
  const createReference = DynWinRtType.registerInterface('IMemoryBufferByteViewTest', memoryBufferIid)
    .addMethod('CreateReference', new DynWinRtMethodSig().addOut(DynWinRtType.object()))
    .method(6)
  const closableClose = DynWinRtType.registerInterface('IClosableByteViewTest', closableIid)
    .addMethod('Close', new DynWinRtMethodSig())
    .method(6)

  const activationFactory = own(t, DynWinRtValue.activationFactory('Windows.Foundation.MemoryBuffer'))
  const factory = own(t, activationFactory.cast(factoryIid))
  const mb = own(t, createMemoryBuffer.invoke(factory, [own(t, DynWinRtValue.u32(16))]))
  const mbView = own(t, mb.cast(memoryBufferIid))
  const mbClosable = own(t, mb.cast(closableIid))
  const ref = own(t, createReference.invoke(mbView, []))
  const refClosable = own(t, ref.cast(closableIid))

  // Zero-copy write via IMemoryBuffer is immediately visible via IMemoryBufferReference.
  let leakedMb: Uint8Array | undefined
  const total = mb.withByteView((view) => {
    leakedMb = view
    t.is(view.byteLength, 16)
    view[0] = 0xde
    view[15] = 0xad
    // IClosable::Close() on the MemoryBuffer must fail closed while leased.
    t.throws(() => closableClose.invoke(mbClosable, []), { message: /active|in use|memory buffer/i })
    return view[0] + view[15]
  })
  t.is(total, 0xde + 0xad)
  t.true((leakedMb!.buffer as ArrayBuffer).detached)

  // IMemoryBufferReference.withByteView() sees the written bytes and blocks Close() on BOTH ref and parent mb!
  let leakedRef: Uint8Array | undefined
  const observed = ref.withByteView((view) => {
    leakedRef = view
    t.is(view.byteLength, 16)
    t.is(view[0], 0xde)
    t.is(view[15], 0xad)
    view[1] = 0x42
    t.throws(() => closableClose.invoke(refClosable, []), { message: /active|in use|memory buffer/i })
    t.throws(() => closableClose.invoke(mbClosable, []), { message: /active|in use|memory buffer/i })
    return view[1]
  })
  t.is(observed, 0x42)
  t.true((leakedRef!.buffer as ArrayBuffer).detached)

  // Verify the write via ref persisted back to mb.
  t.is(mb.withByteView((view) => view[1]), 0x42)

  // Fast-path getObj() on IMemoryBuffer::CreateReference must also attach the parent
  // close guard so ref.withByteView() blocks parent mb.close().
  const refViaGetObj = own(t, createReference.getObj(mbView))
  const refViaGetObjClosable = own(t, refViaGetObj.cast(closableIid))
  const observedViaGetObj = refViaGetObj.withByteView((view) => {
    t.is(view[0], 0xde)
    t.is(view[1], 0x42)
    t.throws(() => closableClose.invoke(refViaGetObjClosable, []), {
      message: /active|in use|memory buffer/i,
    })
    t.throws(() => closableClose.invoke(mbClosable, []), {
      message: /active|in use|memory buffer/i,
    })
    return view[1]
  })
  t.is(observedViaGetObj, 0x42)
  closableClose.invoke(refViaGetObjClosable, [])

  // Callback exceptions preserve the original Error, detach, and release the close guard.
  const sentinel = new TypeError('memory buffer view boom')
  let leakedOnThrow: Uint8Array | undefined
  const thrown = t.throws(() =>
    ref.withByteView((view) => {
      leakedOnThrow = view
      throw sentinel
    }),
  )
  t.is(thrown, sentinel)
  t.true((leakedOnThrow!.buffer as ArrayBuffer).detached)

  // After exit, closing both ref and mb succeeds!
  closableClose.invoke(refClosable, [])
  closableClose.invoke(mbClosable, [])

  // Zero-length MemoryBuffer works, detaches on exit, and blocks Close() during callback.
  const zeroMb = own(t, createMemoryBuffer.invoke(factory, [own(t, DynWinRtValue.u32(0))]))
  const zeroClosable = own(t, zeroMb.cast(closableIid))
  let zeroLeaked: Uint8Array | undefined
  t.is(
    zeroMb.withByteView((view) => {
      zeroLeaked = view
      t.throws(() => closableClose.invoke(zeroClosable, []), { message: /active|in use|memory buffer/i })
      return view.byteLength
    }),
    0,
  )
  t.true((zeroLeaked!.buffer as ArrayBuffer).detached)
  closableClose.invoke(zeroClosable, [])

  // Re-entrant release() inside callback is safe (lease holds its own COM refs).
  const transient = createMemoryBuffer.invoke(factory, [own(t, DynWinRtValue.u32(4))])
  const afterRelease = transient.withByteView((view) => {
    view[0] = 7
    transient.release()
    return view[0]
  })
  t.is(afterRelease, 7)

  // ArrayBuffer.prototype.transfer() fails closed without UAF.
  const transferMb = own(t, createMemoryBuffer.invoke(factory, [own(t, DynWinRtValue.u32(4))]))
  transferMb.withByteView((view) => {
    view.set([11, 22, 33, 44])
  })
  let transferred: ArrayBuffer | undefined
  t.throws(
    () =>
      transferMb.withByteView((view) => {
        transferred = (view.buffer as ArrayBuffer).transfer()
      }),
    { message: /detached or transferred/ },
  )
  t.truthy(transferred)
  t.deepEqual([...new Uint8Array(transferred!)], [11, 22, 33, 44])

  // Async / Promise callbacks are rejected.
  // @ts-expect-error async callback rejected at compile time
  t.throws(() => transferMb.withByteView(async () => 1), { message: /synchronous function/ })
  // @ts-expect-error Promise-returning callback rejected at compile time
  t.throws(() => transferMb.withByteView(() => Promise.resolve(1)), { message: /Promise\/thenable/ })
})

test('DynWinRtValue.fromBuffer handles subarrays, Node Buffers, cross-realm Uint8Array, and rejects invalid views', (t) => {
  // Subarray byteOffset + byteLength accuracy on Uint8Array
  const backing = new Uint8Array([0, 1, 2, 3, 4, 5, 6, 7])
  const sub = backing.subarray(2, 6)
  t.deepEqual(own(t, DynWinRtValue.fromBuffer(sub)).toBuffer(), Buffer.from([2, 3, 4, 5]))

  // Pooled Node Buffer and Buffer.subarray
  const nodeBuf = Buffer.from([10, 20, 30, 40, 50]).subarray(1, 4)
  t.deepEqual(own(t, DynWinRtValue.fromBuffer(nodeBuf)).toBuffer(), Buffer.from([20, 30, 40]))

  // Cross-realm Uint8Array & cross-realm subarray via node:vm
  const crossRealm = vm.runInNewContext('new Uint8Array([0xca, 0xfe, 0xba, 0xbe])') as Uint8Array
  t.deepEqual(own(t, DynWinRtValue.fromBuffer(crossRealm)).toBuffer(), Buffer.from([0xca, 0xfe, 0xba, 0xbe]))
  const crossRealmSub = vm.runInNewContext(
    'new Uint8Array(new Uint8Array([9, 8, 7, 6, 5]).buffer, 1, 3)',
  ) as Uint8Array
  t.deepEqual(own(t, DynWinRtValue.fromBuffer(crossRealmSub)).toBuffer(), Buffer.from([8, 7, 6]))

  // Empty subarray
  t.deepEqual(own(t, DynWinRtValue.fromBuffer(backing.subarray(3, 3))).toBuffer(), Buffer.alloc(0))

  // Reject SharedArrayBuffer, detached ArrayBuffer, non-Uint8Array views, and plain arrays
  const shared = new Uint8Array(new SharedArrayBuffer(4))
  t.throws(() => DynWinRtValue.fromBuffer(shared), { message: /SharedArrayBuffer/ })

  const ab = new ArrayBuffer(4)
  const detachedView = new Uint8Array(ab)
  ab.transfer()
  t.throws(() => DynWinRtValue.fromBuffer(detachedView), { message: /detached/ })

  t.throws(() => DynWinRtValue.fromBuffer(new Uint8ClampedArray([1, 2]) as unknown as Uint8Array), {
    message: /Uint8Array/,
  })
  t.throws(() => DynWinRtValue.fromBuffer(new Int8Array([1, 2]) as unknown as Uint8Array), {
    message: /Uint8Array/,
  })
  t.throws(() => DynWinRtValue.fromBuffer(new DataView(new ArrayBuffer(4)) as unknown as Uint8Array), {
    message: /Uint8Array/,
  })
  t.throws(() => DynWinRtValue.fromBuffer([1, 2, 3] as unknown as Uint8Array), {
    message: /Uint8Array/,
  })
})

test('toWinrtObject and unboxObject round-trip all 37 PropertyTypes with strict non-guessing rules', (t) => {
  const pvIid = IPROPERTY_VALUE_IID
  const pvTypeMethod = getPropertyValueInterface().method(6)
  const getPropertyType = (val: InstanceType<typeof DynWinRtValue>): number => {
    const view = val.cast(pvIid)
    try {
      return pvTypeMethod.invoke(view, []).toNumber()
    } finally {
      view.release()
    }
  }

  const guid = '9e365e57-48b2-4160-956f-c7385120bbfc'
  const dt: WinRtDateTime = { universalTime: 133_000_000_000_000_001n }
  const ts: WinRtTimeSpan = { duration: -12_345_678n }
  const pt: WinRtPoint = { x: 1.5, y: -2.25 }
  const sz: WinRtSize = { width: 3, height: 4.5 }
  const rc: WinRtRect = { x: 1, y: 2, width: 3, height: 4 }
  const uriFactory = own(t, DynWinRtValue.activationFactory('Windows.Foundation.Uri'))

  const cases: Array<[PropertyType, unknown, unknown]> = [
    [PropertyType.UInt8, 255, 255],
    [PropertyType.Int16, -32768, -32768],
    [PropertyType.UInt16, 65535, 65535],
    [PropertyType.Int32, -42, -42],
    [PropertyType.UInt32, 0xffffffff, 0xffffffff],
    [PropertyType.Int64, -(1n << 63n), -(1n << 63n)],
    [PropertyType.UInt64, (1n << 64n) - 1n, (1n << 64n) - 1n],
    [PropertyType.Single, 0.5, 0.5],
    [PropertyType.Double, -0.125, -0.125],
    [PropertyType.Char16, '\ud800', '\ud800'],
    [PropertyType.Boolean, true, true],
    [PropertyType.String, 'BLE Device', 'BLE Device'],
    [PropertyType.Guid, guid, guid],
    [PropertyType.DateTime, dt, dt],
    [PropertyType.TimeSpan, ts, ts],
    [PropertyType.Point, pt, pt],
    [PropertyType.Size, sz, sz],
    [PropertyType.Rect, rc, rc],
    [PropertyType.UInt8Array, new Uint8Array([0, 1, 255]), Buffer.from([0, 1, 255])],
    [PropertyType.Int16Array, [-32768, 0, 32767], [-32768, 0, 32767]],
    [PropertyType.UInt16Array, [0, 65535], [0, 65535]],
    [PropertyType.Int32Array, [-1, 0, 42], [-1, 0, 42]],
    [PropertyType.UInt32Array, [0, 0xffffffff], [0, 0xffffffff]],
    [PropertyType.Int64Array, [-(1n << 63n), 7n], [-(1n << 63n), 7n]],
    [PropertyType.UInt64Array, [0n, (1n << 64n) - 1n], [0n, (1n << 64n) - 1n]],
    [PropertyType.SingleArray, [0.5, -1.25], [0.5, -1.25]],
    [PropertyType.DoubleArray, [0.1, Number.MAX_VALUE], [0.1, Number.MAX_VALUE]],
    [PropertyType.Char16Array, ['\ud800', 'a'], ['\ud800', 'a']],
    [PropertyType.BooleanArray, [true, false], [true, false]],
    [PropertyType.StringArray, ['one', ''], ['one', '']],
    [PropertyType.DateTimeArray, [dt, { universalTime: 0n }], [dt, { universalTime: 0n }]],
    [PropertyType.TimeSpanArray, [ts], [ts]],
    [PropertyType.GuidArray, [guid, '00000000-0000-0000-0000-000000000000'], [guid, '00000000-0000-0000-0000-000000000000']],
    [PropertyType.PointArray, [pt], [pt]],
    [PropertyType.SizeArray, [sz], [sz]],
    [PropertyType.RectArray, [rc], [rc]],
  ]

  for (const [propertyType, input, expectedPlain] of cases) {
    const boxed = own(t, toWinrtObject(input, propertyType))
    t.is(getPropertyType(boxed), propertyType, `PropertyType ${propertyType}`)
    t.deepEqual(unboxObject(boxed), expectedPlain, `plain unbox ${propertyType}`)

    const preserved = unboxObject(boxed, { preserveType: true })
    const reboxed = own(t, toWinrtObject(preserved as Parameters<typeof toWinrtObject>[0]))
    t.is(getPropertyType(reboxed), propertyType, `preserveType round-trip ${propertyType}`)
    t.deepEqual(unboxObject(reboxed), expectedPlain, `reboxed value ${propertyType}`)
  }

  // InspectableArray (37th PropertyType) — nested boxes, null, and non-box COM object.
  const nestedInspectables = own(
    t,
    toWinrtObject(
      [uriFactory, null, typedPropertyValue(PropertyType.UInt32, 7), 'nested'],
      PropertyType.InspectableArray,
    ),
  )
  t.is(getPropertyType(nestedInspectables), PropertyType.InspectableArray)
  const unboxedNested = unboxObject(nestedInspectables) as unknown[]
  t.is(unboxedNested.length, 4)
  t.true(unboxedNested[0] instanceof DynWinRtValue)
  t.is((unboxedNested[0] as InstanceType<typeof DynWinRtValue>).identityRaw(), uriFactory.identityRaw())
  ;(unboxedNested[0] as InstanceType<typeof DynWinRtValue>).release()
  t.is(unboxedNested[1], null)
  t.is(unboxedNested[2], 7)
  t.is(unboxedNested[3], 'nested')

  const preservedNested = unboxObject(nestedInspectables, { preserveType: true })
  t.true(isTypedPropertyValue(preservedNested))
  t.true(preservedNested instanceof WinRtPropertyValue)
  const reboxedNested = own(t, toWinrtObject(preservedNested as WinRtPropertyValue))
  t.is(getPropertyType(reboxedNested), PropertyType.InspectableArray)
  // Release COM object inside preservedNested.value[0]
  ;((preservedNested as WinRtPropertyValue<unknown[]>).value[0] as InstanceType<typeof DynWinRtValue>).release()

  // Rollback on recursive InspectableArray unboxing failure: element 0 is a
  // non-IPropertyValue COM object and element 1 exceeds MAX_NESTING (64),
  // so Rust extraction must fail before materializing any leaked JS wrappers.
  let deep = own(t, toWinrtObject(['leaf'], PropertyType.InspectableArray))
  for (let depth = 0; depth < 65; depth++) {
    deep = own(t, toWinrtObject([deep], PropertyType.InspectableArray))
  }
  const failingMixed = own(t, toWinrtObject([uriFactory, deep], PropertyType.InspectableArray))
  t.throws(() => unboxObject(failingMixed), { message: /nest more than 64 levels/ })

  // Unambiguous auto-boxing without propertyType.
  t.is(unboxObject(own(t, toWinrtObject(true))), true)
  t.is(unboxObject(own(t, toWinrtObject('hello'))), 'hello')
  t.is(unboxObject(own(t, toWinrtObject(WinGuid.parse(guid)))), guid)
  const now = new Date('2026-01-02T03:04:05.678Z')
  t.deepEqual(unboxObject(own(t, toWinrtObject(now))), dateToWinrtDateTime(now))
  t.is(getPropertyType(own(t, toWinrtObject(new Int32Array([1, 2])))), PropertyType.Int32Array)
  t.is(getPropertyType(own(t, toWinrtObject(new Float32Array([1.5])))), PropertyType.SingleArray)
  t.is(getPropertyType(own(t, toWinrtObject(new BigUint64Array([9n])))), PropertyType.UInt64Array)
  t.is(getPropertyType(own(t, toWinrtObject(['a', 'b']))), PropertyType.StringArray)
  t.is(getPropertyType(own(t, toWinrtObject([true, false]))), PropertyType.BooleanArray)
  t.is(toWinrtObject(uriFactory), uriFactory)
  t.true(own(t, toWinrtObject(null)).isNull())

  // Never guess ambiguous numeric types, empty arrays, mixed arrays, Int8Array, or undefined.
  // @ts-expect-error Plain number requires explicit PropertyType.
  t.throws(() => toWinrtObject(42), { message: /cannot infer WinRT numeric PropertyType/ })
  // @ts-expect-error Plain bigint requires explicit PropertyType.
  t.throws(() => toWinrtObject(42n), { message: /cannot infer WinRT 64-bit integer PropertyType/ })
  // @ts-expect-error undefined is rejected; pass null for WinRT null.
  t.throws(() => toWinrtObject(undefined), { message: /cannot convert undefined to a WinRT Object/ })
  // Objects carrying non-native `_obj: null | undefined` must not leak a V8 ToObject TypeError.
  t.deepEqual(
    unboxObject(own(t, toWinrtObject({ _obj: null, x: 1.5, y: 2.5 }, PropertyType.Point))),
    { x: 1.5, y: 2.5 },
  )
  const dateWithNullObj = Object.assign(new Date('2026-01-02T03:04:05.678Z'), { _obj: null })
  t.deepEqual(unboxObject(own(t, toWinrtObject(dateWithNullObj))), dateToWinrtDateTime(dateWithNullObj))
  t.throws(() => toWinrtObject([null], PropertyType.GuidArray), {
    message: /expected a WinGuid or GUID string/,
  })
  t.throws(() => toWinrtObject([] as unknown as string[]), { message: /empty array/ })
  t.throws(() => toWinrtObject(['a', true] as unknown as string[]), { message: /mixed array/ })
  t.throws(() => toWinrtObject(new Int8Array([1]) as unknown as Uint8Array), { message: /Int8Array/ })
  t.throws(() => toWinrtObject(null, PropertyType.Int32), { message: /pass null without propertyType/ })
  t.throws(() => toWinrtObject(uriFactory, PropertyType.Int32), { message: /already a WinRT object/ })
  t.throws(() => toWinrtObject(1, PropertyType.Empty), { message: /PropertyType\.Empty/ })
  t.throws(() => toWinrtObject(1, PropertyType.Inspectable), { message: /PropertyType\.Inspectable/ })
  t.throws(() => toWinrtObject(1, PropertyType.OtherType), { message: /PropertyType\.OtherType/ })
  t.throws(() => toWinrtObject('ab', PropertyType.Char16), { message: /exactly 1 UTF-16 code unit/ })
  t.throws(() => toWinrtObject('\ud83d\ude00', PropertyType.Char16), { message: /exactly 1 UTF-16 code unit/ })
  t.throws(() => toWinrtObject(own(t, DynWinRtValue.i32(1))), { message: /non-object/ })
})

test('DynWinRtValue.getRuntimeClassName and .unbox() / unboxObject(WinRtObject) behave safely', (t) => {
  // Real WinRT instance returns its exact runtime class name.
  const uriFactoryIid = WinGuid.parse('44a9796f-723e-4fdf-a218-033e75b0c084')
  const createUri = DynWinRtType.registerInterface('IUriRuntimeClassFactoryClassNameTest', uriFactoryIid)
    .addMethod('CreateUri', new DynWinRtMethodSig().addIn(DynWinRtType.hstring()).addOut(DynWinRtType.object()))
    .method(6)
  const uriFactory = own(t, DynWinRtValue.activationFactory('Windows.Foundation.Uri'))
  const uriFactoryView = own(t, uriFactory.cast(uriFactoryIid))
  const uri = own(t, createUri.invoke(uriFactoryView, [own(t, DynWinRtValue.hstring('https://example.com'))]))
  t.is(uri.getRuntimeClassName(), 'Windows.Foundation.Uri')

  // Scalars, null, arrays, structs, and non-IInspectable delegates return null cleanly without throwing.
  t.is(own(t, DynWinRtValue.nullValue()).getRuntimeClassName(), null)
  t.is(own(t, DynWinRtValue.i32(7)).getRuntimeClassName(), null)
  t.is(own(t, DynWinRtValue.hstring('hi')).getRuntimeClassName(), null)
  t.is(own(t, DynWinRtArray.fromI32Values([1, 2]).toValue()).getRuntimeClassName(), null)

  // Released value holds Null and returns null cleanly.
  const transient = createUri.invoke(uriFactoryView, [own(t, DynWinRtValue.hstring('https://example.com/temp'))])
  t.is(transient.getRuntimeClassName(), 'Windows.Foundation.Uri')
  transient.release()
  t.is(transient.getRuntimeClassName(), null)

  // DynWinRtValue.prototype.unbox() mirrors unboxObject() and borrows `this`.
  const boxedInt = own(t, toWinrtObject(123, PropertyType.Int32))
  t.is(boxedInt.unbox(), 123)
  const preserved = boxedInt.unbox({ preserveType: true })
  t.true(isTypedPropertyValue(preserved))
  t.is((preserved as WinRtPropertyValue).propertyType, PropertyType.Int32)
  t.is((preserved as WinRtPropertyValue).value, 123)
  t.is(boxedInt.isNull(), false)

  // Non-IPropertyValue returns `this` unchanged; Null returns null.
  t.is(uri.unbox(), uri)
  t.is(own(t, DynWinRtValue.nullValue()).unbox(), null)

  // unboxObject(WinRtObject) returns already-projected non-IPropertyValue wrappers unchanged,
  // and unboxes IPropertyValue wrappers cleanly.
  const projectedUri = { _obj: uri }
  t.is(unboxObject(projectedUri), projectedUri)
  const projectedPropVal = { _obj: boxedInt }
  t.is(unboxObject(projectedPropVal), 123)
  const projectedNull = { _obj: own(t, DynWinRtValue.nullValue()) }
  t.is(unboxObject(projectedNull), null)

  // Atomic single-read ownership in toWinrtObjectWithOwnership preserves exact
  // carrier identity (no reconstruction) and distinguishes borrowed vs newly boxed.
  const [adopted, adoptedOwned] = toWinrtObjectWithOwnership(projectedUri)
  t.is(adopted, uri)
  t.false(adoptedOwned)
  t.is(toWinrtObject(projectedUri), uri)

  let dateGetterReads = 0
  const statefulDate = new Date('2026-01-02T03:04:05.678Z')
  Object.defineProperty(statefulDate, '_obj', {
    get() {
      dateGetterReads += 1
      return dateGetterReads === 1 ? undefined : uri
    },
    configurable: true,
  })
  const [boxedStatefulDate, dateOwned] = toWinrtObjectWithOwnership(statefulDate)
  t.is(dateGetterReads, 1)
  t.true(dateOwned)
  t.deepEqual(unboxObject(boxedStatefulDate), dateToWinrtDateTime(statefulDate))
  boxedStatefulDate.release()
  t.false(uri.isNull())
  t.is(uri.getRuntimeClassName(), 'Windows.Foundation.Uri')

  // Second call where stateful `_obj` returns `uri` on read 1 borrows exact carrier (`owned === false`).
  const [adoptedFromGetter, getterOwned] = toWinrtObjectWithOwnership(statefulDate)
  t.is(dateGetterReads, 2)
  t.is(adoptedFromGetter, uri)
  t.false(getterOwned)
  t.false(uri.isNull())
  t.is(uri.getRuntimeClassName(), 'Windows.Foundation.Uri')
})

test('toWinrtObject preserves async single-shot state, memory_buffer_parent, and MutableObjectValueView rejects scalar DynWinRtValue', async (t) => {
  // 1. Adopting `{ _obj: asyncOp }` preserves single-shot toPromise() carrier state.
  const storageFileIid = WinGuid.parse('fa3f6186-4214-428c-a64c-14c9ac7315ea')
  const storageFileType = DynWinRtType.runtimeClass(
    'Windows.Storage.StorageFile',
    DynWinRtType.interface(storageFileIid),
  )
  const staticsIid = WinGuid.parse('5984c710-daf2-43c8-8bb4-a4d3eacfd03f')
  const staticsType = DynWinRtType.registerInterface('IStorageFileStaticsCarrierTest', staticsIid)
    .addMethod(
      'GetFileFromPathAsync',
      new DynWinRtMethodSig()
        .addIn(DynWinRtType.hstring())
        .addOut(DynWinRtType.iAsyncOperation(storageFileType)),
    )
  const statics = own(t, own(t, DynWinRtValue.activationFactory('Windows.Storage.StorageFile')).cast(staticsIid))
  const asyncOp = own(
    t,
    staticsType
      .methodByName('GetFileFromPathAsync')
      .invoke(statics, [own(t, DynWinRtValue.hstring(process.execPath))]),
  )
  const adoptedOp = toWinrtObject({ _obj: asyncOp })
  t.is(adoptedOp, asyncOp)
  const [adoptedOp2, opOwned] = toWinrtObjectWithOwnership({ _obj: asyncOp })
  t.is(adoptedOp2, asyncOp)
  t.false(opOwned)
  const file = own(t, await asyncOp.toPromise())
  t.false(file.isNull())
  // Single-shot tracking must remain intact on the adopted carrier (2nd toPromise() must fail with E_ILLEGAL_DELEGATE_ASSIGNMENT).
  await t.throwsAsync(() => Promise.resolve().then(() => adoptedOp.toPromise()), {
    message: /0x80000018|delegate was assigned/i,
  })

  // 2. Adopting `{ _obj: memBufRef }` preserves memory_buffer_parent close-guard tracking.
  const mbFactoryIid = WinGuid.parse('fbc4dd2b-245b-11e4-af98-689423260cf8')
  const iMemoryBufferIid = WinGuid.parse('fbc4dd2a-245b-11e4-af98-689423260cf8')
  const iMemRefIid = WinGuid.parse('fbc4dd29-245b-11e4-af98-689423260cf8')
  const closableIid = WinGuid.parse('30d5a829-7fa4-4026-83bb-d75bae4ea99e')
  const createMb = DynWinRtType.registerInterface('IMemoryBufferFactoryCarrierTest', mbFactoryIid)
    .addMethod('Create', new DynWinRtMethodSig().addIn(DynWinRtType.u32()).addOut(DynWinRtType.object()))
    .method(6)
  const createRef = DynWinRtType.registerInterface('IMemoryBufferCarrierTest', iMemoryBufferIid)
    .addMethod('CreateReference', new DynWinRtMethodSig().addOut(DynWinRtType.interface(iMemRefIid)))
    .method(6)
  const closableClose = DynWinRtType.registerInterface('IClosableCarrierTest', closableIid)
    .addMethod('Close', new DynWinRtMethodSig())
    .method(6)
  const mbFactory = own(t, own(t, DynWinRtValue.activationFactory('Windows.Foundation.MemoryBuffer')).cast(mbFactoryIid))
  const mb = own(t, createMb.invoke(mbFactory, [own(t, DynWinRtValue.u32(8))]))
  const mbClosable = own(t, mb.cast(closableIid))
  const memRef = own(t, createRef.invoke(mb, []))
  const memRefClosable = own(t, memRef.cast(closableIid))
  const adoptedRef = toWinrtObject({ _obj: memRef })
  t.is(adoptedRef, memRef)
  adoptedRef.withByteView((view) => {
    t.is(view.byteLength, 8)
    // Parent MemoryBuffer close must still be blocked while reference byte view is active.
    t.throws(() => closableClose.invoke(mbClosable, []), {
      message: /active|in use|memory buffer/i,
    })
  })
  closableClose.invoke(memRefClosable, [])
  closableClose.invoke(mbClosable, [])

  // 3. MutableObjectValueView rejects non-Object raw DynWinRtValue BEFORE calling map adapter.
  const mapHandle = own(
    t,
    DynWinRtValue.createMap([], [], DynWinRtType.hstring(), DynWinRtType.object()),
  )
  let setCalls = 0
  let insertCalls = 0
  const adapter = {
    _obj: mapHandle,
    get size() {
      return 0
    },
    has: () => false,
    get: () => undefined,
    lookup: () => null,
    keys: () => [][Symbol.iterator](),
    values: () => [][Symbol.iterator](),
    entries: () => [][Symbol.iterator](),
    [Symbol.iterator]: () => [][Symbol.iterator](),
    set() {
      setCalls += 1
      return this
    },
    insert() {
      insertCalls += 1
      return false
    },
    delete: () => false,
    remove: () => {},
    clear: () => {},
  }
  const view = objectValueView(adapter)
  const scalar = own(t, DynWinRtValue.i32(7))
  t.throws(() => view.set('bad', scalar), { message: /non-object/ })
  t.throws(() => view.insert('bad', scalar), { message: /non-object/ })
  t.is(setCalls, 0)
  t.is(insertCalls, 0)
})



