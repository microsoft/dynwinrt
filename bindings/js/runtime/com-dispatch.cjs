// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

'use strict'

const {
  DynCom, DynComDispatchParams, DynComMethodSig, DynComSafeArray, DynComVariant, DynWinRtValue, WinGuid, inspectError,
} = require('./index.js')

const IID = WinGuid.parse('00020400-0000-0000-c000-000000000046')
const IID_NULL = WinGuid.parse('00000000-0000-0000-0000-000000000000')
const METHOD = 1
const GET = 2
const PUT = 4
const PUT_REF = 8
const DISPID_PROPERTYPUT = -3

let dispatch
function method(slot) {
  dispatch ??= DynCom.registerIUnknownInterface('Windows.Win32.System.Com.IDispatch', IID)
    .addMethodAt(5, 'GetIDsOfNames', new DynComMethodSig()
      .addIn(DynCom.pointerType()).addInputStringArray(true, 2)
      .addIn(DynCom.u32Type()).addIn(DynCom.u32Type())
      .addCallerOutputBuffer(DynCom.i32Type(), 2, undefined, false, false))
    .addMethodAt(6, 'Invoke', new DynComMethodSig()
      .addIn(DynCom.i32Type()).addIn(DynCom.pointerType()).addIn(DynCom.u32Type())
      .addIn(DynCom.u16Type()).addIn(DynCom.dispatchParamsType())
      .addOptionalOut(DynCom.variantType()).addOptionalOut(DynCom.excepInfoType())
      .addOptionalOut(DynCom.u32Type()).captureDispatchInvokeHresult())
  return dispatch.method(slot)
}

function source(value) {
  const obj = value instanceof DynWinRtValue ? value : value?._obj
  if (!(obj instanceof DynWinRtValue)) throw new TypeError('Expected a managed COM value or generated interface')
  return obj
}

function box(value) {
  if (value == null) return DynComVariant.empty()
  if (typeof value === 'boolean') return DynComVariant.bool(value)
  if (typeof value === 'number') {
    return Number.isInteger(value) && value >= -2147483648 && value <= 2147483647
      ? DynComVariant.i32(value) : DynComVariant.f64(value)
  }
  if (typeof value === 'string') return DynComVariant.bstr(value)
  if (value instanceof DynComSafeArray) return DynComVariant.safeArray(value)
  return DynComVariant.unknown(source(value))
}

function withTemporaries(run) {
  const owned = []
  const errors = []
  function release(value) {
    try {
      value.release()
    } catch (error) {
      errors.push(error)
    }
  }
  let result
  let succeeded = false
  let primary
  try {
    result = run(value => {
      if (value != null) owned.push(value)
      return value
    })
    succeeded = true
    return result
  } catch (error) {
    primary = error
    throw error
  } finally {
    for (let i = owned.length - 1; i >= 0; i--) release(owned[i])
    if (errors.length && succeeded) {
      // Ownership transfers only when the caller actually receives the result.
      if (result instanceof DynComVariant) release(result)
      throw new AggregateError(errors, 'IDispatch cleanup failed')
    }
    if (errors.length && primary instanceof Error && Object.isExtensible(primary)) primary.cleanupErrors = errors
  }
}

function invokeError(call, own) {
  const raw = own(call.takeExcepInfo())
  const info = raw == null ? null : own(DynCom.takeExcepInfo(raw))
  const { code: dynwinrtCode, ...fields } = inspectError(call.hresult, undefined, 'com')
  const error = new Error(`IDispatch::Invoke failed with HRESULT ${fields.hresultHex}${info?.description ? `: ${info.description}` : ''}`)
  Object.assign(error, fields, { dynwinrtCode })
  if (info) {
    const { code, source, description, helpFile, helpContext, scode } = info
    error.excepInfo = { code, source, description, helpFile, helpContext, scode }
  }
  if (call.argErr != null) error.argErr = call.argErr
  if (call.finalizationError != null) error.cause = new Error(call.finalizationError)
  return error
}

class DynComDispatch {
  #obj

  constructor(value) {
    this.#obj = (value instanceof DynComDispatch ? value.#obj : source(value)).cast(IID)
    try {
      DynCom.bindComObject(this.#obj)
    } catch (error) {
      this.#obj.release()
      throw error
    }
  }

  release() { this.#obj.release() }
  dispose() { this.release() }
  close() { this.release() }
  [Symbol.dispose ?? Symbol.for('nodejs.dispose')]() { this.release() }

  getDispId(name) {
    if (typeof name !== 'string' || name.includes('\0')) throw new TypeError('Expected a member name without NUL')
    return withTemporaries(own => {
      const names = own(DynCom.wideStringArray([name]))
      const output = own(DynCom.callerOutputArray(DynCom.i32Type(), DynCom.bufferCount(names)))
      const result = own(method(5).invoke(this.#obj, [
        own(DynCom.iidPointer(IID_NULL)), names, own(DynCom.u32(0)), output,
      ]))
      return DynCom.takeI32Array(result)[0]
    })
  }

  #invoke(name, flags, args) {
    const id = this.getDispId(name)
    const writing = flags === PUT || flags === PUT_REF
    return withTemporaries(own => {
      const variants = args.map(value => {
        if (value instanceof DynComVariant) return value
        return own(value instanceof DynComDispatch ? DynComVariant.dispatch(value.#obj) : box(value))
      })
      const params = own(new DynComDispatchParams(variants, writing ? [DISPID_PROPERTYPUT] : []))
      const call = own(method(6).invokeDispatch(this.#obj, [
        own(DynCom.i32(id)), own(DynCom.iidPointer(IID_NULL)), own(DynCom.u32(0)), own(DynCom.u16(flags)),
        own(DynCom.dispatchParams(params)), own(DynCom.boolValue(!writing)),
        own(DynCom.boolValue(true)), own(DynCom.boolValue(true)),
      ]))
      if (call.hresult < 0) throw invokeError(call, own)
      if (writing) return
      const raw = own(call.takeResult())
      return raw == null ? null : DynCom.takeVariant(raw)
    })
  }

  call(name, ...args) { return this.#invoke(name, METHOD, args) }
  get(name, ...args) { return this.#invoke(name, GET, args) }
  // DISPPARAMS reverses natural order, putting the named value first.
  put(name, value, ...indexArgs) { this.#invoke(name, PUT, [...indexArgs, value]) }
  putRef(name, value, ...indexArgs) { this.#invoke(name, PUT_REF, [...indexArgs, value]) }
}

module.exports = { DynComDispatch }
