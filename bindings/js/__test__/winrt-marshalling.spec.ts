// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import vm from 'node:vm'
import test, { type ExecutionContext } from 'ava'
import {
  DynWinRtArray,
  DynWinRtImplementation,
  DynWinRtInterfacePlan,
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
  inspectError,
  isTypedPropertyValue,
  msToWinrtTimeSpan,
  objectValueView,
  rawGetI32,
  rawGetString,
  roInitialize,
  sameWinrtObject,
  toWinrtObject,
  toWinrtObjectWithOwnership,
  typedPropertyValue,
  unboxObject,
  withByteView,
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

test('released arguments never reach WinRT slots, including nullable object inputs', (t) => {
  const iid = WinGuid.parse('0de95d84-d02b-46a4-a461-131a3e490af6')
  const type = DynWinRtType.object()
  const slots = [1, 2, 3].map((count) => {
    let signature = new DynWinRtMethodSig()
    for (let i = 0; i < count; i++) signature = signature.addIn(type)
    return { name: `Take${count}`, vtableIndex: 5 + count, signature }
  })
  let calls = 0
  const impl = DynWinRtImplementation.create(
    [DynWinRtInterfacePlan.create('IReleasedInputs', DynWinRtType.interface(iid), slots)],
    () => {
      calls++
      return []
    },
    'Tests.ReleasedInputs',
  )
  t.teardown(() => impl.dispose())
  const view = own(t, own(t, impl.toValue()).cast(iid))
  const nil = own(t, DynWinRtValue.nullValue())
  const expired = DynWinRtValue.nullValue()
  expired.release()
  expired.release()
  t.true(expired.isNull())
  t.is(toWinrtObject(nil), nil)
  t.throws(() => DynWinRtValue.boxReference(expired, DynWinRtType.u32()), { message: /released/ })
  for (const { signature, vtableIndex } of slots) {
    const method = signature.bindSlot(vtableIndex)
    const args = Array<DynWinRtValue>(vtableIndex - 5).fill(nil)
    own(t, method.invoke(view, args))
    args[args.length - 1] = expired
    t.throws(() => method.invoke(view, args), { message: /released/ })
  }
  t.is(calls, 3)
})

test('released values cannot be boxed or stored as null in owning conversions', (t) => {
  const type = DynWinRtType.object()
  const holder = DynWinRtStruct.create(DynWinRtType.structType('Tests.ReleasedHolder', [type]))
  const original = own(t, toWinrtObject('keep'))
  holder.setObject(0, original)
  const expired = toWinrtObject('expired')
  expired.release()
  for (const convert of [
    () => toWinrtObject(expired),
    () => toWinrtObject({ _obj: expired }),
    () => toWinrtObject([expired], PropertyType.InspectableArray),
    () => DynWinRtValue.createVector([expired], type),
    () => DynWinRtValue.createMap([expired], [original], type, type),
    () => DynWinRtValue.createMap([original], [expired], type, type),
    () => DynWinRtArray.fromObjectValues([expired], type),
    () => holder.setObject(0, expired),
  ]) {
    t.throws(convert, { message: /released/ })
  }
  t.true(sameWinrtObject(own(t, holder.getObject(0)), original))
  holder.setObject(0, own(t, DynWinRtValue.nullValue()))
  t.true(own(t, holder.getObject(0)).isNull())
})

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

test('struct fields follow metadata recursively and reject invalid snapshots', (t) => {
  const T = DynWinRtType
  const flags = T.enumType('Tests.FieldFlags', [], [], T.u32())
  const inner = T.structType('Tests.InnerFields', [T.boolType(), T.i64(), T.u64(), T.char16(), flags])
  const outer = T.structType('Tests.OuterFields', [T.hstring(), inner, T.guidType(), T.f32(), T.hresult()])
  const guid = WinGuid.parse('db6b8d33-76bd-4e30-8af7-a844dc37b7a0')
  const fields = [true, -(1n << 63n), (1n << 64n) - 1n, 0xd800, 0xffffffff] as const
  const nested = DynWinRtStruct.fromFields(inner, fields)
  for (const value of [nested, fields]) {
    const record = DynWinRtStruct.fromFields(outer, ['a\ud800\0', value, guid, 1.25, -1])
    const raw = own(t, record.toValue())
    for (const expected of [inner, T.i32()]) {
      t.throws(() => record.toFields(expected), { message: /Expected struct/ })
      t.throws(() => raw.toStructFields(expected), { message: /Expected struct/ })
    }
    // @ts-expect-error an expected schema must be a DynWinRtType
    t.throws(() => raw.toStructFields(record))
    // @ts-expect-error null is not an expected type
    t.throws(() => record.toFields(null))
    for (const result of [record.toFields(), raw.toStructFields(), record.toFields(outer), raw.toStructFields(outer)]) {
      t.true(result[2] instanceof WinGuid)
      t.is(String(result[2]), guid.toString())
      t.deepEqual(result.slice(0, 2), ['a\ud800\0', [...fields]])
      t.deepEqual(result.slice(3), [1.25, -1])
    }
    record.release()
    t.throws(() => record.toFields(), { message: /released/ })
    raw.release()
    t.throws(() => raw.toStructFields(), { message: /released/ })
  }
  nested.release()
  t.throws(() => DynWinRtStruct.fromFields(outer, ['', nested, guid, 0, 0]), { message: /field 1.*released/ })
  t.throws(() => DynWinRtStruct.fromFields(T.i32(), []), { message: /struct type/ })
  // @ts-expect-error field lists must be arrays
  t.throws(() => DynWinRtStruct.fromFields(inner, { length: 5 }), { message: /Array/ })
  t.throws(() => DynWinRtStruct.fromFields(inner, fields.slice(1)), { message: /requires 5/ })
  t.throws(() => DynWinRtStruct.fromFields(outer, ['x', [true, 0, -1n, 0, 0], guid, 0, 0]), {
    message: /field 1.*field 2/,
  })
  t.throws(() => DynWinRtStruct.fromFields(inner, [true, 2 ** 53, 0, 0, 0]), { message: /field 1/ })
  t.throws(() => DynWinRtStruct.fromFields(outer, ['', fields, {}, 0, 0]), { message: /field 2/ })
  t.throws(() => own(t, DynWinRtValue.i32(1)).toStructFields(), { message: /not a Struct/ })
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
  const create = factoryType.method(6)
  const bound = create.bindFactory('Windows.Devices.Geolocation.Geopoint', factoryIid)
  t.throws(() => bound.invoke([[1, 2, '3']]), { message: /argument 0.*field 2/ })
  const wrong = DynWinRtStruct.create(DynWinRtType.structType('Tests.OtherPosition', Array(3).fill(DynWinRtType.f64())))
  t.throws(() => create.invoke(factory, [wrong]), { message: /Expected struct/ })
  wrong.release()
  t.throws(() => create.invokeAll(factory, [wrong]), { message: /released/ })
  t.throws(() => create.invoke(factory, [[1, 2, '3']]), { message: /argument 0.*field 2/ })

  for (const expected of [
    [47.643, -122.131, 100],
    [-33.86, 151.21, -25],
    [0, 0, 0],
  ]) {
    const input = DynWinRtStruct.create(positionType)
    expected.forEach((value, index) => input.setF64(index, value))
    const inputValue = own(t, input.toValue())
    for (const arg of [input, expected] as const) {
      const [result] = create.invokeAll(factory, [arg])
      const direct = own(t, create.invoke(factory, [arg]))
      for (const item of [own(t, result), direct, own(t, bound.invoke([arg]))]) {
        t.deepEqual(own(t, geopointType.method(6).invoke(item, [])).toStructFields(), expected)
      }
    }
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

test('withByteView shares a scoped lease across raw and projected IBuffer inputs', (t) => {
  const raw = own(t, DynWinRtValue.fromBuffer(Buffer.from([7])))
  const projected = { _obj: raw }
  const escaped = withByteView(projected, (view) => {
    view[0] += 1
    return view
  })
  t.is(escaped.byteLength, 0)
  t.is(withByteView(raw, (view) => view[0]), 8)
  // @ts-expect-error Exercise JavaScript callers passing async functions.
  t.throws(() => withByteView(projected, async () => 1), { message: /synchronous function/ })
  // @ts-expect-error A synchronous function must not return a Promise either.
  t.throws(() => withByteView(projected, () => Promise.resolve(1)), { message: /Promise\/thenable/ })
})

test('withByteView rejects invalid or released projections before invoking the callback', (t) => {
  const callback = () => t.fail('unexpected byte view')
  for (const invalid of [null, {}, { _obj: null }, { _obj: 42 }]) {
    // @ts-expect-error Exercise malformed JavaScript inputs.
    t.throws(() => withByteView(invalid, callback), { message: /DynWinRtValue/ })
  }
  const raw = DynWinRtValue.fromBuffer(Buffer.from([1]))
  raw.release()
  t.throws(() => withByteView({ _obj: raw }, callback), { message: /released/ })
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
    const error = t.throws(() => closableClose.invoke(mbClosable, []), { message: /active|in use|memory buffer/i })
    t.is(inspectError(error).code, 'ERR_WINRT_MEMORY_BUFFER_IN_USE')
    t.is(inspectError(error).surface, 'winrt')
    return view[0] + view[15]
  })
  t.is(total, 0xde + 0xad)
  t.true((leakedMb!.buffer as ArrayBuffer).detached)

  // IMemoryBufferReference.withByteView() sees the written bytes and blocks Close() on BOTH ref and parent mb!
  let leakedRef: Uint8Array | undefined
  const observed = withByteView({ _obj: ref }, (view) => {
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

  Object.defineProperty(mapHandle, 'cast', {
    value() {
      throw Object.assign(new Error('Localized interface failure'), { hresult: -2147467262 })
    },
  })
  t.throws(() => objectValueView(adapter), { message: /not a map with Object values/ })
})

test('direct UTF-16 HSTRING bridge preserves empty, surrogate pairs, embedded NUL, and >512 code-unit strings', (t) => {
  const pvStaticsIid = WinGuid.parse('629bdbc8-d932-4ff4-96b9-8d96c5c1e858')
  const pvIid = WinGuid.parse('4bd682dd-7554-40e9-9a9b-82654ede7e62')
  const createString = new DynWinRtMethodSig()
    .addIn(DynWinRtType.hstring())
    .addOut(DynWinRtType.object())
    .bindSlot(18)
  const getString = new DynWinRtMethodSig().addOut(DynWinRtType.hstring()).bindSlot(19)
  const pvStatics = own(
    t,
    own(t, DynWinRtValue.activationFactory('Windows.Foundation.PropertyValue')).cast(pvStaticsIid),
  )

  const strStructType = DynWinRtType.structType('DynWinRT.Tests.Utf16Struct', [DynWinRtType.hstring()])
  const strStruct = DynWinRtStruct.create(strStructType)
  t.teardown(() => strStruct.release())

  const samples = [
    '',
    'ascii',
    '\0',
    '\0\0\0',
    'a\0b\0c',
    '🚀𝄞👨‍👩‍👧‍👦 café 世界',
    '\ud800',
    'x'.repeat(254) + '🚀',
    'x'.repeat(255),
    'x'.repeat(255) + '🚀',
    'x'.repeat(256),
    'x'.repeat(256) + '🚀',
    'x'.repeat(257),
    'x'.repeat(258),
    'x'.repeat(259),
    'a'.repeat(512) + '\0🚀' + 'b'.repeat(512),
    '\0'.repeat(300),
  ]

  for (const sample of samples) {
    // DynWinRtValue.hstring + toString
    const val = own(t, DynWinRtValue.hstring(sample))
    const valStr = val.toString()
    t.is(valStr.length, sample.length)
    t.is(valStr, sample)

    // DynWinRtStruct.setHstring + getHstring
    strStruct.setHstring(0, sample)
    const structStr = strStruct.getHstring(0)
    t.is(structStr.length, sample.length)
    t.is(structStr, sample)

    // invokeHstring + getString + getStringOnIid + rawGetString through real PropertyValue
    const boxed = own(t, createString.invokeHstring(pvStatics, sample))
    const pvView = own(t, boxed.cast(pvIid))
    t.is(getString.getString(pvView), sample)
    t.is(rawGetString(getString, pvView), sample)
    t.is(getString.getStringOnIid(boxed, pvIid), sample)
  }

  // Real WinRT setHstring via XmlDocument.LoadXml + invokeHstringToString via Uri.EscapeComponent + invoke2Hstring
  const xmlIoIid = WinGuid.parse('6cd0e74e-ee65-4489-9ebf-ca43e87ba637')
  const loadXml = new DynWinRtMethodSig().addIn(DynWinRtType.hstring()).bindSlot(6)
  const xmlIid = WinGuid.parse('f7f3a506-1e87-42d6-bcfb-b8c809fa5494')
  const getXml = new DynWinRtMethodSig().addOut(DynWinRtType.hstring()).bindSlot(6)
  const activate = new DynWinRtMethodSig().addOut(DynWinRtType.object()).bindSlot(6)
  const xmlDoc = own(t, activate.invoke(own(t, DynWinRtValue.activationFactory('Windows.Data.Xml.Dom.XmlDocument')), []))
  const xmlIo = own(t, xmlDoc.cast(xmlIoIid))
  const xmlPayload = `<root>hello 🚀 世界 ${'z'.repeat(300)}</root>`
  loadXml.setHstring(xmlIo, xmlPayload)
  t.is(getXml.getStringOnIid(xmlDoc, WinGuid.parse('5cc5b382-e6dd-4991-abef-06d8d2e7bd0c')), xmlPayload)
  t.false(own(t, xmlDoc.cast(xmlIid)).isNull())

  const uriStaticsIid = WinGuid.parse('c1d432ba-c824-4452-a7fd-512bc3bbe9a1')
  const escapeComponent = new DynWinRtMethodSig()
    .addIn(DynWinRtType.hstring())
    .addOut(DynWinRtType.hstring())
    .bindSlot(7)
  const uriStatics = own(t, own(t, DynWinRtValue.activationFactory('Windows.Foundation.Uri')).cast(uriStaticsIid))
  t.is(escapeComponent.invokeHstringToString(uriStatics, 'hello 🚀'), 'hello%20%F0%9F%9A%80')

  const uriFactoryIid = WinGuid.parse('44a9796f-723e-4fdf-a218-033e75b0c084')
  const uriIid = WinGuid.parse('9e365e57-48b2-4160-956f-c7385120bbfc')
  const createWithRelative = new DynWinRtMethodSig()
    .addIn(DynWinRtType.hstring())
    .addIn(DynWinRtType.hstring())
    .addOut(DynWinRtType.interface(uriIid))
    .bindSlot(7)
  const uriHost = new DynWinRtMethodSig().addOut(DynWinRtType.hstring()).bindSlot(11)
  const uriFactory = own(t, own(t, DynWinRtValue.activationFactory('Windows.Foundation.Uri')).cast(uriFactoryIid))
  const combined = own(t, createWithRelative.invoke2Hstring(uriFactory, 'https://example.com/a/', 'sub/page'))
  t.is(uriHost.getString(combined), 'example.com')

  // Non-string inputs must be rejected cleanly with TypeError.
  for (const invalid of [123, null, undefined, {}, true]) {
    t.throws(() => DynWinRtValue.hstring(invalid as unknown as string), { instanceOf: TypeError })
    t.throws(() => strStruct.setHstring(0, invalid as unknown as string), { instanceOf: TypeError })
    t.throws(() => loadXml.setHstring(xmlIo, invalid as unknown as string), { instanceOf: TypeError })
    t.throws(() => createString.invokeHstring(pvStatics, invalid as unknown as string), { instanceOf: TypeError })
    t.throws(() => escapeComponent.invokeHstringToString(uriStatics, invalid as unknown as string), {
      instanceOf: TypeError,
    })
    t.throws(() => createWithRelative.invoke2Hstring(uriFactory, invalid as unknown as string, 'sub'), {
      instanceOf: TypeError,
    })
    t.throws(() => createWithRelative.invoke2Hstring(uriFactory, 'https://example.com/', invalid as unknown as string), {
      instanceOf: TypeError,
    })
  }
})

test('DynWinRtMethodHandle fast getters, setters, typed invokes, get*OnIid, and Async/MemoryBuffer lifetimes', async (t) => {
  const pvStaticsIid = WinGuid.parse('629bdbc8-d932-4ff4-96b9-8d96c5c1e858')
  const pvIid = WinGuid.parse('4bd682dd-7554-40e9-9a9b-82654ede7e62')

  const createI32 = new DynWinRtMethodSig().addIn(DynWinRtType.i32()).addOut(DynWinRtType.object()).bindSlot(10)
  const createU32 = new DynWinRtMethodSig().addIn(DynWinRtType.u32()).addOut(DynWinRtType.object()).bindSlot(11)
  const createI64 = new DynWinRtMethodSig().addIn(DynWinRtType.i64()).addOut(DynWinRtType.object()).bindSlot(12)
  const createU64 = new DynWinRtMethodSig().addIn(DynWinRtType.u64()).addOut(DynWinRtType.object()).bindSlot(13)
  const createF32 = new DynWinRtMethodSig().addIn(DynWinRtType.f32()).addOut(DynWinRtType.object()).bindSlot(14)
  const createF64 = new DynWinRtMethodSig().addIn(DynWinRtType.f64()).addOut(DynWinRtType.object()).bindSlot(15)
  const createBool = new DynWinRtMethodSig()
    .addIn(DynWinRtType.boolType())
    .addOut(DynWinRtType.object())
    .bindSlot(17)
  const createInspectable = new DynWinRtMethodSig()
    .addIn(DynWinRtType.object())
    .addOut(DynWinRtType.object())
    .bindSlot(19)

  const getI32 = new DynWinRtMethodSig().addOut(DynWinRtType.i32()).bindSlot(11)
  const getU32 = new DynWinRtMethodSig().addOut(DynWinRtType.u32()).bindSlot(12)
  const getI64 = new DynWinRtMethodSig().addOut(DynWinRtType.i64()).bindSlot(13)
  const getU64 = new DynWinRtMethodSig().addOut(DynWinRtType.u64()).bindSlot(14)
  const getF32 = new DynWinRtMethodSig().addOut(DynWinRtType.f32()).bindSlot(15)
  const getF64 = new DynWinRtMethodSig().addOut(DynWinRtType.f64()).bindSlot(16)
  const getBool = new DynWinRtMethodSig().addOut(DynWinRtType.boolType()).bindSlot(18)

  const pvStatics = own(
    t,
    own(t, DynWinRtValue.activationFactory('Windows.Foundation.PropertyValue')).cast(pvStaticsIid),
  )

  const boxedI32 = own(t, createI32.invokeI32(pvStatics, -12345))
  const pvI32 = own(t, boxedI32.cast(pvIid))
  t.is(getI32.getI32(pvI32), -12345)
  t.is(getI32.getI32OnIid(boxedI32, pvIid), -12345)

  const boxedU32 = own(t, createU32.invokeU32(pvStatics, 0xffffffff))
  const pvU32 = own(t, boxedU32.cast(pvIid))
  t.is(getU32.getU32(pvU32), 0xffffffff)
  t.is(getU32.getU32OnIid(boxedU32, pvIid), 0xffffffff)

  const i64Val = -(1n << 62n) - 7n
  const boxedI64 = own(t, createI64.invoke(pvStatics, [own(t, DynWinRtValue.i64(i64Val))]))
  const pvI64 = own(t, boxedI64.cast(pvIid))
  t.is(getI64.getI64(pvI64), i64Val)

  const u64Val = (1n << 63n) + 42n
  const boxedU64 = own(t, createU64.invoke(pvStatics, [own(t, DynWinRtValue.u64(u64Val))]))
  const pvU64 = own(t, boxedU64.cast(pvIid))
  t.is(getU64.getU64(pvU64), u64Val)

  const boxedF32 = own(t, createF32.invoke(pvStatics, [own(t, DynWinRtValue.f32(1.25))]))
  const pvF32 = own(t, boxedF32.cast(pvIid))
  t.is(getF32.getF32(pvF32), 1.25)

  const boxedF64 = own(t, createF64.invokeF64(pvStatics, -3.625))
  const pvF64 = own(t, boxedF64.cast(pvIid))
  t.is(getF64.getF64(pvF64), -3.625)
  t.is(getF64.getF64OnIid(boxedF64, pvIid), -3.625)

  const boxedBool = own(t, createBool.invokeBool(pvStatics, true))
  const pvBool = own(t, boxedBool.cast(pvIid))
  t.is(getBool.getBool(pvBool), true)
  t.is(getBool.getBoolOnIid(boxedBool, pvIid), true)

  // invokeObj, invokeObjToBool, getStringOnIid, and getObjOnIid on Uri
  const uriFactoryIid = WinGuid.parse('44a9796f-723e-4fdf-a218-033e75b0c084')
  const uriIid = WinGuid.parse('9e365e57-48b2-4160-956f-c7385120bbfc')
  const uriCanonIid = WinGuid.parse('758d9661-221c-480f-a339-50656673f46f')
  const createUri = new DynWinRtMethodSig()
    .addIn(DynWinRtType.hstring())
    .addOut(DynWinRtType.interface(uriIid))
    .bindSlot(6)
  const uriEquals = new DynWinRtMethodSig()
    .addIn(DynWinRtType.interface(uriIid))
    .addOut(DynWinRtType.boolType())
    .bindSlot(21)
  const uriQueryParsed = new DynWinRtMethodSig().addOut(DynWinRtType.object()).bindSlot(15)
  const uriAbsCanon = DynWinRtType.registerInterface('IUriAbsCanonFastPaths', uriCanonIid)
    .addMethod('get_AbsoluteCanonicalUri', new DynWinRtMethodSig().addOut(DynWinRtType.hstring()))
    .method(6)
  const uriFactory = own(t, own(t, DynWinRtValue.activationFactory('Windows.Foundation.Uri')).cast(uriFactoryIid))
  const uriA = own(t, createUri.invokeHstring(uriFactory, 'https://example.com:8080/p?a=1'))
  const uriB = own(t, createUri.invokeHstring(uriFactory, 'https://example.com:8080/p?a=1'))
  const uriC = own(t, createUri.invokeHstring(uriFactory, 'https://other.example/'))

  const inspected = own(t, createInspectable.invokeObj(pvStatics, uriA))
  t.true(sameWinrtObject(inspected, uriA))
  t.true(uriEquals.invokeObjToBool(uriA, uriB))
  t.false(uriEquals.invokeObjToBool(uriA, uriC))
  const nullEqualsErr = t.throws(() =>
    uriEquals.invokeObjToBool(uriA, own(t, DynWinRtValue.nullValue())),
  ) as Error & { hresult?: number }
  t.is(nullEqualsErr.hresult, -2147467261)
  t.is(uriAbsCanon.getStringOnIid(uriA, uriCanonIid), 'https://example.com:8080/p?a=1')
  const parsed = own(t, uriQueryParsed.getObjOnIid(uriA, uriIid))
  t.false(parsed.isNull())

  // Registered-IID mismatch fails closed BEFORE vtable dispatch.
  t.throws(() => uriAbsCanon.getStringOnIid(uriA, uriIid), { message: /registered interface IID/ })
  // Unsupported IID throws structured WinRT error with E_NOINTERFACE HRESULT.
  const noIface = t.throws(() => getI32.getI32OnIid(uriA, pvIid)) as Error & { hresult?: number }
  t.is(noIface.hresult, -2147467262)

  // Wrong return type rejection on typed primitive invokes.
  t.throws(() => createUri.invokeHstringToString(uriFactory, 'https://example.com'), {
    message: /expected HString result/,
  })
  t.throws(() => createInspectable.invokeObjToBool(pvStatics, uriA), {
    message: /expected Bool result/,
  })

  // setI64, setU64, setObj via local WinRT implementation round-trip.
  const customIid = WinGuid.parse('b35a2d10-81e7-4c9a-9f60-2a41c8e70419')
  let lastI64 = 0n
  let lastU64 = 0n
  let lastObjNull = false
  let lastObjSameAsUri = false
  const impl = DynWinRtImplementation.create(
    [
      DynWinRtInterfacePlan.create('ICustomFastSetters', DynWinRtType.interface(customIid), [
        {
          name: 'put_I64',
          vtableIndex: 6,
          signature: new DynWinRtMethodSig().addIn(DynWinRtType.i64()),
        },
        {
          name: 'put_U64',
          vtableIndex: 7,
          signature: new DynWinRtMethodSig().addIn(DynWinRtType.u64()),
        },
        {
          name: 'put_Obj',
          vtableIndex: 8,
          signature: new DynWinRtMethodSig().addIn(DynWinRtType.interface(uriIid)),
        },
        {
          name: 'is_Null_Obj',
          vtableIndex: 9,
          signature: new DynWinRtMethodSig().addIn(DynWinRtType.interface(uriIid)).addOut(DynWinRtType.boolType()),
        },
        {
          name: 'echo_Obj',
          vtableIndex: 10,
          signature: new DynWinRtMethodSig()
            .addIn(DynWinRtType.interface(uriIid))
            .addOut(DynWinRtType.interface(uriIid)),
        },
      ]),
    ],
    (_ifaceIndex: number, vtableIndex: number, args: DynWinRtValue[]) => {
      if (vtableIndex === 6) {
        lastI64 = args[0].toI64Bigint()
      } else if (vtableIndex === 7) {
        lastU64 = args[0].toU64Bigint()
      } else if (vtableIndex === 8) {
        lastObjNull = args[0].isNull()
        lastObjSameAsUri = !lastObjNull && sameWinrtObject(args[0], uriA)
      } else if (vtableIndex === 9) {
        return [DynWinRtValue.boolValue(args[0].isNull())]
      } else if (vtableIndex === 10) {
        return [args[0]]
      }
      return []
    },
    'DynWinRT.Tests.FastSetterTarget',
  )
  t.teardown(() => impl.dispose())
  const customRoot = own(t, impl.toValue())
  const customView = own(t, customRoot.cast(customIid))
  const customIface = DynWinRtType.registerInterface('ICustomFastSetters', customIid)
    .addMethod('put_I64', new DynWinRtMethodSig().addIn(DynWinRtType.i64()))
    .addMethod('put_U64', new DynWinRtMethodSig().addIn(DynWinRtType.u64()))
    .addMethod('put_Obj', new DynWinRtMethodSig().addIn(DynWinRtType.interface(uriIid)))
    .addMethod(
      'is_Null_Obj',
      new DynWinRtMethodSig().addIn(DynWinRtType.interface(uriIid)).addOut(DynWinRtType.boolType()),
    )
    .addMethod(
      'echo_Obj',
      new DynWinRtMethodSig().addIn(DynWinRtType.interface(uriIid)).addOut(DynWinRtType.interface(uriIid)),
    )
  customIface.method(6).setI64(customView, -(1n << 63n))
  t.is(lastI64, -(1n << 63n))
  customIface.method(6).setI64(customView, 42)
  t.is(lastI64, 42n)
  customIface.method(7).setU64(customView, (1n << 64n) - 1n)
  t.is(lastU64, (1n << 64n) - 1n)
  customIface.method(7).setU64(customView, 123)
  t.is(lastU64, 123n)
  customIface.method(8).setObj(customView, uriA)
  t.false(lastObjNull)
  t.true(lastObjSameAsUri)
  customIface.method(8).setObj(customView, own(t, DynWinRtValue.nullValue()))
  t.true(lastObjNull)
  t.true(customIface.method(9).invokeObjToBool(customView, own(t, DynWinRtValue.nullValue())))
  t.false(customIface.method(9).invokeObjToBool(customView, uriA))
  t.true(own(t, customIface.method(10).invokeObj(customView, own(t, DynWinRtValue.nullValue()))).isNull())
  t.true(sameWinrtObject(own(t, customIface.method(10).invokeObj(customView, uriA)), uriA))

  // Async receiver borrowed safely across fast getter (closes dangling IUnknown hazard on Async).
  const sfStaticsIid = WinGuid.parse('5984c710-daf2-43c8-8bb4-a4d3eacfd03f')
  const sfIid = WinGuid.parse('fa3f6186-4214-428c-a64c-14c9ac7315ea')
  const getFileAsync = new DynWinRtMethodSig()
    .addIn(DynWinRtType.hstring())
    .addOut(
      DynWinRtType.iAsyncOperation(
        DynWinRtType.runtimeClass('Windows.Storage.StorageFile', DynWinRtType.interface(sfIid)),
      ),
    )
    .bindSlot(6)
  const sfStatics = own(t, own(t, DynWinRtValue.activationFactory('Windows.Storage.StorageFile')).cast(sfStaticsIid))
  const asyncOp = own(t, getFileAsync.invokeHstring(sfStatics, process.execPath))
  const iAsyncInfoIid = WinGuid.parse('00000036-0000-0000-c000-000000000046')
  const asyncInfoRegistered = DynWinRtType.registerInterface('IAsyncInfoFastPathBoundTest', iAsyncInfoIid)
    .addMethod('get_Id', new DynWinRtMethodSig().addOut(DynWinRtType.u32()))
    .addMethod('get_Status', new DynWinRtMethodSig().addOut(DynWinRtType.i32()))
  const asyncInfoView = own(t, asyncOp.cast(iAsyncInfoIid))
  const asyncGetId = new DynWinRtMethodSig().addOut(DynWinRtType.u32()).bindSlot(6)
  const asyncGetStatus = new DynWinRtMethodSig().addOut(DynWinRtType.i32()).bindSlot(7)
  // Registered interface handle binds Async receiver to exact interface_iid().
  t.is(asyncInfoRegistered.method(6).getU32(asyncOp), asyncOp.asyncId())
  t.is(asyncInfoRegistered.method(7).getI32(asyncOp), asyncOp.asyncStatus())
  // Unbound bindSlot handle rejects raw Async receiver (must cast or use get*OnIid).
  t.throws(() => asyncGetId.getU32(asyncOp), { message: /unbound MethodHandle/ })
  // Registered handle for an unsupported interface rejects raw Async with E_NOINTERFACE.
  const asyncWrongIface = t.throws(() => uriAbsCanon.getString(asyncOp)) as Error & { hresult?: number }
  t.is(asyncWrongIface.hresult, -2147467262)
  t.is(asyncGetId.getU32(asyncInfoView), asyncOp.asyncId())
  t.is(asyncGetId.getU32OnIid(asyncOp, iAsyncInfoIid), asyncOp.asyncId())
  t.is(asyncGetStatus.getI32OnIid(asyncOp, iAsyncInfoIid), asyncOp.asyncStatus())
  own(t, await asyncOp.toPromise())

  // Reentrant arg.release() inside synchronous JS callbacks must not invalidate native args,
  // and multi-output WinRT signatures must invoke exactly once via invoke/invokeHstring/invokeI32.
  const reentryIid = WinGuid.parse('e4f8c2a1-9b3d-4e70-a512-6c8f3d1e9a04')
  let pendingReleaseArg: DynWinRtValue | null = null
  let twoOutHstringCalls = 0
  let twoOutI32Calls = 0
  let invalidArgCalls = 0
  const reentryImpl = DynWinRtImplementation.create(
    [
      DynWinRtInterfacePlan.create('IReentryAndMultiOutTest', DynWinRtType.interface(reentryIid), [
        {
          name: 'EchoStringReentry',
          vtableIndex: 6,
          signature: new DynWinRtMethodSig().addIn(DynWinRtType.hstring()).addOut(DynWinRtType.hstring()),
        },
        {
          name: 'CheckObjReentry',
          vtableIndex: 7,
          signature: new DynWinRtMethodSig()
            .addIn(DynWinRtType.interface(uriIid))
            .addOut(DynWinRtType.boolType()),
        },
        {
          name: 'SetObjReentry',
          vtableIndex: 8,
          signature: new DynWinRtMethodSig().addIn(DynWinRtType.interface(uriIid)),
        },
        {
          name: 'TwoOutFromHstring',
          vtableIndex: 9,
          signature: new DynWinRtMethodSig()
            .addIn(DynWinRtType.hstring())
            .addOut(DynWinRtType.i32())
            .addOut(DynWinRtType.boolType()),
        },
        {
          name: 'TwoOutFromI32',
          vtableIndex: 10,
          signature: new DynWinRtMethodSig()
            .addIn(DynWinRtType.i32())
            .addOut(DynWinRtType.hstring())
            .addOut(DynWinRtType.boolType()),
        },
        {
          name: 'ThrowInvalidArgOnce',
          vtableIndex: 11,
          signature: new DynWinRtMethodSig().addIn(DynWinRtType.i32()).addOut(DynWinRtType.i32()),
        },
      ]),
    ],
    (_ifaceIndex: number, vtableIndex: number, args: DynWinRtValue[]) => {
      if (vtableIndex === 6) {
        pendingReleaseArg?.release()
        return [DynWinRtValue.hstring(`seen:${args[0].toString()}`)]
      }
      if (vtableIndex === 7) {
        pendingReleaseArg?.release()
        return [DynWinRtValue.boolValue(sameWinrtObject(args[0], uriA))]
      }
      if (vtableIndex === 8) {
        pendingReleaseArg?.release()
        t.true(sameWinrtObject(args[0], uriA))
        return []
      }
      if (vtableIndex === 9) {
        twoOutHstringCalls += 1
        return [DynWinRtValue.i32(args[0].toString().length), DynWinRtValue.boolValue(true)]
      }
      if (vtableIndex === 10) {
        twoOutI32Calls += 1
        return [DynWinRtValue.hstring(`n=${args[0].toNumber()}`), DynWinRtValue.boolValue(true)]
      }
      if (vtableIndex === 11) {
        invalidArgCalls += 1
        const err = new Error('invoke_single requires a method with at most one output parameter') as Error & {
          hresult?: number
        }
        err.hresult = -2147024809
        throw err
      }
      return []
    },
    'DynWinRT.Tests.ReentryAndMultiOut',
  )
  t.teardown(() => reentryImpl.dispose())
  const reentryRoot = own(t, reentryImpl.toValue())
  const reentryView = own(t, reentryRoot.cast(reentryIid))
  const reentryIface = DynWinRtType.registerInterface('IReentryAndMultiOutTest', reentryIid)
    .addMethod(
      'EchoStringReentry',
      new DynWinRtMethodSig().addIn(DynWinRtType.hstring()).addOut(DynWinRtType.hstring()),
    )
    .addMethod(
      'CheckObjReentry',
      new DynWinRtMethodSig().addIn(DynWinRtType.interface(uriIid)).addOut(DynWinRtType.boolType()),
    )
    .addMethod('SetObjReentry', new DynWinRtMethodSig().addIn(DynWinRtType.interface(uriIid)))
    .addMethod(
      'TwoOutFromHstring',
      new DynWinRtMethodSig()
        .addIn(DynWinRtType.hstring())
        .addOut(DynWinRtType.i32())
        .addOut(DynWinRtType.boolType()),
    )
    .addMethod(
      'TwoOutFromI32',
      new DynWinRtMethodSig()
        .addIn(DynWinRtType.i32())
        .addOut(DynWinRtType.hstring())
        .addOut(DynWinRtType.boolType()),
    )
    .addMethod(
      'ThrowInvalidArgOnce',
      new DynWinRtMethodSig().addIn(DynWinRtType.i32()).addOut(DynWinRtType.i32()),
    )

  // Reentrant release of single HSTRING arg passed to invoke().
  const strArg = DynWinRtValue.hstring('reentrant-payload-🚀')
  pendingReleaseArg = strArg
  t.is(own(t, reentryIface.method(6).invoke(reentryView, [strArg])).toString(), 'seen:reentrant-payload-🚀')
  pendingReleaseArg = null

  // Reentrant release of single Object arg across invoke(), invokeObj(), invokeObjToBool(), and setObj().
  for (const call of [
    (arg: DynWinRtValue) => t.true(own(t, reentryIface.method(7).invoke(reentryView, [arg])).toBool()),
    (arg: DynWinRtValue) => t.true(own(t, reentryIface.method(7).invokeObj(reentryView, arg)).toBool()),
    (arg: DynWinRtValue) => t.true(reentryIface.method(7).invokeObjToBool(reentryView, arg)),
    (arg: DynWinRtValue) => reentryIface.method(8).setObj(reentryView, arg),
  ]) {
    const objArg = uriA.cast(uriIid)
    pendingReleaseArg = objArg
    call(objArg)
    pendingReleaseArg = null
    t.throws(() => call(objArg), { message: /released/ })
  }

  // Two-output signatures work across invoke(), invokeHstring(), and invokeI32() with single native call.
  t.is(
    own(t, reentryIface.method(9).invoke(reentryView, [own(t, DynWinRtValue.hstring('hello'))])).toNumber(),
    5,
  )
  t.is(twoOutHstringCalls, 1)
  t.is(own(t, reentryIface.method(9).invokeHstring(reentryView, 'world!')).toNumber(), 6)
  t.is(twoOutHstringCalls, 2)
  t.is(
    own(t, reentryIface.method(10).invoke(reentryView, [own(t, DynWinRtValue.i32(42))])).toString(),
    'n=42',
  )
  t.is(twoOutI32Calls, 1)
  t.is(own(t, reentryIface.method(10).invokeI32(reentryView, 99)).toString(), 'n=99')
  t.is(twoOutI32Calls, 2)

  // A 1-output method returning E_INVALIDARG must NOT be retried.
  t.throws(() => reentryIface.method(11).invoke(reentryView, [own(t, DynWinRtValue.i32(7))]))
  t.is(invalidArgCalls, 1)

  // Reentrant receiver.release() on the sole COM reference across IMemoryBuffer::CreateReference
  // (getObj, invoke, invokeAll) and regular fast getters/setters/nested calls must neither UAF
  // nor alias &mut DynWinRTValue.
  const mbFactoryIid = WinGuid.parse('fbc4dd2b-245b-11e4-af98-689423260cf8')
  const iMemoryBufferIid = WinGuid.parse('fbc4dd2a-245b-11e4-af98-689423260cf8')
  const iMemRefIid = WinGuid.parse('fbc4dd29-245b-11e4-af98-689423260cf8')
  const closableIid = WinGuid.parse('30d5a829-7fa4-4026-83bb-d75bae4ea99e')
  const createMb = DynWinRtType.registerInterface('IMemoryBufferFactoryFastP2Test', mbFactoryIid)
    .addMethod('Create', new DynWinRtMethodSig().addIn(DynWinRtType.u32()).addOut(DynWinRtType.object()))
    .method(6)
  const createRef = DynWinRtType.registerInterface('IMemoryBufferFastP2Test', iMemoryBufferIid)
    .addMethod('CreateReference', new DynWinRtMethodSig().addOut(DynWinRtType.interface(iMemRefIid)))
    .method(6)
  const closableClose = DynWinRtType.registerInterface('IClosableFastP2Test', closableIid)
    .addMethod('Close', new DynWinRtMethodSig())
    .method(6)
  const mbFactory = own(t, own(t, DynWinRtValue.activationFactory('Windows.Foundation.MemoryBuffer')).cast(mbFactoryIid))
  const backingMb = own(t, createMb.invokeU32(mbFactory, 8))
  const backingMbClosable = own(t, backingMb.cast(closableIid))

  for (const mode of ['getObj', 'invoke', 'invokeAll'] as const) {
    let view: DynWinRtValue | null = null
    let sawReleasedInsideCallback = false
    let reentrantCallRejected = false
    const mbImpl = DynWinRtImplementation.create(
      [
        DynWinRtInterfacePlan.create('IMemoryBufferReentrantRelease', DynWinRtType.interface(iMemoryBufferIid), [
          {
            name: 'CreateReference',
            vtableIndex: 6,
            signature: new DynWinRtMethodSig().addOut(DynWinRtType.interface(iMemRefIid)),
          },
        ]),
      ],
      () => {
        view!.release()
        sawReleasedInsideCallback = view!.isNull()
        try {
          createRef.getObj(view!)
        } catch {
          reentrantCallRejected = true
        }
        return [createRef.getObj(backingMb)]
      },
      `DynWinRT.Tests.ReentrantMemoryBuffer.${mode}`,
    )
    t.teardown(() => mbImpl.dispose())
    const root = mbImpl.toValue()
    view = root.cast(iMemoryBufferIid)
    // Drop root and owner ref so `view` holds the sole COM reference (strong_count === 1).
    root.release()
    mbImpl.release()

    const returnedRef =
      mode === 'getObj'
        ? own(t, createRef.getObj(view))
        : mode === 'invoke'
          ? own(t, createRef.invoke(view, []))
          : own(t, createRef.invokeAll(view, [])[0])
    t.true(sawReleasedInsideCallback, `${mode}: view must appear logically released immediately`)
    t.true(reentrantCallRejected, `${mode}: reentrant call on released view must fail closed`)
    t.true(view.isNull(), `${mode}: view must remain null after deferred release`)
    t.throws(() => sameWinrtObject(view, returnedRef), { message: /released/ })
    t.throws(() => createRef.getObj(view), { message: /not an Object/ })
    t.false(returnedRef.isNull(), `${mode}: returned IMemoryBufferReference must be valid`)
    returnedRef.withByteView((bytes) => {
      t.is(bytes.byteLength, 8)
    })
    const refClosable = own(t, returnedRef.cast(closableIid))
    closableClose.invoke(refClosable, [])
  }
  closableClose.invoke(backingMbClosable, [])

  // Reentrant receiver.release() during fast getters, setters, raw getters, and nested calls.
  const recvReleaseIid = WinGuid.parse('a7b2c3d4-e5f6-4a12-9b34-567890abcdef')
  const recvReleaseIface = DynWinRtType.registerInterface('IReceiverReentrantReleaseTest', recvReleaseIid)
    .addMethod('get_Num', new DynWinRtMethodSig().addOut(DynWinRtType.i32()))
    .addMethod('get_Text', new DynWinRtMethodSig().addOut(DynWinRtType.hstring()))
    .addMethod('put_Num', new DynWinRtMethodSig().addIn(DynWinRtType.i32()))
    .addMethod('put_Text', new DynWinRtMethodSig().addIn(DynWinRtType.hstring()))
    .addMethod('get_Nested', new DynWinRtMethodSig().addOut(DynWinRtType.i32()))

  for (const op of ['getI32', 'getString', 'rawGetI32', 'rawGetString', 'setI32', 'setHstring', 'nested'] as const) {
    let view: DynWinRtValue | null = null
    let lastNum = 0
    let lastText = ''
    const implObj = DynWinRtImplementation.create(
      [
        DynWinRtInterfacePlan.create('IReceiverReentrantReleaseTest', DynWinRtType.interface(recvReleaseIid), [
          { name: 'get_Num', vtableIndex: 6, signature: new DynWinRtMethodSig().addOut(DynWinRtType.i32()) },
          { name: 'get_Text', vtableIndex: 7, signature: new DynWinRtMethodSig().addOut(DynWinRtType.hstring()) },
          { name: 'put_Num', vtableIndex: 8, signature: new DynWinRtMethodSig().addIn(DynWinRtType.i32()) },
          { name: 'put_Text', vtableIndex: 9, signature: new DynWinRtMethodSig().addIn(DynWinRtType.hstring()) },
          { name: 'get_Nested', vtableIndex: 10, signature: new DynWinRtMethodSig().addOut(DynWinRtType.i32()) },
        ]),
      ],
      (_ifaceIndex: number, vtableIndex: number, args: DynWinRtValue[]) => {
        if (vtableIndex === 10) {
          const inner = recvReleaseIface.method(7).getString(view!)
          t.is(inner, 'released-inner')
          t.true(view!.isNull())
          return [DynWinRtValue.i32(77)]
        }
        view!.release()
        t.true(view!.isNull())
        if (vtableIndex === 6) return [DynWinRtValue.i32(123)]
        if (vtableIndex === 7) return [DynWinRtValue.hstring(op === 'nested' ? 'released-inner' : 'released-ok')]
        if (vtableIndex === 8) {
          lastNum = args[0].toNumber()
          return []
        }
        if (vtableIndex === 9) {
          lastText = args[0].toString()
          return []
        }
        return []
      },
      `DynWinRT.Tests.ReceiverReentrant.${op}`,
    )
    t.teardown(() => implObj.dispose())
    const root = implObj.toValue()
    view = root.cast(recvReleaseIid)
    root.release()
    implObj.release()

    if (op === 'getI32') {
      t.is(recvReleaseIface.method(6).getI32(view), 123)
    } else if (op === 'getString') {
      t.is(recvReleaseIface.method(7).getString(view), 'released-ok')
    } else if (op === 'rawGetI32') {
      t.is(rawGetI32(recvReleaseIface.method(6), view), 123)
    } else if (op === 'rawGetString') {
      t.is(rawGetString(recvReleaseIface.method(7), view), 'released-ok')
    } else if (op === 'setI32') {
      recvReleaseIface.method(8).setI32(view, 456)
      t.is(lastNum, 456)
    } else if (op === 'setHstring') {
      recvReleaseIface.method(9).setHstring(view, 'hello-reentrant')
      t.is(lastText, 'hello-reentrant')
    } else if (op === 'nested') {
      t.is(recvReleaseIface.method(10).getI32(view), 77)
    }
    t.true(view.isNull())
    t.throws(() => recvReleaseIface.method(6).getI32(view), { message: /not an Object/ })
  }

  // MemoryBuffer.CreateReference preserves attach_memory_buffer_parent across getObjOnIid and invoke.
  const mb = own(t, createMb.invokeU32(mbFactory, 16))
  const mbClosable = own(t, mb.cast(closableIid))
  const refViaOnIid = own(t, createRef.getObjOnIid(mbClosable, iMemoryBufferIid))
  const refClosable = own(t, refViaOnIid.cast(closableIid))
  refViaOnIid.withByteView((view) => {
    t.is(view.byteLength, 16)
    t.throws(() => closableClose.invoke(mbClosable, []), {
      message: /active|in use|memory buffer/i,
    })
  })
  closableClose.invoke(refClosable, [])
  closableClose.invoke(mbClosable, [])

  // Strict declaration checks (positive and @ts-expect-error negative).
  const typecheck = () => {
    const u32Res: number = getU32.getU32(pvU32)
    const i64Res: bigint = getI64.getI64(pvI64)
    const u64Res: bigint = getU64.getU64(pvU64)
    const f32Res: number = getF32.getF32(pvF32)
    const f64Res: number = getF64.getF64(pvF64)
    const strOnIid: string = uriAbsCanon.getStringOnIid(uriA, uriCanonIid)
    const boolRes: boolean = uriEquals.invokeObjToBool(uriA, uriB)
    // @ts-expect-error getI64 returns bigint, not number
    const badI64: number = getI64.getI64(pvI64)
    // @ts-expect-error getU64 returns bigint, not number
    const badU64: number = getU64.getU64(pvU64)
    // @ts-expect-error getStringOnIid requires a WinGuid, not a string
    uriAbsCanon.getStringOnIid(uriA, '758d9661-221c-480f-a339-50656673f46f')
    // @ts-expect-error setI64 rejects strings
    customIface.method(6).setI64(customView, '42')
    // @ts-expect-error invokeU32 requires number, not string
    createU32.invokeU32(pvStatics, '42')
    // @ts-expect-error invokeBool requires boolean, not number
    createBool.invokeBool(pvStatics, 1)
    // @ts-expect-error invokeObjToBool returns boolean, not number
    const badBool: number = uriEquals.invokeObjToBool(uriA, uriB)
    return [u32Res, i64Res, u64Res, f32Res, f64Res, strOnIid, boolRes, badI64, badU64, badBool]
  }
  t.is(typeof typecheck, 'function')
})

test('lossless UTF-16 lone surrogates and embedded NUL round-trip across PropertyValue, string arrays, and IVector<String>', (t) => {
  const highSurrogate = '🚀'.slice(0, 1)
  const lowSurrogate = '\udc00'
  const mixed = `a\0${highSurrogate}b\0${lowSurrogate}🚀`
  const longLone = 'x'.repeat(270) + highSurrogate + '\0' + lowSurrogate + 'y'.repeat(50)
  const samples = [highSurrogate, lowSurrogate, mixed, longLone, '', '\0']

  t.is(highSurrogate.charCodeAt(0), 0xd83d)
  t.is(lowSurrogate.charCodeAt(0), 0xdc00)

  // 1. DynWinRtArray.fromStringValues / toStringVec
  const arr = DynWinRtArray.fromStringValues(samples)
  const roundTrippedVec = arr.toStringVec()
  t.deepEqual(roundTrippedVec, samples)
  t.is(roundTrippedVec[0].charCodeAt(0), 0xd83d)
  t.is(roundTrippedVec[1].charCodeAt(0), 0xdc00)
  t.throws(() => DynWinRtArray.fromStringValues([42 as unknown as string]), { instanceOf: TypeError })

  // 2. toWinrtObject / unboxObject / DynWinRtValue.unbox() for PropertyType.String & PropertyType.StringArray
  for (const sample of samples) {
    const autoBoxed = own(t, toWinrtObject(sample))
    t.is(unboxObject(autoBoxed), sample)
    t.is(autoBoxed.unbox(), sample)
    const preserved = autoBoxed.unbox({ preserveType: true })
    t.is(preserved, sample)

    const explicitBoxed = own(t, toWinrtObject(sample, PropertyType.String))
    t.is(unboxObject(explicitBoxed), sample)
    t.is(explicitBoxed.unbox(), sample)
  }

  const autoBoxedArray = own(t, toWinrtObject(samples))
  t.deepEqual(unboxObject(autoBoxedArray), samples)
  t.deepEqual(autoBoxedArray.unbox(), samples)
  const preservedArray = autoBoxedArray.unbox({ preserveType: true })
  t.true(isTypedPropertyValue(preservedArray))
  t.is((preservedArray as WinRtPropertyValue<string[]>).propertyType, PropertyType.StringArray)
  t.deepEqual((preservedArray as WinRtPropertyValue<string[]>).value, samples)
  const reboxedArray = own(t, toWinrtObject(preservedArray as WinRtPropertyValue<string[]>))
  t.deepEqual(reboxedArray.unbox(), samples)

  const explicitBoxedArray = own(t, toWinrtObject(samples, PropertyType.StringArray))
  t.deepEqual(unboxObject(explicitBoxedArray), samples)
  t.deepEqual(explicitBoxedArray.unbox(), samples)

  const inspectableArray = own(
    t,
    toWinrtObject([highSurrogate, [lowSurrogate, mixed]], PropertyType.InspectableArray),
  )
  t.deepEqual(inspectableArray.unbox(), [highSurrogate, [lowSurrogate, mixed]])

  // 3. IVector<String>: getAt, getMany, replaceAll
  const ivectorPiid = WinGuid.parse('913337e9-11a1-4345-a3a2-4e7f956e222d')
  const hstr = DynWinRtType.hstring()
  const vecIid = DynWinRtType.parameterized(ivectorPiid, [hstr]).iid()
  const getAt = new DynWinRtMethodSig().addIn(DynWinRtType.u32()).addOut(hstr).bindSlot(6)
  const getMany = new DynWinRtMethodSig()
    .addIn(DynWinRtType.u32())
    .addOutFill(DynWinRtType.arrayType(hstr))
    .addOut(DynWinRtType.u32())
    .bindSlot(16)
  const replaceAll = new DynWinRtMethodSig().addIn(DynWinRtType.arrayType(hstr)).bindSlot(17)

  const initialValues = samples.map((s) => own(t, DynWinRtValue.hstring(s)))
  const rawVec = own(t, DynWinRtValue.createVector(initialValues, hstr))
  const vecView = own(t, rawVec.cast(vecIid))

  for (let i = 0; i < samples.length; i++) {
    t.is(own(t, getAt.invokeU32(vecView, i)).toString(), samples[i])
  }

  const fillBuf = own(t, DynWinRtArray.fromStringValues(Array(samples.length).fill('')).toValue())
  const [filledArr, count] = getMany.invokeAll(vecView, [own(t, DynWinRtValue.u32(0)), fillBuf])
  t.teardown(() => {
    filledArr.release()
    count.release()
  })
  t.is(count.toNumber(), samples.length)
  t.deepEqual(filledArr.asArray().toStringVec(), samples)

  const replacement = [lowSurrogate, highSurrogate, `${lowSurrogate}\0${highSurrogate}`]
  const replaceBuf = own(t, DynWinRtArray.fromStringValues(replacement).toValue())
  replaceAll.invoke(vecView, [replaceBuf])
  for (let i = 0; i < replacement.length; i++) {
    t.is(own(t, getAt.invokeU32(vecView, i)).toString(), replacement[i])
  }
  const fillBuf2 = own(t, DynWinRtArray.fromStringValues(Array(replacement.length).fill('')).toValue())
  const [filledArr2, count2] = getMany.invokeAll(vecView, [own(t, DynWinRtValue.u32(0)), fillBuf2])
  t.teardown(() => {
    filledArr2.release()
    count2.release()
  })
  t.is(count2.toNumber(), replacement.length)
  t.deepEqual(filledArr2.asArray().toStringVec(), replacement)
})