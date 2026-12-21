// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.
'use strict'

const {
  DynWinRtType,
  DynWinRtValue,
  WinGuid,
  toWinrtObject,
  toWinrtObjectWithOwnership: toWinrtObjectWithOwnershipNative,
  unboxObject,
  withByteView: withByteViewNative,
} = require('./index.js')

const BOX_WITH_OWNERSHIP = Symbol.for('dynwinrt.toWinrtObjectWithOwnership')
if (
  typeof toWinrtObject === 'function' &&
  typeof toWinrtObjectWithOwnershipNative === 'function' &&
  typeof toWinrtObject[BOX_WITH_OWNERSHIP] !== 'function'
) {
  Object.defineProperty(toWinrtObject, BOX_WITH_OWNERSHIP, {
    value: toWinrtObjectWithOwnershipNative,
    writable: false,
    enumerable: false,
    configurable: true,
  })
}

if (typeof DynWinRtValue?.prototype?.withByteView !== 'function') {
  Object.defineProperty(DynWinRtValue.prototype, 'withByteView', {
    value: function withByteView(callback) {
      return withByteViewNative(this, callback)
    },
    writable: true,
    configurable: true,
  })
}

if (typeof DynWinRtValue?.prototype?.unbox !== 'function') {
  Object.defineProperty(DynWinRtValue.prototype, 'unbox', {
    value: function unbox(options) {
      return unboxObject(this, options)
    },
    writable: true,
    configurable: true,
  })
}

const PROPERTY_VALUE_BRAND = Symbol.for('dynwinrt.propertyValue')
const UNSUPPORTED_PROPERTY_TYPE = Symbol.for('dynwinrt.unsupportedPropertyType')

// ======================================================================
// Windows.Foundation.AsyncStatus
// ======================================================================

const AsyncStatus = Object.freeze({
  Started: 0,
  Completed: 1,
  Canceled: 2,
  Error: 3,
})

// ======================================================================
// Windows.Foundation.PropertyType
// ======================================================================

const PropertyType = Object.freeze({
  Empty: 0,
  UInt8: 1,
  Int16: 2,
  UInt16: 3,
  Int32: 4,
  UInt32: 5,
  Int64: 6,
  UInt64: 7,
  Single: 8,
  Double: 9,
  Char16: 10,
  Boolean: 11,
  String: 12,
  Inspectable: 13,
  DateTime: 14,
  TimeSpan: 15,
  Guid: 16,
  Point: 17,
  Size: 18,
  Rect: 19,
  OtherType: 20,
  UInt8Array: 1025,
  Int16Array: 1026,
  UInt16Array: 1027,
  Int32Array: 1028,
  UInt32Array: 1029,
  Int64Array: 1030,
  UInt64Array: 1031,
  SingleArray: 1032,
  DoubleArray: 1033,
  Char16Array: 1034,
  BooleanArray: 1035,
  StringArray: 1036,
  InspectableArray: 1037,
  DateTimeArray: 1038,
  TimeSpanArray: 1039,
  GuidArray: 1040,
  PointArray: 1041,
  SizeArray: 1042,
  RectArray: 1043,
  OtherTypeArray: 1044,
})

const BOXABLE_PROPERTY_TYPES = new Set([
  PropertyType.UInt8,
  PropertyType.Int16,
  PropertyType.UInt16,
  PropertyType.Int32,
  PropertyType.UInt32,
  PropertyType.Int64,
  PropertyType.UInt64,
  PropertyType.Single,
  PropertyType.Double,
  PropertyType.Char16,
  PropertyType.Boolean,
  PropertyType.String,
  PropertyType.Guid,
  PropertyType.DateTime,
  PropertyType.TimeSpan,
  PropertyType.Point,
  PropertyType.Size,
  PropertyType.Rect,
  PropertyType.UInt8Array,
  PropertyType.Int16Array,
  PropertyType.UInt16Array,
  PropertyType.Int32Array,
  PropertyType.UInt32Array,
  PropertyType.Int64Array,
  PropertyType.UInt64Array,
  PropertyType.SingleArray,
  PropertyType.DoubleArray,
  PropertyType.Char16Array,
  PropertyType.BooleanArray,
  PropertyType.StringArray,
  PropertyType.InspectableArray,
  PropertyType.DateTimeArray,
  PropertyType.TimeSpanArray,
  PropertyType.GuidArray,
  PropertyType.PointArray,
  PropertyType.SizeArray,
  PropertyType.RectArray,
])

class WinRtPropertyValue {
  constructor(propertyType, value) {
    if (typeof propertyType !== 'number' || !BOXABLE_PROPERTY_TYPES.has(propertyType)) {
      throw new TypeError(
        `WinRtPropertyValue requires a boxable PropertyType member, received ${String(propertyType)}`,
      )
    }
    this[PROPERTY_VALUE_BRAND] = true
    this.propertyType = propertyType
    this.value = value
    Object.freeze(this)
  }

  static [Symbol.hasInstance](candidate) {
    return Boolean(candidate && typeof candidate === 'object' && candidate[PROPERTY_VALUE_BRAND] === true)
  }
}

function typedPropertyValue(propertyType, value) {
  return new WinRtPropertyValue(propertyType, value)
}

function isTypedPropertyValue(value) {
  return value instanceof WinRtPropertyValue
}

// ======================================================================
// DateTime / TimeSpan helpers (B02)
// ======================================================================

const WINRT_TICKS_PER_MILLISECOND = 10_000n
const WINRT_TICKS_PER_SECOND = 10_000_000n
const WINRT_EPOCH_OFFSET_TICKS = 116_444_736_000_000_000n

const I64_MIN = -(1n << 63n)
const I64_MAX = (1n << 63n) - 1n

function assertI64Ticks(ticks, context) {
  if (typeof ticks !== 'bigint') {
    throw new TypeError(`${context}: expected bigint 100ns ticks`)
  }
  if (ticks < I64_MIN || ticks > I64_MAX) {
    throw new RangeError(`${context}: ticks value ${ticks} is outside the signed 64-bit WinRT range`)
  }
  return ticks
}

function extractDateTimeTicks(value, context) {
  if (typeof value === 'bigint') {
    return assertI64Ticks(value, context)
  }
  if (value && typeof value === 'object' && typeof value.universalTime === 'bigint') {
    return assertI64Ticks(value.universalTime, context)
  }
  throw new TypeError(`${context}: expected a WinRtDateTime ({ universalTime: bigint }) or bigint ticks`)
}

function extractTimeSpanTicks(value, context) {
  if (typeof value === 'bigint') {
    return assertI64Ticks(value, context)
  }
  if (value && typeof value === 'object' && typeof value.duration === 'bigint') {
    return assertI64Ticks(value.duration, context)
  }
  throw new TypeError(`${context}: expected a WinRtTimeSpan ({ duration: bigint }) or bigint ticks`)
}

function dateToWinrtDateTime(value) {
  let ms
  if (value instanceof Date) {
    ms = value.getTime()
  } else if (typeof value === 'number') {
    ms = value
  } else {
    throw new TypeError('dateToWinrtDateTime: expected a Date or Unix epoch milliseconds number')
  }
  if (!Number.isFinite(ms)) {
    throw new RangeError('dateToWinrtDateTime: timestamp must be a finite valid Date or number')
  }
  const ticks = BigInt(Math.trunc(ms)) * WINRT_TICKS_PER_MILLISECOND + WINRT_EPOCH_OFFSET_TICKS
  if (ticks < I64_MIN || ticks > I64_MAX) {
    throw new RangeError('dateToWinrtDateTime: timestamp is outside the signed 64-bit WinRT DateTime range')
  }
  return { universalTime: ticks }
}

function winrtDateTimeToEpochMs(value) {
  const ticks = extractDateTimeTicks(value, 'winrtDateTimeToEpochMs')
  const deltaTicks = ticks - WINRT_EPOCH_OFFSET_TICKS
  return Number(deltaTicks / WINRT_TICKS_PER_MILLISECOND)
}

function winrtDateTimeToDate(value) {
  return new Date(winrtDateTimeToEpochMs(value))
}

function msToWinrtTimeSpan(milliseconds) {
  if (typeof milliseconds !== 'number' || !Number.isFinite(milliseconds)) {
    throw new RangeError('msToWinrtTimeSpan: milliseconds must be a finite number')
  }
  const scaled = Math.round(milliseconds * Number(WINRT_TICKS_PER_MILLISECOND))
  if (!Number.isSafeInteger(scaled)) {
    // Preserve full range for large integer millisecond values beyond 2^53 / 10_000.
    const wholeMs = Math.trunc(milliseconds)
    const fracTicks = Math.round((milliseconds - wholeMs) * Number(WINRT_TICKS_PER_MILLISECOND))
    const ticks = BigInt(wholeMs) * WINRT_TICKS_PER_MILLISECOND + BigInt(fracTicks)
    if (ticks < I64_MIN || ticks > I64_MAX) {
      throw new RangeError('msToWinrtTimeSpan: duration is outside the signed 64-bit WinRT TimeSpan range')
    }
    return { duration: ticks }
  }
  return { duration: BigInt(scaled) }
}

function winrtTimeSpanToMs(value) {
  const ticks = extractTimeSpanTicks(value, 'winrtTimeSpanToMs')
  const wholeMs = ticks / WINRT_TICKS_PER_MILLISECOND
  const remTicks = ticks % WINRT_TICKS_PER_MILLISECOND
  return Number(wholeMs) + Number(remTicks) / Number(WINRT_TICKS_PER_MILLISECOND)
}

// ======================================================================
// Object-valued map views (B17)
// ======================================================================

const IMAP_PIID = '3c2925fe-8519-45c1-aa79-197b6718c1c1'
const IMAP_VIEW_PIID = 'e480ce40-a338-4ada-adcf-272272e48cb9'
const OBJECT_MAPS_DESC =
  'IMap<K, Object> or IMapView<K, Object> with String or Guid keys (such as PropertySet, ValueSet, IPropertySet, or DeviceInformation.properties)'

let cachedObjectMapIids = null

function getObjectMapIids() {
  if (cachedObjectMapIids !== null) return cachedObjectMapIids
  const obj = DynWinRtType.object()
  const keyTypes = [DynWinRtType.hstring(), DynWinRtType.guidType()]
  const mapPiid = WinGuid.parse(IMAP_PIID)
  const viewPiid = WinGuid.parse(IMAP_VIEW_PIID)
  cachedObjectMapIids = {
    IMap: keyTypes.map((k) => DynWinRtType.parameterized(mapPiid, [k, obj]).iid()),
    IMapView: keyTypes.map((k) => DynWinRtType.parameterized(viewPiid, [k, obj]).iid()),
  }
  return cachedObjectMapIids
}

function supportsAnyIid(nativeValue, iids) {
  for (const iid of iids) {
    try {
      const cast = nativeValue.cast(iid)
      cast.release()
      return true
    } catch (error) {
      if (error?.hresult === -2147467262) { // E_NOINTERFACE
        continue
      }
      const msg = error instanceof Error ? error.message : String(error)
      if (msg.includes('0x80004002')) {
        continue
      }
      throw error
    }
  }
  return false
}

function parseViewOptions(options, label) {
  if (options === undefined) return false
  if (options === null || typeof options !== 'object') {
    throw new TypeError(`${label}: options must be an object`)
  }
  if (options.preserveType === undefined) return false
  if (typeof options.preserveType !== 'boolean') {
    throw new TypeError(`${label}: options.preserveType must be a boolean`)
  }
  return options.preserveType
}

function validateObjectMap(mapping, requireMutable, label) {
  if (mapping instanceof DynWinRtValue) {
    throw new TypeError(
      `${label}: requires a generated WinRT map wrapper (${OBJECT_MAPS_DESC}), not a raw DynWinRtValue; project it first (for example with projectAs(value, IMap_String_Object) or IPropertySet.from(value))`,
    )
  }
  if (!mapping || typeof mapping !== 'object' || !(mapping._obj instanceof DynWinRtValue)) {
    throw new TypeError(
      `${label}: requires a generated WinRT map wrapper (${OBJECT_MAPS_DESC})`,
    )
  }
  const readable =
    typeof mapping.get === 'function' &&
    typeof mapping.has === 'function' &&
    typeof mapping.entries === 'function' &&
    typeof mapping.size === 'number'
  if (!readable) {
    throw new TypeError(
      `${label}: object does not expose the generated WinRT map interface (${OBJECT_MAPS_DESC})`,
    )
  }
  const writable =
    typeof mapping.set === 'function' &&
    typeof mapping.delete === 'function' &&
    typeof mapping.clear === 'function'
  if (requireMutable && !writable) {
    throw new TypeError(
      `${label}: requires a mutable map (IMap<K, Object>); use ObjectValueView or objectValueView() for read-only maps`,
    )
  }

  const iids = getObjectMapIids()
  const nativeObj = mapping._obj
  const isObjectMap = writable
    ? supportsAnyIid(nativeObj, iids.IMap)
    : supportsAnyIid(nativeObj, iids.IMapView) || supportsAnyIid(nativeObj, iids.IMap)
  if (!isObjectMap) {
    throw new TypeError(
      `${label}: underlying WinRT object is not a map with Object values; expected ${OBJECT_MAPS_DESC}`,
    )
  }
  return writable
}

// A non-enumerable generated map method routes cleanup to its own lifetime module.
const CONSUME_MAP_VALUE = Symbol.for('dynwinrt.consumeMapValue')
function consumeMapValue(map, rawVal, result) {
  if (!(rawVal instanceof DynWinRtValue)) return
  if (typeof map[CONSUME_MAP_VALUE] === 'function') map[CONSUME_MAP_VALUE](rawVal, result)
  else rawVal.release()
}

function readUnboxedValue(map, rawVal, preserveType) {
  if (rawVal === undefined || rawVal === null) return rawVal
  let unboxed
  try {
    unboxed = unboxObject(rawVal, { preserveType })
  } catch (error) {
    if (error && typeof error === 'object' && Object.hasOwn(error, UNSUPPORTED_PROPERTY_TYPE)) {
      return rawVal
    }
    try {
      consumeMapValue(map, rawVal)
    } catch {}
    throw error
  }
  if (unboxed !== rawVal) consumeMapValue(map, rawVal, unboxed)
  return unboxed
}

class ObjectValueView {
  #map
  #preserveType

  constructor(mapping, options, _skipValidation) {
    const preserveType = parseViewOptions(options, new.target.name)
    if (!_skipValidation) {
      validateObjectMap(mapping, false, new.target.name)
    }
    this.#map = mapping
    this.#preserveType = preserveType
  }

  get raw() {
    return this.#map
  }

  get preserveType() {
    return this.#preserveType
  }

  get size() {
    return this.#map.size
  }

  get length() {
    return this.#map.size
  }

  has(key) {
    return this.#map.has(key)
  }

  hasKey(key) {
    return this.#map.has(key)
  }

  get(key) {
    const rawVal = this.#map.get(key)
    return readUnboxedValue(this.#map, rawVal, this.#preserveType)
  }

  lookup(key) {
    const rawVal = this.#map.lookup(key)
    return readUnboxedValue(this.#map, rawVal, this.#preserveType)
  }

  keys() {
    return this.#map.keys()
  }

  *values() {
    if (typeof this.#map.values === 'function') {
      for (const rawVal of this.#map.values()) {
        yield readUnboxedValue(this.#map, rawVal, this.#preserveType)
      }
      return
    }
    for (const [, rawVal] of this.#map.entries()) {
      yield readUnboxedValue(this.#map, rawVal, this.#preserveType)
    }
  }

  *entries() {
    for (const [key, rawVal] of this.#map.entries()) {
      yield [key, readUnboxedValue(this.#map, rawVal, this.#preserveType)]
    }
  }

  [Symbol.iterator]() {
    return this.entries()
  }

  forEach(callbackfn, thisArg) {
    for (const [key, value] of this.entries()) {
      callbackfn.call(thisArg, value, key, this)
    }
  }
}

class MutableObjectValueView extends ObjectValueView {
  constructor(mapping, options, _skipValidation) {
    const preserveType = parseViewOptions(options, new.target.name)
    if (!_skipValidation) {
      validateObjectMap(mapping, true, new.target.name)
    }
    super(mapping, { preserveType }, true)
  }

  #withBoxed(value, propertyType, fn) {
    const [boxed, owned] =
      propertyType === undefined
        ? toWinrtObjectWithOwnershipNative(value)
        : toWinrtObjectWithOwnershipNative(value, propertyType)
    try {
      return fn(boxed)
    } finally {
      if (owned) {
        boxed.release()
      }
    }
  }

  set(key, value, propertyType) {
    return this.#withBoxed(value, propertyType, (boxed) => {
      this.raw.set(key, boxed)
      return this
    })
  }

  insert(key, value, propertyType) {
    return this.#withBoxed(value, propertyType, (boxed) => this.raw.insert(key, boxed))
  }

  delete(key) {
    return this.raw.delete(key)
  }

  remove(key) {
    this.raw.remove(key)
  }

  clear() {
    this.raw.clear()
  }
}

function objectValueView(mapping, options) {
  const preserveType = parseViewOptions(options, 'objectValueView')
  const writable = validateObjectMap(mapping, false, 'objectValueView')
  if (writable) {
    return new MutableObjectValueView(mapping, { preserveType }, true)
  }
  return new ObjectValueView(mapping, { preserveType }, true)
}

module.exports = {
  AsyncStatus,
  PropertyType,
  WinRtPropertyValue,
  typedPropertyValue,
  isTypedPropertyValue,
  ObjectValueView,
  MutableObjectValueView,
  objectValueView,
  WINRT_TICKS_PER_MILLISECOND,
  WINRT_TICKS_PER_SECOND,
  WINRT_EPOCH_OFFSET_TICKS,
  dateToWinrtDateTime,
  winrtDateTimeToDate,
  winrtDateTimeToEpochMs,
  msToWinrtTimeSpan,
  winrtTimeSpanToMs,
}
