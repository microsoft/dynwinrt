// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared runtime support module emitted as `lifetime.js` and `lifetime.d.ts`.

use super::JavaScriptModuleFormat;

macro_rules! lifetime_cjs_preamble {
    () => {
        "'use strict';\n\
const scopeStorage = (() => {\n\
  try {\n\
    if (typeof require === 'function') {\n\
      const { AsyncLocalStorage } = require('node:async_hooks');\n\
      if (typeof AsyncLocalStorage === 'function') return new AsyncLocalStorage();\n\
    }\n\
  } catch {}\n\
  return null;\n\
})();\n\
const runStorage = (() => {\n\
  try {\n\
    if (typeof require === 'function') {\n\
      const { AsyncLocalStorage } = require('node:async_hooks');\n\
      if (typeof AsyncLocalStorage === 'function') return new AsyncLocalStorage();\n\
    }\n\
  } catch {}\n\
  return null;\n\
})();\n"
    };
}

macro_rules! lifetime_esm_preamble {
    () => {
        "\
import { AsyncLocalStorage, AsyncResource } from 'node:async_hooks';\n\
import { types as utilTypes } from 'node:util';\n\
const scopeStorage = typeof AsyncLocalStorage === 'function' ? new AsyncLocalStorage() : null;\n\
const runStorage = typeof AsyncLocalStorage === 'function' ? new AsyncLocalStorage() : null;\n"
    };
}

macro_rules! lifetime_part1 {
    () => {
        "\
let fallbackScope = null;\n\
let fallbackRun = null;\n\
let activeScopeCount = 0;\n\
const trackedScopes = new WeakMap();\n\
const scopePendingCancelled = new WeakMap();\n\
function getActiveScope() {\n\
  if (activeScopeCount === 0) return null;\n\
  let scope = scopeStorage ? (scopeStorage.getStore() ?? null) : fallbackScope;\n\
  while (scope && scope._closed) scope = scope._parent;\n\
  return scope;\n\
}\n\
function getActiveRun() {\n\
  return runStorage ? (runStorage.getStore() ?? null) : fallbackRun;\n\
}\n\
function setActiveScope(scope) {\n\
  if (scopeStorage) scopeStorage.enterWith(scope);\n\
  else fallbackScope = scope;\n\
}\n\
function runInScope(scope, fn) {\n\
  const target = scope && !scope.disposed && !scope._closed ? scope : null;\n\
  if (scopeStorage) return scopeStorage.run(target, fn);\n\
  const previousScope = fallbackScope;\n\
  fallbackScope = target;\n\
  try { return fn(); }\n\
  finally { fallbackScope = previousScope; }\n\
}\n\
function combineDisposeErrors(bodyError, disposeError) {\n\
  if (typeof SuppressedError === 'function') {\n\
    return new SuppressedError(disposeError, bodyError, 'An error occurred while disposing a projection lifetime scope.');\n\
  }\n\
  return bodyError;\n\
}\n\
function assertSyncCallback(callback, label) {\n\
  if (typeof callback !== 'function') {\n\
    throw new TypeError(`${label}: expected a callback function`);\n\
  }\n\
  const tag = Object.prototype.toString.call(callback);\n\
  if (tag === '[object AsyncFunction]' || tag === '[object AsyncGeneratorFunction]' || tag === '[object GeneratorFunction]') {\n\
    throw new TypeError(`${label}: async/generator handlers are not supported`);\n\
  }\n\
  return callback;\n\
}\n"
    };
}

macro_rules! lifetime_cjs_is_promise {
    () => {
        "\
const isNativePromise = (() => {\n\
  try {\n\
    if (typeof require === 'function') {\n\
      const { types } = require('node:util');\n\
      if (typeof types?.isPromise === 'function') return (v) => types.isPromise(v);\n\
    }\n\
  } catch {}\n\
  return (v) => (typeof Promise === 'function' && v instanceof Promise) || Object.prototype.toString.call(v) === '[object Promise]';\n\
})();\n"
    };
}

macro_rules! lifetime_esm_is_promise {
    () => {
        "\
const isNativePromise = typeof utilTypes?.isPromise === 'function'\n\
  ? (v) => utilTypes.isPromise(v)\n\
  : (v) => (typeof Promise === 'function' && v instanceof Promise) || Object.prototype.toString.call(v) === '[object Promise]';\n"
    };
}

macro_rules! lifetime_part2 {
    () => {
        "\
function observeNativePromise(promise) {\n\
  let ctor;\n\
  try { ctor = promise.constructor; } catch { ctor = undefined; }\n\
  if (ctor === Promise) return promise;\n\
  return new Promise((resolve, reject) => {\n\
    try {\n\
      Promise.prototype.then.call(promise, resolve, reject);\n\
    } catch (speciesError) {\n\
      const ownDesc = Object.getOwnPropertyDescriptor(promise, 'constructor');\n\
      const canShadow = ownDesc ? ownDesc.configurable === true : Object.isExtensible(promise);\n\
      if (!canShadow) {\n\
        reject(speciesError);\n\
        return;\n\
      }\n\
      try {\n\
        Object.defineProperty(promise, 'constructor', {\n\
          value: Promise,\n\
          writable: true,\n\
          enumerable: false,\n\
          configurable: true,\n\
        });\n\
        Promise.prototype.then.call(promise, resolve, reject);\n\
      } catch (fallbackError) {\n\
        reject(fallbackError);\n\
      } finally {\n\
        try {\n\
          if (ownDesc) Object.defineProperty(promise, 'constructor', ownDesc);\n\
          else delete promise.constructor;\n\
        } catch {}\n\
      }\n\
    }\n\
  });\n\
}\n\
function rejectThenableResult(value, label) {\n\
  if (value !== null && (typeof value === 'object' || typeof value === 'function')) {\n\
    if (isNativePromise(value)) {\n\
      try { Promise.prototype.then.call(value, undefined, () => {}); } catch {}\n\
      throw new TypeError(`${label}: handlers must return synchronously, not a Promise/thenable`);\n\
    }\n\
    if (typeof value.then === 'function') {\n\
      throw new TypeError(`${label}: handlers must return synchronously, not a Promise/thenable`);\n\
    }\n\
  }\n\
}\n\
function defineSymbolDispose(ctor, disposeFn, isClose = false) {\n\
  if (typeof Symbol !== 'undefined' && typeof Symbol.dispose === 'symbol') {\n\
    Object.defineProperty(ctor.prototype, Symbol.dispose, {\n\
      value: (!isClose && disposeFn) || function () {\n\
        if (this._obj?.isNull()) return;\n\
        try {\n\
          if (disposeFn) disposeFn.call(this);\n\
          else this.close();\n\
        } catch (error) {\n\
          // Older native builds report the same lease guard as GenericFailure.\n\
          if (error?.code === 'ERR_WINRT_MEMORY_BUFFER_IN_USE' ||\n\
              (error?.code === 'GenericFailure' && error.message?.startsWith('Cannot close a WinRT IMemoryBuffer or IMemoryBufferReference while '))) throw error;\n\
          try { releaseProjected(this); } catch {}\n\
          throw error;\n\
        }\n\
        if (this._obj) releaseProjected(this);\n\
      },\n\
      writable: true,\n\
      enumerable: false,\n\
      configurable: true,\n\
    });\n\
  }\n\
}\n\
function trackProjectedValue(value, typeName) {\n\
  if (activeScopeCount === 0) return value;\n\
  getActiveScope()?._track(value, typeName);\n\
  return value;\n\
}\n\
function withoutProjectedLifetimeScope(fn) {\n\
  if (scopeStorage) return scopeStorage.run(null, fn);\n\
  const previousScope = fallbackScope;\n\
  fallbackScope = null;\n\
  try { return fn(); }\n\
  finally { fallbackScope = previousScope; }\n\
}\n\
function isObjectLike(value) {\n\
  return value !== null && (typeof value === 'object' || typeof value === 'function');\n\
}\n\
const _typedArrayTag = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(Uint8Array.prototype), Symbol.toStringTag).get;\n\
function isTypedArray(value, tag) {\n\
  return ArrayBuffer.isView(value) && _typedArrayTag.call(value) === tag;\n\
}\n\
function removeTracking(scope, value) {\n\
  const scopes = trackedScopes.get(value);\n\
  if (!scopes) return;\n\
  scopes.delete(scope);\n\
  if (scopes.size === 0) trackedScopes.delete(value);\n\
}\n\
function untrackProjectedValue(value) {\n\
  const scopes = trackedScopes.get(value);\n\
  if (!scopes) return;\n\
  for (const scope of [...scopes]) scope._untrack(value);\n\
}\n\
function castProjectedValueOwned(value, iid, typeName) {\n\
  let projected;\n\
  try { projected = value.cast(iid); }\n\
  catch (error) {\n\
    try { value.release(); untrackProjectedValue(value); } catch {}\n\
    throw error;\n\
  }\n\
  if (projected !== value) {\n\
    try { value.release(); untrackProjectedValue(value); }\n\
    catch (error) {\n\
      try { projected.release(); } catch {}\n\
      throw error;\n\
    }\n\
  }\n\
  return trackProjectedValue(projected, typeName);\n\
}\n\
function castProjectedValueBorrowed(value, iid, typeName) {\n\
  return trackProjectedValue(value.cast(iid), typeName);\n\
}\n\
const castProjectedValue = castProjectedValueOwned;\n\
function withTemporaryCast(obj, iid, fn) {\n\
  const target = obj.cast(iid);\n\
  try { return fn(target); }\n\
  finally { target.release(); }\n\
}\n\
function installInterfaceMixin(proto, ...sources) {\n\
  for (const source of sources) {\n\
    for (const key of Reflect.ownKeys(source)) {\n\
      if (key === 'constructor' || Object.prototype.hasOwnProperty.call(proto, key)) continue;\n\
      Object.defineProperty(proto, key, Object.getOwnPropertyDescriptor(source, key));\n\
    }\n\
  }\n\
}\n\
let _fullMethodHandleProto = null;\n\
function _hasFullMethodHandleApi(method) {\n\
  return typeof method.getString === 'function'\n\
    && typeof method.getI32 === 'function'\n\
    && typeof method.getU32 === 'function'\n\
    && typeof method.getI64 === 'function'\n\
    && typeof method.getU64 === 'function'\n\
    && typeof method.getF32 === 'function'\n\
    && typeof method.getF64 === 'function'\n\
    && typeof method.getBool === 'function'\n\
    && typeof method.getObj === 'function'\n\
    && typeof method.getStringOnIid === 'function'\n\
    && typeof method.getI32OnIid === 'function'\n\
    && typeof method.getBoolOnIid === 'function'\n\
    && typeof method.getU32OnIid === 'function'\n\
    && typeof method.getF64OnIid === 'function'\n\
    && typeof method.getObjOnIid === 'function'\n\
    && typeof method.setHstring === 'function'\n\
    && typeof method.setBool === 'function'\n\
    && typeof method.setI32 === 'function'\n\
    && typeof method.setU32 === 'function'\n\
    && typeof method.setI64 === 'function'\n\
    && typeof method.setU64 === 'function'\n\
    && typeof method.setF32 === 'function'\n\
    && typeof method.setF64 === 'function'\n\
    && typeof method.setObj === 'function'\n\
    && typeof method.invokeHstring === 'function'\n\
    && typeof method.invokeHstringToString === 'function'\n\
    && typeof method.invoke2Hstring === 'function'\n\
    && typeof method.invokeI32 === 'function'\n\
    && typeof method.invokeU32 === 'function'\n\
    && typeof method.invokeF64 === 'function'\n\
    && typeof method.invokeBool === 'function'\n\
    && typeof method.invokeObj === 'function'\n\
    && typeof method.invokeObjToBool === 'function';\n\
}\n\
function _releaseFallbackTemp(value) {\n\
  if (typeof value?.release === 'function') { try { value.release(); } catch {} }\n\
}\n\
function bindMethodHandle(method, DynWinRtValue) {\n\
  if (!isObjectLike(method)) return method;\n\
  const proto = Object.getPrototypeOf(method);\n\
  if (proto !== null && proto === _fullMethodHandleProto) return method;\n\
  if (_hasFullMethodHandleApi(method)) {\n\
    if (proto !== null && proto !== Object.prototype) _fullMethodHandleProto = proto;\n\
    return method;\n\
  }\n\
  const getString = typeof method.getString === 'function' ? (obj) => method.getString(obj) : (obj) => { const r = method.invoke(obj, []); try { return r.toString(); } finally { _releaseFallbackTemp(r); } };\n\
  const getI32 = typeof method.getI32 === 'function' ? (obj) => method.getI32(obj) : (obj) => { const r = method.invoke(obj, []); try { return r.toNumber(); } finally { _releaseFallbackTemp(r); } };\n\
  const getU32 = typeof method.getU32 === 'function' ? (obj) => method.getU32(obj) : (obj) => { const r = method.invoke(obj, []); try { return r.toNumber(); } finally { _releaseFallbackTemp(r); } };\n\
  const getI64 = typeof method.getI64 === 'function' ? (obj) => method.getI64(obj) : (obj) => { const r = method.invoke(obj, []); try { return r.toI64Bigint(); } finally { _releaseFallbackTemp(r); } };\n\
  const getU64 = typeof method.getU64 === 'function' ? (obj) => method.getU64(obj) : (obj) => { const r = method.invoke(obj, []); try { return r.toU64Bigint(); } finally { _releaseFallbackTemp(r); } };\n\
  const getF32 = typeof method.getF32 === 'function' ? (obj) => method.getF32(obj) : (obj) => { const r = method.invoke(obj, []); try { return r.toF64(); } finally { _releaseFallbackTemp(r); } };\n\
  const getF64 = typeof method.getF64 === 'function' ? (obj) => method.getF64(obj) : (obj) => { const r = method.invoke(obj, []); try { return r.toF64(); } finally { _releaseFallbackTemp(r); } };\n\
  const getBool = typeof method.getBool === 'function' ? (obj) => method.getBool(obj) : (obj) => { const r = method.invoke(obj, []); try { return r.toBool(); } finally { _releaseFallbackTemp(r); } };\n\
  const getObj = typeof method.getObj === 'function' ? (obj) => method.getObj(obj) : (obj) => method.invoke(obj, []);\n\
  const invokeHstring = typeof method.invokeHstring === 'function' ? (obj, a) => method.invokeHstring(obj, a) : (obj, a) => { const v = DynWinRtValue.hstring(a); try { return method.invoke(obj, [v]); } finally { _releaseFallbackTemp(v); } };\n\
  const invokeObj = typeof method.invokeObj === 'function' ? (obj, a) => method.invokeObj(obj, a) : (obj, a) => method.invoke(obj, [a]);\n\
  return {\n\
    invoke: (obj, args) => method.invoke(obj, args),\n\
    invokeAll: (obj, args) => method.invokeAll(obj, args),\n\
    invokeScheduled: (obj, args) => method.invokeScheduled(obj, args),\n\
    invokeComposed: (...args) => method.invokeComposed(...args),\n\
    getString,\n\
    getI32,\n\
    getU32,\n\
    getI64,\n\
    getU64,\n\
    getF32,\n\
    getF64,\n\
    getBool,\n\
    getObj,\n\
    getStringOnIid: typeof method.getStringOnIid === 'function' ? (obj, iid) => method.getStringOnIid(obj, iid) : (obj, iid) => withTemporaryCast(obj, iid, getString),\n\
    getI32OnIid: typeof method.getI32OnIid === 'function' ? (obj, iid) => method.getI32OnIid(obj, iid) : (obj, iid) => withTemporaryCast(obj, iid, getI32),\n\
    getBoolOnIid: typeof method.getBoolOnIid === 'function' ? (obj, iid) => method.getBoolOnIid(obj, iid) : (obj, iid) => withTemporaryCast(obj, iid, getBool),\n\
    getU32OnIid: typeof method.getU32OnIid === 'function' ? (obj, iid) => method.getU32OnIid(obj, iid) : (obj, iid) => withTemporaryCast(obj, iid, getU32),\n\
    getF64OnIid: typeof method.getF64OnIid === 'function' ? (obj, iid) => method.getF64OnIid(obj, iid) : (obj, iid) => withTemporaryCast(obj, iid, getF64),\n\
    getObjOnIid: typeof method.getObjOnIid === 'function' ? (obj, iid) => method.getObjOnIid(obj, iid) : (obj, iid) => withTemporaryCast(obj, iid, getObj),\n\
    setHstring: typeof method.setHstring === 'function' ? (obj, val) => method.setHstring(obj, val) : (obj, val) => { const v = DynWinRtValue.hstring(val); try { method.invoke(obj, [v]); } finally { _releaseFallbackTemp(v); } },\n\
    setBool: typeof method.setBool === 'function' ? (obj, val) => method.setBool(obj, val) : (obj, val) => { const v = DynWinRtValue.boolValue(val); try { method.invoke(obj, [v]); } finally { _releaseFallbackTemp(v); } },\n\
    setI32: typeof method.setI32 === 'function' ? (obj, val) => method.setI32(obj, val) : (obj, val) => { const v = DynWinRtValue.i32(val); try { method.invoke(obj, [v]); } finally { _releaseFallbackTemp(v); } },\n\
    setU32: typeof method.setU32 === 'function' ? (obj, val) => method.setU32(obj, val) : (obj, val) => { const v = DynWinRtValue.u32(val); try { method.invoke(obj, [v]); } finally { _releaseFallbackTemp(v); } },\n\
    setI64: typeof method.setI64 === 'function' ? (obj, val) => method.setI64(obj, val) : (obj, val) => { const v = DynWinRtValue.i64(val); try { method.invoke(obj, [v]); } finally { _releaseFallbackTemp(v); } },\n\
    setU64: typeof method.setU64 === 'function' ? (obj, val) => method.setU64(obj, val) : (obj, val) => { const v = DynWinRtValue.u64(val); try { method.invoke(obj, [v]); } finally { _releaseFallbackTemp(v); } },\n\
    setF32: typeof method.setF32 === 'function' ? (obj, val) => method.setF32(obj, val) : (obj, val) => { const v = DynWinRtValue.f32(val); try { method.invoke(obj, [v]); } finally { _releaseFallbackTemp(v); } },\n\
    setF64: typeof method.setF64 === 'function' ? (obj, val) => method.setF64(obj, val) : (obj, val) => { const v = DynWinRtValue.f64(val); try { method.invoke(obj, [v]); } finally { _releaseFallbackTemp(v); } },\n\
    setObj: typeof method.setObj === 'function' ? (obj, val) => method.setObj(obj, val) : (obj, val) => { method.invoke(obj, [val]); },\n\
    invokeHstring,\n\
    invokeHstringToString: typeof method.invokeHstringToString === 'function' ? (obj, a) => method.invokeHstringToString(obj, a) : (obj, a) => { const r = invokeHstring(obj, a); try { return r.toString(); } finally { _releaseFallbackTemp(r); } },\n\
    invoke2Hstring: typeof method.invoke2Hstring === 'function' ? (obj, a, b) => method.invoke2Hstring(obj, a, b) : (obj, a, b) => { const va = DynWinRtValue.hstring(a); let vb; try { vb = DynWinRtValue.hstring(b); return method.invoke(obj, [va, vb]); } finally { if (vb !== undefined) _releaseFallbackTemp(vb); _releaseFallbackTemp(va); } },\n\
    invokeI32: typeof method.invokeI32 === 'function' ? (obj, a) => method.invokeI32(obj, a) : (obj, a) => { const v = DynWinRtValue.i32(a); try { return method.invoke(obj, [v]); } finally { _releaseFallbackTemp(v); } },\n\
    invokeU32: typeof method.invokeU32 === 'function' ? (obj, a) => method.invokeU32(obj, a) : (obj, a) => { const v = DynWinRtValue.u32(a); try { return method.invoke(obj, [v]); } finally { _releaseFallbackTemp(v); } },\n\
    invokeF64: typeof method.invokeF64 === 'function' ? (obj, a) => method.invokeF64(obj, a) : (obj, a) => { const v = DynWinRtValue.f64(a); try { return method.invoke(obj, [v]); } finally { _releaseFallbackTemp(v); } },\n\
    invokeBool: typeof method.invokeBool === 'function' ? (obj, a) => method.invokeBool(obj, a) : (obj, a) => { const v = DynWinRtValue.boolValue(a); try { return method.invoke(obj, [v]); } finally { _releaseFallbackTemp(v); } },\n\
    invokeObj,\n\
    invokeObjToBool: typeof method.invokeObjToBool === 'function' ? (obj, a) => method.invokeObjToBool(obj, a) : (obj, a) => { const r = invokeObj(obj, a); try { return r.toBool(); } finally { _releaseFallbackTemp(r); } },\n\
  };\n\
}\n\
function withActivationFactory(Value, name, iid, invoke) {\n\
  let factory;\n\
  if (typeof Value._cachedActivationFactory === 'function') {\n\
    factory = Value._cachedActivationFactory(name, iid);\n\
  } else {\n\
    const base = Value.activationFactory(name);\n\
    if (iid == null) factory = base;\n\
    else {\n\
      try { factory = base.cast(iid); } finally { base.release(); }\n\
    }\n\
  }\n\
  try { return invoke(factory); } finally { factory.release(); }\n\
}\n\
function withOwnedInputs(fn) {\n\
  const owned = [];\n\
  const own = (value) => { owned.push(value); return value; };\n\
  try { return fn(own); }\n\
  finally {\n\
    for (let i = owned.length - 1; i >= 0; i--) {\n\
      try { owned[i].release(); } catch {}\n\
    }\n\
  }\n\
}\n\
const BOX_WITH_OWNERSHIP = Symbol.for('dynwinrt.toWinrtObjectWithOwnership');\n\
function pack(carrier) {\n\
  try { return carrier.toValue(); } finally { carrier.release(); }\n\
}\n\
function tempValue(carrier) {\n\
  try { return carrier.toValue(); } finally { carrier.release?.(); }\n\
}\n\
function box(Value, payload, type) {\n\
  try { return Value.boxReference(payload, type()); } finally { payload.release?.(); }\n\
}\n\
function wrapRef(Value, value, makePayload, type, own) {\n\
  if (value != null) {\n\
    if (value instanceof Value) return value;\n\
    const raw = value._obj;\n\
    if (raw != null) return raw;\n\
  }\n\
  const result = value == null ? Value.nullValue() : box(Value, makePayload(value), type);\n\
  return own ? own(result) : result;\n\
}\n\
function cast(Value, value, iid, own) {\n\
  if (value instanceof Value && value.isNull()) return value;\n\
  const view = value.cast(iid());\n\
  return own ? own(view) : view;\n\
}\n\
function unbox(value, project, read) {\n\
  if (value.isNull()) return null;\n\
  const ref = project(value);\n\
  try { return read ? read(ref) : ref.value; } finally { releaseProjected(ref); }\n\
}\n\
function boxOwnedObject(toWinrtObject, DynWinRtValue, value, own) {\n\
  if (value === null) return own(DynWinRtValue.nullValue());\n\
  const withOwnership = toWinrtObject?.[BOX_WITH_OWNERSHIP];\n\
  if (typeof withOwnership === 'function') {\n\
    const [boxed, owned] = withOwnership(value);\n\
    return owned ? own(boxed) : boxed;\n\
  }\n\
  if (typeof DynWinRtValue === 'function' && value instanceof DynWinRtValue) return value;\n\
  if (isObjectLike(value)) {\n\
    const desc = Object.getOwnPropertyDescriptor(value, '_obj');\n\
    if (desc && 'value' in desc && isObjectLike(desc.value) && (typeof DynWinRtValue !== 'function' || desc.value instanceof DynWinRtValue)) return desc.value;\n\
  }\n\
  throw new TypeError('Object auto-boxing requires a matching @microsoft/dynwinrt runtime with toWinrtObject ownership support.');\n\
}\n\
const MAX_TIMEOUT_MS = 2147483647;\n\
function nowMs() {\n\
  return typeof performance !== 'undefined' && typeof performance.now === 'function'\n\
    ? performance.now()\n\
    : Date.now();\n\
}\n"
    };
}

macro_rules! lifetime_cjs_bind_als {
    () => {
        "\
const bindAls = (() => {\n\
  try {\n\
    if (typeof require === 'function') {\n\
      const { AsyncLocalStorage, AsyncResource } = require('node:async_hooks');\n\
      if (typeof AsyncLocalStorage?.snapshot === 'function') {\n\
        return (fn) => {\n\
          const snap = AsyncLocalStorage.snapshot();\n\
          return (...args) => snap(fn, ...args);\n\
        };\n\
      }\n\
      if (typeof AsyncResource?.bind === 'function') {\n\
        return (fn) => AsyncResource.bind(fn);\n\
      }\n\
    }\n\
  } catch {}\n\
  return (fn) => fn;\n\
})();\n"
    };
}

macro_rules! lifetime_esm_bind_als {
    () => {
        "\
const bindAls = typeof AsyncLocalStorage?.snapshot === 'function'\n\
  ? (fn) => {\n\
      const snap = AsyncLocalStorage.snapshot();\n\
      return (...args) => snap(fn, ...args);\n\
    }\n\
  : typeof AsyncResource?.bind === 'function'\n\
    ? (fn) => AsyncResource.bind(fn)\n\
    : (fn) => fn;\n"
    };
}

macro_rules! lifetime_part3 {
    () => {
        "\
function isOpConfirmedTerminal(op, cancelFailed) {\n\
  if (typeof op?.isTerminal === 'function') {\n\
    try { return op.isTerminal() === true; }\n\
    catch { return false; }\n\
  }\n\
  return !cancelFailed;\n\
}\n\
function raceWithTimeout(promise, ms) {\n\
  if (ms === undefined) return promise;\n\
  return new Promise((res, rej) => {\n\
    let done = false;\n\
    let timer = null;\n\
    const deadline = nowMs() + ms;\n\
    const clear = () => { if (timer !== null) { clearTimeout(timer); timer = null; } };\n\
    const arm = () => {\n\
      if (done) return;\n\
      const remaining = deadline - nowMs();\n\
      if (remaining <= 0) { done = true; clear(); res(false); return; }\n\
      timer = setTimeout(() => { timer = null; arm(); }, Math.min(remaining, MAX_TIMEOUT_MS));\n\
      if (typeof timer?.unref === 'function') timer.unref();\n\
    };\n\
    arm();\n\
    promise.then(\n\
      (value) => { if (!done) { done = true; clear(); res(value); } },\n\
      (error) => { if (!done) { done = true; clear(); rej(error); } },\n\
    );\n\
  });\n\
}\n\
async function awaitAbortableAsync(signal, startOp, convertResult) {\n\
  if (signal?.aborted) throw signal.reason;\n\
  const ownerScope = getActiveScope();\n\
  const op = startOp();\n\
  let settled = false;\n\
  let released = false;\n\
  let cancelFailed = false;\n\
  let cancelEntry = null;\n\
  let resolveDone;\n\
  const donePromise = new Promise((r) => { resolveDone = r; });\n\
  const releaseOp = () => {\n\
    if (released) return;\n\
    released = true;\n\
    if (typeof op?.release === 'function') { try { op.release(); } catch {} }\n\
  };\n\
  const markCancelled = () => {\n\
    if (settled || cancelEntry || !ownerScope) return;\n\
    const set = scopePendingCancelled.get(ownerScope);\n\
    if (!set) return;\n\
    cancelEntry = {\n\
      isSettled: typeof op?.isTerminal === 'function' ? () => op.isTerminal() : () => settled && !cancelFailed,\n\
      wait: typeof op?.waitTerminal === 'function'\n\
        ? (ms) => (ms === undefined ? op.waitTerminal() : op.waitTerminal(ms))\n\
        : (ms) => raceWithTimeout(donePromise.then(() => !cancelFailed), ms),\n\
      release: releaseOp,\n\
    };\n\
    set.add(cancelEntry);\n\
  };\n\
  const clearCancelled = () => {\n\
    if (cancelEntry && ownerScope) {\n\
      scopePendingCancelled.get(ownerScope)?.delete(cancelEntry);\n\
      cancelEntry = null;\n\
    }\n\
  };\n\
  const onAbort = signal ? () => { markCancelled(); try { op.cancel(); } catch { cancelFailed = true; } } : undefined;\n\
  try {\n\
    if (onAbort) { signal.addEventListener('abort', onAbort, { once: true }); if (signal.aborted) onAbort(); }\n\
    const value = await op.toPromise();\n\
    return convertResult ? runInScope(ownerScope, () => convertResult(value)) : undefined;\n\
  } catch (error) {\n\
    if (signal?.aborted) throw signal.reason;\n\
    throw error;\n\
  } finally {\n\
    settled = true;\n\
    resolveDone();\n\
    if (onAbort) signal.removeEventListener('abort', onAbort);\n\
    const terminal = cancelEntry ? isOpConfirmedTerminal(op, cancelFailed) : true;\n\
    if (terminal) {\n\
      clearCancelled();\n\
      releaseOp();\n\
    }\n\
  }\n\
}\n\
function createProgressAsync(signal, startOp, convertResult, convertProgress) {\n\
  if (signal?.aborted) {\n\
    const rej = Promise.reject(signal.reason);\n\
    rej.catch(() => {});\n\
    const abortedAsync = Object.assign(rej, {\n\
      progress(cb) { assertSyncCallback(cb, 'WinRT progress'); return this; },\n\
      toPromise() { return rej; },\n\
      cancel() {},\n\
      waitTerminal() { return Promise.resolve(true); },\n\
    });\n\
    Object.defineProperties(abortedAsync, {\n\
      id: { get: () => 0, enumerable: true, configurable: true },\n\
      status: { get: () => 2, enumerable: true, configurable: true },\n\
      errorCode: { get: () => -2147467260, enumerable: true, configurable: true },\n\
    });\n\
    return abortedAsync;\n\
  }\n\
  const ownerScope = getActiveScope();\n\
  const op = startOp();\n\
  let settled = false;\n\
  let released = false;\n\
  let attached = false;\n\
  let cancelFailed = false;\n\
  let nativeProgressRegistered = false;\n\
  let cancelEntry = null;\n\
  let cachedId;\n\
  let cachedStatus;\n\
  let cachedErrorCode;\n\
  const listeners = [];\n\
  let resolvePromise, rejectPromise;\n\
  const promise = new Promise((res, rej) => { resolvePromise = res; rejectPromise = rej; });\n\
  const snapshotAsyncInfo = (fallbackStatus, fallbackErrorCode, forceDetach) => {\n\
    if (cachedId === undefined) {\n\
      if (!released && typeof op?.asyncId === 'function') {\n\
        try { cachedId = op.asyncId(); } catch { cachedId = 0; }\n\
      } else {\n\
        cachedId = 0;\n\
      }\n\
    }\n\
    let liveStatus;\n\
    if (!released && typeof op?.asyncStatus === 'function') {\n\
      try { liveStatus = op.asyncStatus(); } catch {}\n\
    }\n\
    let liveErrorCode;\n\
    if (!released && typeof op?.asyncErrorCode === 'function') {\n\
      try { liveErrorCode = op.asyncErrorCode(); } catch {}\n\
    }\n\
    if (forceDetach && (liveStatus === undefined || liveStatus === 0)) {\n\
      cachedStatus = fallbackStatus;\n\
      cachedErrorCode = fallbackErrorCode;\n\
      return;\n\
    }\n\
    if (liveStatus !== undefined) cachedStatus = liveStatus;\n\
    else if (fallbackStatus !== undefined) cachedStatus = fallbackStatus;\n\
    if (liveErrorCode !== undefined) cachedErrorCode = liveErrorCode;\n\
    else if (fallbackErrorCode !== undefined) cachedErrorCode = fallbackErrorCode;\n\
  };\n\
  const readAsyncId = () => {\n\
    if (cachedId !== undefined) return cachedId;\n\
    if (!released && typeof op?.asyncId === 'function') {\n\
      try { return (cachedId = op.asyncId()); } catch {}\n\
    }\n\
    return 0;\n\
  };\n\
  const readAsyncStatus = () => {\n\
    if (!released && typeof op?.asyncStatus === 'function') {\n\
      try { return op.asyncStatus(); } catch {}\n\
    }\n\
    return cachedStatus ?? (settled ? 1 : 0);\n\
  };\n\
  const readAsyncErrorCode = () => {\n\
    if (!released && typeof op?.asyncErrorCode === 'function') {\n\
      try { return op.asyncErrorCode(); } catch {}\n\
    }\n\
    return cachedErrorCode ?? 0;\n\
  };\n\
  const releaseOp = (fallbackStatus, fallbackErrorCode, forceDetach = false) => {\n\
    if (released) return;\n\
    snapshotAsyncInfo(fallbackStatus, fallbackErrorCode, forceDetach);\n\
    released = true;\n\
    if (typeof op?.release === 'function') { try { op.release(); } catch {} }\n\
  };\n\
  const clearCancelled = () => {\n\
    if (cancelEntry && ownerScope) {\n\
      scopePendingCancelled.get(ownerScope)?.delete(cancelEntry);\n\
      cancelEntry = null;\n\
    }\n\
  };\n\
  const markCancelled = () => {\n\
    if (settled || cancelEntry || !ownerScope) return;\n\
    const set = scopePendingCancelled.get(ownerScope);\n\
    if (!set) return;\n\
    cancelEntry = {\n\
      isSettled: typeof op?.isTerminal === 'function'\n\
        ? () => op.isTerminal()\n\
        : typeof op?.waitTerminal === 'function'\n\
          ? () => false\n\
          : () => settled && !cancelFailed,\n\
      wait: typeof op?.waitTerminal === 'function'\n\
        ? (ms) => (ms === undefined ? op.waitTerminal() : op.waitTerminal(ms))\n\
        : (ms) => raceWithTimeout(promise.then(() => !cancelFailed, () => !cancelFailed), ms),\n\
      release: () => releaseOp(2, -2147467260),\n\
    };\n\
    set.add(cancelEntry);\n\
  };\n\
  const onAbort = signal ? () => { markCancelled(); try { op.cancel(); } catch { cancelFailed = true; } } : undefined;\n\
  const removeAbortListener = () => {\n\
    if (onAbort) { try { signal.removeEventListener('abort', onAbort); } catch {} }\n\
  };\n\
  try {\n\
    if (onAbort) { signal.addEventListener('abort', onAbort, { once: true }); if (signal.aborted) onAbort(); }\n\
  } catch (error) {\n\
    removeAbortListener();\n\
    if (!cancelEntry || isOpConfirmedTerminal(op, cancelFailed)) {\n\
      clearCancelled();\n\
      releaseOp(3, typeof error?.hresult === 'number' ? error.hresult : -2147467259);\n\
    }\n\
    throw error;\n\
  }\n\
  const attach = () => {\n\
    if (attached || settled) return;\n\
    attached = true;\n\
    let rawPromise;\n\
    try {\n\
      rawPromise = op.toPromise();\n\
    } catch (error) {\n\
      settled = true;\n\
      removeAbortListener();\n\
      if (!cancelEntry || isOpConfirmedTerminal(op, cancelFailed)) {\n\
        clearCancelled();\n\
        releaseOp(3, typeof error?.hresult === 'number' ? error.hresult : -2147467259);\n\
      }\n\
      rejectPromise(error);\n\
      return;\n\
    }\n\
    rawPromise.then(\n\
      (v) => {\n\
        if (settled) return;\n\
        settled = true;\n\
        removeAbortListener();\n\
        const terminal = !cancelEntry || isOpConfirmedTerminal(op, cancelFailed);\n\
        if (terminal) clearCancelled();\n\
        try {\n\
          const converted = convertResult ? runInScope(ownerScope, () => convertResult(v)) : undefined;\n\
          if (terminal) releaseOp(1, 0);\n\
          resolvePromise(converted);\n\
        } catch (error) {\n\
          if (terminal) releaseOp(3, typeof error?.hresult === 'number' ? error.hresult : -2147467259);\n\
          rejectPromise(error);\n\
        }\n\
      },\n\
      (e) => {\n\
        if (settled) return;\n\
        settled = true;\n\
        removeAbortListener();\n\
        const fallbackStatus = signal?.aborted || cancelEntry ? 2 : 3;\n\
        const fallbackHr = fallbackStatus === 2 ? -2147467260 : (typeof e?.hresult === 'number' ? e.hresult : -2147467259);\n\
        if (!cancelEntry || isOpConfirmedTerminal(op, cancelFailed)) {\n\
          clearCancelled();\n\
          releaseOp(fallbackStatus, fallbackHr);\n\
        }\n\
        rejectPromise(signal?.aborted ? signal.reason : e);\n\
      },\n\
    );\n\
  };\n\
  Promise.resolve().then(attach);\n\
  const asyncObj = Object.assign(promise, {\n\
    progress(cb) {\n\
      assertSyncCallback(cb, 'WinRT progress');\n\
      if (settled) return this;\n\
      const bound = bindAls(cb);\n\
      if (!nativeProgressRegistered) {\n\
        op.onProgress((rawProgress) => {\n\
          if (settled) {\n\
            if (typeof rawProgress?.release === 'function') { try { rawProgress.release(); } catch {} }\n\
            return;\n\
          }\n\
          let value;\n\
          let releaseRaw = true;\n\
          try {\n\
            value = convertProgress ? runInScope(ownerScope, () => convertProgress(rawProgress)) : rawProgress;\n\
            if (value === rawProgress || (isObjectLike(value) && value._obj === rawProgress)) {\n\
              releaseRaw = false;\n\
            }\n\
          } finally {\n\
            if (releaseRaw && typeof rawProgress?.release === 'function') {\n\
              try { rawProgress.release(); } catch {}\n\
            }\n\
          }\n\
          for (const listener of [...listeners]) rejectThenableResult(listener(value), 'WinRT progress');\n\
        });\n\
        nativeProgressRegistered = true;\n\
      }\n\
      listeners.push(bound);\n\
      return this;\n\
    },\n\
    toPromise() { return promise; },\n\
    waitTerminal(timeoutMs) {\n\
      if (typeof op?.waitTerminal === 'function') {\n\
        if (timeoutMs === 0 || attached || settled) {\n\
          return timeoutMs === undefined ? op.waitTerminal() : op.waitTerminal(timeoutMs);\n\
        }\n\
        if (timeoutMs !== undefined && (typeof timeoutMs !== 'number' || !Number.isFinite(timeoutMs) || timeoutMs < 0 || timeoutMs > Number.MAX_SAFE_INTEGER)) {\n\
          return op.waitTerminal(timeoutMs);\n\
        }\n\
        return Promise.resolve().then(() => (timeoutMs === undefined ? op.waitTerminal() : op.waitTerminal(timeoutMs)));\n\
      }\n\
      return raceWithTimeout(promise.then(() => !cancelFailed, () => !cancelFailed), timeoutMs);\n\
    },\n\
    cancel(options) {\n\
      if (settled) return;\n\
      const force = Boolean(options && options.force);\n\
      markCancelled();\n\
      if (force) {\n\
        let cancelSucceeded = false;\n\
        try { op.cancel({ force: true }); cancelSucceeded = true; } catch { cancelFailed = true; }\n\
        if (cancelSucceeded && typeof op?.isTerminal !== 'function' && typeof op?.waitTerminal !== 'function') {\n\
          clearCancelled();\n\
        }\n\
        settled = true;\n\
        removeAbortListener();\n\
        if (cancelSucceeded) releaseOp(2, -2147467260, true);\n\
        const err = signal?.aborted\n\
          ? signal.reason\n\
          : Object.assign(\n\
              new Error('Async operation was canceled (detached before native terminal completion)'),\n\
              { code: 'ERR_WINRT_CANCELED' },\n\
            );\n\
        rejectPromise(err);\n\
        return;\n\
      }\n\
      try { op.cancel(); } catch { cancelFailed = true; }\n\
    },\n\
  });\n\
  Object.defineProperties(asyncObj, {\n\
    id: { get: readAsyncId, enumerable: true, configurable: true },\n\
    status: { get: readAsyncStatus, enumerable: true, configurable: true },\n\
    errorCode: { get: readAsyncErrorCode, enumerable: true, configurable: true },\n\
  });\n\
  return asyncObj;\n\
}\n\
const eventUnsubscribeSymbol = Symbol.for('dynwinrt.eventUnsubscribe');\n\
function createEventUnsubscribe(removeFn, token, target, eventName) {\n\
  let unsubscribed = false, unsubscribing = false;\n\
  const unsub = () => {\n\
    if (unsubscribed || unsubscribing) return;\n\
    unsubscribing = true;\n\
    try {\n\
      removeFn(token);\n\
      unsubscribed = true;\n\
      if (typeof token?.release === 'function') token.release();\n\
    } finally { unsubscribing = false; }\n\
  };\n\
  unsub[eventUnsubscribeSymbol] = { unsub, target, eventName };\n\
  return unsub;\n\
}\n\
function createOnceEvent(subscribeFn, callback, target, eventName) {\n\
  assertSyncCallback(callback, eventName ? `WinRT event ${eventName}` : 'WinRT event');\n\
  let unsub, fired = false;\n\
  unsub = subscribeFn((...args) => {\n\
    if (fired) return;\n\
    fired = true;\n\
    if (unsub) unsub();\n\
    return callback(...args);\n\
  });\n\
  if (fired) unsub();\n\
  const cancel = () => { fired = true; unsub(); };\n\
  cancel[eventUnsubscribeSymbol] = { unsub: cancel, target, eventName };\n\
  return cancel;\n\
}\n\
function removeEventToken(token, removeFn, errorMessage, target, eventName) {\n\
  if (typeof token === 'function') {\n\
    const entry = token[eventUnsubscribeSymbol];\n\
    if (typeof entry === 'function') { entry(); return; }\n\
    if (entry && typeof entry.unsub === 'function') {\n\
      if ((entry.target !== undefined && entry.target !== target) || (entry.eventName !== undefined && entry.eventName !== eventName)) {\n\
        throw new TypeError(errorMessage || `off${eventName} expects the unsubscribe function returned by on${eventName}/once${eventName} or a raw DynWinRtValue registration token`);\n\
      }\n\
      entry.unsub();\n\
      return;\n\
    }\n\
    throw new TypeError(errorMessage || `off${eventName} expects the unsubscribe function returned by on${eventName}/once${eventName} or a raw DynWinRtValue registration token`);\n\
  }\n\
  removeFn(token);\n\
}\n\
function subscribeEvent(addFn, removeFn, receiver, eventName, handler) {\n\
  let token;\n\
  try { token = addFn(handler); } finally { handler.release(); }\n\
  return createEventUnsubscribe(removeFn, token, receiver, eventName);\n\
}\n\
function subscribeEventCast(receiver, iid, getMethod, addSlot, remSlot, eventName, handler) {\n\
  const addFn = h => withTemporaryCast(receiver._obj, iid, t => getMethod(addSlot).invoke(t, [h]));\n\
  const remFn = remSlot == null ? tok => receiver['off' + eventName](tok) : tok => withTemporaryCast(receiver._obj, iid, t => getMethod(remSlot).invoke(t, [tok]));\n\
  return subscribeEvent(addFn, remFn, receiver, eventName, handler);\n\
}\n\
function makeLegacyEventHandler(DynWinRtValue, DynWinRtDelegate, callback, label, getIid, getParamTypes, wrappedCb, createFallback, guard) {\n\
  if (typeof callback === 'function' && !(callback._obj instanceof DynWinRtValue)) {\n\
    assertSyncCallback(callback, label);\n\
    if (guard) guard();\n\
    const owner = DynWinRtDelegate.create(getIid(), getParamTypes(), (...args) => {\n\
      if (activeScopeCount) {\n\
        for (const arg of args) {\n\
          if (arg instanceof DynWinRtValue) trackProjectedValue(arg, label);\n\
        }\n\
      }\n\
      return wrappedCb(...args);\n\
    });\n\
    try { return owner.toValue(); } finally { owner.release(); }\n\
  }\n\
  return createFallback(callback);\n\
}\n\
function subscribeLegacyEvent(addFn, removeFn, receiver, eventName, DynWinRtValue, DynWinRtDelegate, callback, label, getIid, getParamTypes, wrappedCb, createFallback, guard) {\n\
  return subscribeEvent(addFn, removeFn, receiver, eventName, makeLegacyEventHandler(DynWinRtValue, DynWinRtDelegate, callback, label, getIid, getParamTypes, wrappedCb, createFallback, guard));\n\
}\n\
function subscribeLegacyEventCast(receiver, iid, getMethod, addSlot, remSlot, eventName, DynWinRtValue, DynWinRtDelegate, callback, label, getIid, getParamTypes, wrappedCb, createFallback, guard) {\n\
  return subscribeEventCast(receiver, iid, getMethod, addSlot, remSlot, eventName, makeLegacyEventHandler(DynWinRtValue, DynWinRtDelegate, callback, label, getIid, getParamTypes, wrappedCb, createFallback, guard));\n\
}\n\
function removeEventTokenCast(receiver, iid, getMethod, remSlot, token, errorMessage, eventName) {\n\
  removeEventToken(token, tok => withTemporaryCast(receiver._obj, iid, t => getMethod(remSlot).invoke(t, [tok])), errorMessage, receiver, eventName);\n\
}\n\
function createWinRtMapIterMeta(DynWinRtType, DynWinRtMethodSig, WinGuid, keyAbi, valAbi) {\n\
  const kvpType = DynWinRtType.parameterized(WinGuid.parse('02b51929-c1c4-4a7e-8940-0312b5c18500'), [keyAbi, valAbi]);\n\
  const iterType = DynWinRtType.parameterized(WinGuid.parse('6a79e863-4300-459a-9966-cbb660963ee1'), [kvpType]);\n\
  const iterableType = DynWinRtType.parameterized(WinGuid.parse('faa585ea-6214-4217-afda-7f46de5869b3'), [kvpType]);\n\
  const iterableIid = iterableType.iid();\n\
  const kvp = DynWinRtType.registerInterface('IKeyValuePair', kvpType.iid())\n\
    .addMethod('get_Key', new DynWinRtMethodSig().addOut(keyAbi))\n\
    .addMethod('get_Value', new DynWinRtMethodSig().addOut(valAbi));\n\
  const iterator = DynWinRtType.registerInterface('IIterator', iterType.iid())\n\
    .addMethod('get_Current', new DynWinRtMethodSig().addOut(kvpType))\n\
    .addMethod('get_HasCurrent', new DynWinRtMethodSig().addOut(DynWinRtType.boolType()))\n\
    .addMethod('MoveNext', new DynWinRtMethodSig().addOut(DynWinRtType.boolType()))\n\
    .addMethod('GetMany', new DynWinRtMethodSig().addOutFill(DynWinRtType.arrayType(kvpType)).addOut(DynWinRtType.u32()));\n\
  const iterable = DynWinRtType.registerInterface('IIterable', iterableIid)\n\
    .addMethod('First', new DynWinRtMethodSig().addOut(iterType));\n\
  const _first = iterable.method(6);\n\
  const _current = iterator.method(6);\n\
  const _hasCurrent = iterator.method(7);\n\
  const _moveNext = iterator.method(8);\n\
  const _kvpMethods = [];\n\
  const _kvp = { method(slot) { return _kvpMethods[slot] ??= kvp.method(slot); } };\n\
  return { _iterableIid: iterableIid, _first, _current, _hasCurrent, _moveNext, _kvp };\n\
}\n\
function* iterateWinRtMap(obj, getMeta, readEntry) {\n\
  const { _iterableIid, _first, _current, _hasCurrent, _moveNext, _kvp } = getMeta();\n\
  const src = obj.cast(_iterableIid);\n\
  let it;\n\
  try { it = typeof _first.getObj === 'function' ? _first.getObj(src) : _first.invoke(src, []); }\n\
  finally { src.release(); }\n\
  if (it.isNull()) return;\n\
  try {\n\
    const hasCurrent = typeof _hasCurrent.getBool === 'function' ? () => _hasCurrent.getBool(it) : () => _hasCurrent.invoke(it, []).toBool();\n\
    const getCurrent = typeof _current.getObj === 'function' ? () => _current.getObj(it) : () => _current.invoke(it, []);\n\
    const moveNext = typeof _moveNext.getBool === 'function' ? () => _moveNext.getBool(it) : () => _moveNext.invoke(it, []).toBool();\n\
    while (hasCurrent()) {\n\
      const pair = getCurrent();\n\
      let item;\n\
      try {\n\
        if (pair.isNull()) break;\n\
        item = readEntry(_kvp, pair);\n\
      } finally { pair.release(); }\n\
      yield item;\n\
      if (!moveNext()) break;\n\
    }\n\
  } finally { it.release(); }\n\
}\n\
function projectOwnedDelegate(value, fromValue) {\n\
  if (value.isNull()) return null;\n\
  let projected;\n\
  try { projected = fromValue(value); }\n\
  catch (error) {\n\
    try { value.release(); } catch {}\n\
    throw error;\n\
  }\n\
  try { value.release(); }\n\
  catch (error) {\n\
    if (projected !== null) {\n\
      try { releaseProjected(projected); } catch {}\n\
    }\n\
    throw error;\n\
  }\n\
  return projected;\n\
}\n\
// Key field acquisitions by their result so reentrant calls during Current stay independent.\n\
let pendingStep;\n\
function releaseOutput(item, fields) {\n\
  const owned = fields?.get(item);\n\
  if (owned) releaseOutput(owned);\n\
  else if (Array.isArray(item)) { for (const element of item) releaseOutput(element, fields); }\n\
  else if (item?._obj || typeof item?.release === 'function') {\n\
    try { releaseProjected(item); } catch {}\n\
  }\n\
}\n\
function trackOwnedOutputs(items) {\n\
  if (!activeScopeCount) return;\n\
  for (const item of items) {\n\
    if (Array.isArray(item)) trackOwnedOutputs(item);\n\
    else if (typeof item?.release === 'function' && !item._obj) trackProjectedValue(item, 'Object');\n\
  }\n\
}\n\
function unboxed(source, result, Value, scope = getActiveScope()) {\n\
  if (!scope || result === source) return result;\n\
  if (Array.isArray(result)) {\n\
    for (const child of result) unboxed(source, child, Value, scope);\n\
  } else if (result instanceof Value) {\n\
    scope._track(result, 'Object');\n\
  } else if (result && Object.hasOwn(result, 'propertyType')) {\n\
    unboxed(source, result.value, Value, scope);\n\
  }\n\
  return result;\n\
}\n\
function consumeMapValue(source, result, Value) {\n\
  try {\n\
    const owners = trackedScopes.get(source);\n\
    if (owners) for (const scope of owners) unboxed(source, result, Value, scope);\n\
  } finally { releaseProjected(source); }\n\
}\n\
function step(it) {\n\
  if (!it.hasCurrent) return { value: undefined, done: true };\n\
  const previous = pendingStep;\n\
  const pending = {};\n\
  let value;\n\
  pendingStep = pending;\n\
  try { value = it.current; } finally { pendingStep = previous; }\n\
  try { it.moveNext(); } catch (error) {\n\
    releaseOutput(value, pending.fields);\n\
    throw error;\n\
  }\n\
  return { value, done: false };\n\
}\n\
function iter(it) {\n\
  function finish() {\n\
    const current = it;\n\
    it = null;\n\
    if (current) releaseProjected(current);\n\
  }\n\
  return {\n\
    [Symbol.iterator]() { return this; },\n\
    next() {\n\
      try {\n\
        if (it) {\n\
          const step = it.next();\n\
          if (!step.done) return step;\n\
        }\n\
      } catch (error) { finish(); throw error; }\n\
      return this.return();\n\
    },\n\
    return(value) { finish(); return { value, done: true }; },\n\
    throw(error) { finish(); throw error; },\n\
  };\n\
}\n\
// A generated unpacker registers only native field acquisitions. Nested\n\
// unpackers share the enclosing result's rollback boundary until publication.\n\
function projectStructFields(read, parent) {\n\
  if (typeof parent === 'function') return read(parent);\n\
  const fields = [];\n\
  try {\n\
    const result = read(value => { fields.push(value); return value; });\n\
    trackOwnedOutputs(fields);\n\
    if (pendingStep) (pendingStep.fields ??= new Map()).set(result, fields);\n\
    return result;\n\
  }\n\
  catch (error) {\n\
    while (fields.length) releaseOutput(fields.pop());\n\
    throw error;\n\
  }\n\
}\n\
function projectOwnedValues(values, read, limit = values.length) {\n\
  // A reader borrows its slot unless it returns the same handle or takes it for nested cleanup.\n\
  const results = [];\n\
  const rollback = [];\n\
  const own = value => { rollback.push(value); return value; };\n\
  try {\n\
    for (let i = 0; i < values.length && i < limit; i++) {\n\
      const value = values[i];\n\
      const before = rollback.length;\n\
      const item = read(value, i, own);\n\
      if (rollback.length === before) own(item);\n\
      else if (pendingStep) (pendingStep.fields ??= new Map()).set(item, rollback.slice(before));\n\
      results.push(item);\n\
      if (item === value || item?._obj === value) values[i] = undefined;\n\
    }\n\
    trackOwnedOutputs(rollback);\n\
    return results;\n\
  } catch (error) {\n\
    while (rollback.length) releaseOutput(rollback.pop());\n\
    throw error;\n\
  } finally {\n\
    for (const value of values) { try { value?.release(); } catch {} }\n\
  }\n\
}\n\
function projectOwnedOutputs(values, readers, countIndex) {\n\
  const result = projectOwnedValues(values, (v, i, own) => {\n\
    const take = () => { values[i] = undefined; return v; };\n\
    return readers[i](v, take, countIndex === undefined ? undefined : values[countIndex].toNumber(), own);\n\
  }, readers.length);\n\
  return result.length === 1 ? result[0] : result;\n\
}\n\
function consumeOwnedArrayValue(raw, read) {\n\
  let elements;\n\
  try {\n\
    try {\n\
      if (!read && typeof raw.arrayValues === 'function') elements = raw.arrayValues();\n\
      else {\n\
        const array = raw.asArray();\n\
        try {\n\
          if (read) return read(array);\n\
          elements = array.toValues();\n\
        } finally { array.release?.(); }\n\
      }\n\
      return elements;\n\
    } finally { raw.release(); }\n\
  } catch (error) {\n\
    releaseOutput(elements);\n\
    throw error;\n\
  }\n\
}\n\
function projectOwnedArrayValue(raw, read, limit) {\n\
  return projectOwnedValues(consumeOwnedArrayValue(raw), read, limit);\n\
}\n\
function projectOwnedDelegateArray(arrayValue, fromValue, limit) {\n\
  return projectOwnedArrayValue(arrayValue, v => v.isNull() ? null : fromValue(v), limit);\n\
}\n\
function projectAs(value, type) {\n\
  const source = isObjectLike(value) && '_obj' in value ? value._obj : value;\n\
  if (!isObjectLike(source)) throw new TypeError('projectAs requires a projected value or wrapper.');\n\
  if (!isObjectLike(type) || typeof type._fromNativeBorrowed !== 'function') {\n\
    throw new TypeError('projectAs requires a generated runtime class or interface type.');\n\
  }\n\
  const projected = type._fromNativeBorrowed(source);\n\
  if (!isObjectLike(projected) || !('_obj' in projected)) {\n\
    throw new TypeError('The generated type returned an invalid projection.');\n\
  }\n\
  return projected;\n\
}\n\
function releaseOneProjected(value) {\n\
  if (value === null || value === undefined) return;\n\
  if (!isObjectLike(value)) {\n\
    throw new TypeError('releaseProjected requires a generated projected wrapper or DynWinRtValue.');\n\
  }\n\
  if ('_obj' in value) {\n\
    const projected = value._obj;\n\
    if (!isObjectLike(projected) || typeof projected.release !== 'function') {\n\
      throw new TypeError('The projected wrapper does not contain a releasable native value.');\n\
    }\n\
    projected.release();\n\
    untrackProjectedValue(projected);\n\
    return;\n\
  }\n\
  if (typeof value.release === 'function') {\n\
    value.release();\n\
    untrackProjectedValue(value);\n\
    return;\n\
  }\n\
  throw new TypeError('releaseProjected requires a generated projected wrapper or DynWinRtValue.');\n\
}\n\
function releaseProjected(...values) {\n\
  let firstError;\n\
  let hasError = false;\n\
  for (const value of values) {\n\
    try {\n\
      releaseOneProjected(value);\n\
    } catch (error) {\n\
      if (!hasError) {\n\
        hasError = true;\n\
        firstError = error;\n\
      }\n\
    }\n\
  }\n\
  if (hasError) throw firstError;\n\
}\n\
const ProjectedLifetimeErrorCode = Object.freeze({\n\
  SCOPE_DISPOSED: 'DYNWINRT_SCOPE_DISPOSED',\n\
  SCOPE_LIFO_VIOLATION: 'DYNWINRT_SCOPE_LIFO_VIOLATION',\n\
  SCOPE_PENDING_ASYNC: 'DYNWINRT_SCOPE_PENDING_ASYNC',\n\
  SCOPE_ASYNC_TIMEOUT: 'DYNWINRT_SCOPE_ASYNC_TIMEOUT',\n\
});\n\
function createScopeError(code, message) {\n\
  return Object.assign(new Error(message), { code });\n\
}\n\
function createProjectedLifetimeScopeImpl(activate, treeParent = null) {\n\
  const previousScope = activate ? getActiveScope() : null;\n\
  const ownerRun = activate ? getActiveRun() : null;\n\
  const managed = !activate;\n\
  const registry = new Map();\n\
  const pendingCancelled = new Set();\n\
  const activeRuns = new Set();\n\
  const lifoChildren = new Set();\n\
  const treeChildren = new Set();\n\
  let disposed = false;\n\
  let disposing = false;\n\
  let finalizePending = false;\n\
  let closed = false;\n\
  let parentTracked = false;\n\
  let runTracked = false;\n\
  let treeParentTracked = false;\n\
  let activeCounted = false;\n\
  const releaseActiveCount = () => {\n\
    if (activeCounted) {\n\
      activeCounted = false;\n\
      if (activeScopeCount > 0) activeScopeCount -= 1;\n\
    }\n\
  };\n\
  const finalizeScope = () => {\n\
    finalizePending = false;\n\
    releaseActiveCount();\n\
    const parentToNotify = treeParentTracked ? treeParent : null;\n\
    if (treeParentTracked) {\n\
      treeParentTracked = false;\n\
      treeParent._removeTreeChild(scope);\n\
    }\n\
    disposed = true;\n\
    parentToNotify?._tryFinalize?.();\n\
  };\n\
  const pruneOwnPendingCancelled = () => {\n\
    for (const entry of [...pendingCancelled]) {\n\
      let done = false;\n\
      try { done = entry.isSettled() === true; } catch { done = false; }\n\
      if (done) {\n\
        pendingCancelled.delete(entry);\n\
        try { entry.release?.(); } catch {}\n\
      }\n\
    }\n\
    return pendingCancelled.size;\n\
  };\n\
  const checkOwnLifo = () => {\n\
    if (!managed && !closed && (getActiveScope() !== scope || lifoChildren.size > 0)) {\n\
      throw createScopeError(\n\
        ProjectedLifetimeErrorCode.SCOPE_LIFO_VIOLATION,\n\
        'Projection lifetime scopes must be disposed in LIFO order.',\n\
      );\n\
    }\n\
  };\n\
  const checkLifo = () => {\n\
    if (!closed && ((!managed && getActiveScope() !== scope) || scope._hasActiveLifoChild())) {\n\
      throw createScopeError(\n\
        ProjectedLifetimeErrorCode.SCOPE_LIFO_VIOLATION,\n\
        'Projection lifetime scopes must be disposed in LIFO order.',\n\
      );\n\
    }\n\
  };\n\
  const assertNotInsideOwnRun = () => {\n\
    for (let cur = getActiveRun(); cur; cur = cur.parentRun) {\n\
      if (scope._containsRun(cur)) {\n\
        throw createScopeError(\n\
          ProjectedLifetimeErrorCode.SCOPE_PENDING_ASYNC,\n\
          'Cannot call disposeAsync() on a projection lifetime scope from inside its own active scope.run() callback.',\n\
        );\n\
      }\n\
    }\n\
  };\n\
  const drainOwnActiveRuns = async (deadline, onBeforeConsume) => {\n\
    while (activeRuns.size > 0) {\n\
      const snapshot = [...activeRuns];\n\
      for (const entry of snapshot) {\n\
        if (entry.isSettled()) {\n\
          onBeforeConsume();\n\
          activeRuns.delete(entry);\n\
          continue;\n\
        }\n\
        for (let cur = getActiveRun(); cur; cur = cur.parentRun) {\n\
          if (cur === entry) {\n\
            throw createScopeError(\n\
              ProjectedLifetimeErrorCode.SCOPE_PENDING_ASYNC,\n\
              'Cannot call disposeAsync() on a projection lifetime scope from inside its own active scope.run() callback.',\n\
            );\n\
          }\n\
        }\n\
        const remaining = deadline === undefined ? undefined : Math.max(0, deadline - nowMs());\n\
        const settled = await entry.wait(remaining);\n\
        onBeforeConsume();\n\
        if (settled !== true) {\n\
          throw createScopeError(\n\
            ProjectedLifetimeErrorCode.SCOPE_ASYNC_TIMEOUT,\n\
            'Timed out waiting for an active async callback in a projection lifetime scope to settle before disposing.',\n\
          );\n\
        }\n\
        activeRuns.delete(entry);\n\
      }\n\
    }\n\
  };\n\
  const drainOwnPendingCancelled = async (deadline, onBeforeConsume) => {\n\
    while (pendingCancelled.size > 0) {\n\
      const snapshot = [...pendingCancelled];\n\
      for (const entry of snapshot) {\n\
        let alreadyDone = false;\n\
        try { alreadyDone = entry.isSettled() === true; } catch { alreadyDone = false; }\n\
        if (alreadyDone) {\n\
          onBeforeConsume();\n\
          pendingCancelled.delete(entry);\n\
          try { entry.release?.(); } catch {}\n\
          continue;\n\
        }\n\
        const remaining = deadline === undefined ? undefined : Math.max(0, deadline - nowMs());\n\
        const settled = await entry.wait(remaining);\n\
        onBeforeConsume();\n\
        if (settled !== true) {\n\
          throw createScopeError(\n\
            ProjectedLifetimeErrorCode.SCOPE_ASYNC_TIMEOUT,\n\
            'Timed out waiting for a cancelled WinRT async operation to reach terminal state before disposing projection lifetime scope.',\n\
          );\n\
        }\n\
        pendingCancelled.delete(entry);\n\
        try { entry.release?.(); } catch {}\n\
      }\n\
    }\n\
  };\n\
  const scope = {\n\
    get disposed() { return disposed; },\n\
    get _disposing() { return disposing; },\n\
    get _closed() { return closed; },\n\
    get _parent() { return previousScope ?? treeParent ?? null; },\n\
    _tryFinalize() {\n\
      if (!disposed && !disposing && finalizePending && treeChildren.size === 0 && registry.size === 0 && lifoChildren.size === 0) {\n\
        finalizeScope();\n\
      }\n\
    },\n\
    _pendingCancelledCount() {\n\
      if (disposed) return 0;\n\
      let count = pruneOwnPendingCancelled();\n\
      for (const child of [...treeChildren]) {\n\
        count += child._pendingCancelledCount();\n\
      }\n\
      for (const child of [...lifoChildren]) {\n\
        count += child._pendingCancelledCount();\n\
      }\n\
      return count;\n\
    },\n\
    _activeRunCount() {\n\
      if (disposed) return 0;\n\
      let count = activeRuns.size;\n\
      for (const child of [...treeChildren]) {\n\
        count += child._activeRunCount();\n\
      }\n\
      for (const child of [...lifoChildren]) {\n\
        count += child._activeRunCount();\n\
      }\n\
      return count;\n\
    },\n\
    _containsRun(runEntry) {\n\
      if (activeRuns.has(runEntry)) return true;\n\
      for (const child of treeChildren) {\n\
        if (child._containsRun(runEntry)) return true;\n\
      }\n\
      for (const child of lifoChildren) {\n\
        if (child._containsRun(runEntry)) return true;\n\
      }\n\
      return false;\n\
    },\n\
    get pendingAsyncCount() {\n\
      if (disposed) return 0;\n\
      return scope._pendingCancelledCount() + scope._activeRunCount();\n\
    },\n\
    get hasPendingAsync() { return scope.pendingAsyncCount > 0; },\n\
    _addChild(child) { lifoChildren.add(child); },\n\
    _removeChild(child) { lifoChildren.delete(child); },\n\
    _hasActiveLifoChild() {\n\
      if (lifoChildren.size > 0) return true;\n\
      for (const child of treeChildren) {\n\
        if (child._hasActiveLifoChild()) return true;\n\
      }\n\
      return false;\n\
    },\n\
    _hasActiveRun() {\n\
      if (activeRuns.size > 0) return true;\n\
      for (const child of treeChildren) {\n\
        if (child._hasActiveRun()) return true;\n\
      }\n\
      for (const child of lifoChildren) {\n\
        if (child._hasActiveRun()) return true;\n\
      }\n\
      return false;\n\
    },\n\
    _addTreeChild(child) { treeChildren.add(child); },\n\
    _removeTreeChild(child) { treeChildren.delete(child); },\n\
    _unwindLeakedLifo(fallbackParent) {\n\
      for (const child of [...lifoChildren].reverse()) {\n\
        child._unwindLeakedLifo(scope);\n\
      }\n\
      if (runTracked) {\n\
        runTracked = false;\n\
        ownerRun.lifoChildren.delete(scope);\n\
      }\n\
      const adoptParent = previousScope && !previousScope.disposed ? previousScope : fallbackParent;\n\
      if (parentTracked) {\n\
        parentTracked = false;\n\
        previousScope._removeChild(scope);\n\
      }\n\
      if (!treeParentTracked && adoptParent && adoptParent !== scope && !adoptParent.disposed) {\n\
        treeParent = adoptParent;\n\
        treeParent._addTreeChild(scope);\n\
        treeParentTracked = true;\n\
      }\n\
      if (!closed) {\n\
        const wasActive = getActiveScope() === scope;\n\
        closed = true;\n\
        if (!managed && wasActive) setActiveScope(previousScope);\n\
        releaseActiveCount();\n\
      }\n\
      if (scope.pendingAsyncCount === 0 && !disposed && !disposing) {\n\
        try { scope.dispose(); } catch {}\n\
      }\n\
    },\n\
    async _drainPendingAsync(deadline, onBeforeConsume) {\n\
      if (disposed) return;\n\
      for (const child of [...treeChildren].reverse()) {\n\
        await child._drainPendingAsync(deadline, onBeforeConsume);\n\
      }\n\
      for (const child of [...lifoChildren].reverse()) {\n\
        await child._drainPendingAsync(deadline, onBeforeConsume);\n\
      }\n\
      await drainOwnActiveRuns(deadline, onBeforeConsume);\n\
      await drainOwnPendingCancelled(deadline, onBeforeConsume);\n\
    },\n\
    createChildScope() {\n\
      if (disposed || closed) {\n\
        throw createScopeError(\n\
          ProjectedLifetimeErrorCode.SCOPE_DISPOSED,\n\
          'Cannot create a child scope on a disposed projection scope.',\n\
        );\n\
      }\n\
      return createProjectedLifetimeScopeImpl(false, scope);\n\
    },\n\
    run(fn) {\n\
      if (typeof fn !== 'function') {\n\
        throw new TypeError('ProjectedLifetimeScope.run: expected a callback function');\n\
      }\n\
      if (disposed || closed) {\n\
        throw createScopeError(\n\
          ProjectedLifetimeErrorCode.SCOPE_DISPOSED,\n\
          'Cannot run a callback in a disposed projection scope.',\n\
        );\n\
      }\n\
      let runSettled = false;\n\
      let resolveRunDone;\n\
      const runDonePromise = new Promise((r) => { resolveRunDone = r; });\n\
      const runLifoChildren = new Set();\n\
      const finishRun = () => {\n\
        if (runSettled) return;\n\
        runSettled = true;\n\
        activeRuns.delete(runEntry);\n\
        resolveRunDone(true);\n\
      };\n\
      const unwindRunLifo = () => {\n\
        const leaked = [...runLifoChildren];\n\
        for (let i = leaked.length - 1; i >= 0; i--) {\n\
          leaked[i]._unwindLeakedLifo(scope);\n\
        }\n\
        runLifoChildren.clear();\n\
        return leaked.length;\n\
      };\n\
      const runEntry = {\n\
        scope,\n\
        parentRun: getActiveRun(),\n\
        lifoChildren: runLifoChildren,\n\
        get settled() { return runSettled; },\n\
        isSettled: () => runSettled,\n\
        wait: (ms) => (runSettled ? Promise.resolve(true) : raceWithTimeout(runDonePromise, ms)),\n\
      };\n\
      activeRuns.add(runEntry);\n\
      let result;\n\
      let trackedPromise = null;\n\
      let isAsync = false;\n\
      const invoke = () => {\n\
        result = fn(scope);\n\
        if (result !== null && (typeof result === 'object' || typeof result === 'function')) {\n\
          if (isNativePromise(result)) {\n\
            isAsync = true;\n\
            if (!scopeStorage || !runStorage) {\n\
              observeNativePromise(result).then(undefined, () => {});\n\
              throw new TypeError('ProjectedLifetimeScope.run: async/thenable callbacks require Node.js AsyncLocalStorage (node:async_hooks)');\n\
            }\n\
            trackedPromise = observeNativePromise(result);\n\
          } else {\n\
            const then = result.then;\n\
            if (typeof then === 'function') {\n\
              isAsync = true;\n\
              if (!scopeStorage || !runStorage) {\n\
                throw new TypeError('ProjectedLifetimeScope.run: async/thenable callbacks require Node.js AsyncLocalStorage (node:async_hooks)');\n\
              }\n\
              trackedPromise = new Promise((resolve, reject) => {\n\
                then.call(result, resolve, reject);\n\
              });\n\
            }\n\
          }\n\
        }\n\
      };\n\
      try {\n\
        if (scopeStorage && runStorage) {\n\
          runStorage.run(runEntry, () => scopeStorage.run(scope, invoke));\n\
        } else {\n\
          const previousScope = fallbackScope;\n\
          const previousRun = fallbackRun;\n\
          fallbackScope = scope;\n\
          fallbackRun = runEntry;\n\
          try { invoke(); }\n\
          finally {\n\
            fallbackScope = previousScope;\n\
            fallbackRun = previousRun;\n\
          }\n\
        }\n\
      } catch (error) {\n\
        unwindRunLifo();\n\
        finishRun();\n\
        throw error;\n\
      }\n\
      if (!isAsync) {\n\
        const leakedCount = unwindRunLifo();\n\
        finishRun();\n\
        if (leakedCount > 0) {\n\
          throw createScopeError(\n\
            ProjectedLifetimeErrorCode.SCOPE_LIFO_VIOLATION,\n\
            'Projection lifetime scopes created inside scope.run() must be disposed before run() returns.',\n\
          );\n\
        }\n\
        return result;\n\
      }\n\
      return (async () => {\n\
        let value;\n\
        let failed = false;\n\
        let failure;\n\
        let leakedCount = 0;\n\
        try {\n\
          try {\n\
            value = await trackedPromise;\n\
          } catch (error) {\n\
            failed = true;\n\
            failure = error;\n\
          }\n\
          leakedCount = unwindRunLifo();\n\
        } finally {\n\
          finishRun();\n\
        }\n\
        if (failed) throw failure;\n\
        if (leakedCount > 0) {\n\
          throw createScopeError(\n\
            ProjectedLifetimeErrorCode.SCOPE_LIFO_VIOLATION,\n\
            'Projection lifetime scopes created inside scope.run() must be disposed before run() settles.',\n\
          );\n\
        }\n\
        return value;\n\
      })();\n\
    },\n\
    _track(value, typeName) {\n\
      if (disposed || closed) {\n\
        throw createScopeError(\n\
          ProjectedLifetimeErrorCode.SCOPE_DISPOSED,\n\
          'Cannot track values in a disposed projection scope.',\n\
        );\n\
      }\n\
      if (registry.has(value)) return;\n\
      registry.set(value, typeName);\n\
      let scopes = trackedScopes.get(value);\n\
      if (!scopes) trackedScopes.set(value, scopes = new Set());\n\
      scopes.add(scope);\n\
    },\n\
    _untrack(value) {\n\
      registry.delete(value);\n\
      removeTracking(scope, value);\n\
    },\n\
    dispose() {\n\
      if (disposed || disposing) return;\n\
      checkLifo();\n\
      const cancelledCount = scope._pendingCancelledCount();\n\
      const activeRunCount = scope._activeRunCount();\n\
      if (cancelledCount > 0) {\n\
        throw createScopeError(\n\
          ProjectedLifetimeErrorCode.SCOPE_PENDING_ASYNC,\n\
          'Cannot dispose projection lifetime scope while a cancelled WinRT async operation is still winding down; await completion or disposeAsync() and retry.',\n\
        );\n\
      }\n\
      if (activeRunCount > 0) {\n\
        throw createScopeError(\n\
          ProjectedLifetimeErrorCode.SCOPE_PENDING_ASYNC,\n\
          'Cannot dispose projection lifetime scope while an active scope.run() callback is still running; await completion or disposeAsync() and retry.',\n\
        );\n\
      }\n\
      disposing = true;\n\
      try {\n\
        if (!closed) {\n\
          const wasActive = getActiveScope() === scope;\n\
          closed = true;\n\
          if (parentTracked) {\n\
            parentTracked = false;\n\
            previousScope._removeChild(scope);\n\
            if (!treeParentTracked && previousScope && !previousScope.disposed) {\n\
              treeParent = previousScope;\n\
              treeParent._addTreeChild(scope);\n\
              treeParentTracked = true;\n\
            }\n\
          }\n\
          if (runTracked) {\n\
            runTracked = false;\n\
            ownerRun.lifoChildren.delete(scope);\n\
          }\n\
          if (!managed && wasActive) setActiveScope(previousScope);\n\
          releaseActiveCount();\n\
        }\n\
        let hasError = false;\n\
        let firstError;\n\
        let hasDisposingChild = false;\n\
        for (const child of [...treeChildren].reverse()) {\n\
          if (child._disposing) {\n\
            hasDisposingChild = true;\n\
            continue;\n\
          }\n\
          try { child.dispose(); }\n\
          catch (error) { if (!hasError) { hasError = true; firstError = error; } }\n\
        }\n\
        for (const [value] of [...registry].reverse()) {\n\
          try { value.release(); scope._untrack(value); }\n\
          catch (error) { if (!hasError) { hasError = true; firstError = error; } }\n\
        }\n\
        if (hasError) throw firstError;\n\
        if (hasDisposingChild || treeChildren.size > 0) {\n\
          finalizePending = true;\n\
        } else {\n\
          finalizeScope();\n\
        }\n\
      } finally {\n\
        disposing = false;\n\
      }\n\
    },\n\
    async disposeAsync(timeoutMs) {\n\
      if (disposed || disposing) return;\n\
      assertNotInsideOwnRun();\n\
      if (!scope._hasActiveRun()) checkLifo();\n\
      else checkOwnLifo();\n\
      if (timeoutMs !== undefined && (typeof timeoutMs !== 'number' || !Number.isFinite(timeoutMs) || timeoutMs < 0 || timeoutMs > Number.MAX_SAFE_INTEGER)) {\n\
        throw new RangeError('disposeAsync: timeoutMs must be a non-negative finite number <= Number.MAX_SAFE_INTEGER.');\n\
      }\n\
      const deadline = timeoutMs === undefined ? undefined : nowMs() + timeoutMs;\n\
      while (true) {\n\
        checkOwnLifo();\n\
        if (scope.pendingAsyncCount === 0) break;\n\
        await scope._drainPendingAsync(deadline, checkOwnLifo);\n\
      }\n\
      scope.dispose();\n\
    },\n\
  };\n\
  scopePendingCancelled.set(scope, pendingCancelled);\n\
  if (typeof Symbol !== 'undefined' && typeof Symbol.dispose === 'symbol') {\n\
    scope[Symbol.dispose] = () => scope.dispose();\n\
  }\n\
  if (typeof Symbol !== 'undefined' && typeof Symbol.asyncDispose === 'symbol') {\n\
    scope[Symbol.asyncDispose] = () => scope.disposeAsync();\n\
  }\n\
  if (treeParent) {\n\
    treeParent._addTreeChild(scope);\n\
    treeParentTracked = true;\n\
  }\n\
  if (activate) {\n\
    if (previousScope && !previousScope._closed) {\n\
      previousScope._addChild(scope);\n\
      parentTracked = true;\n\
    }\n\
    if (ownerRun && !ownerRun.settled) {\n\
      ownerRun.lifoChildren.add(scope);\n\
      runTracked = true;\n\
    }\n\
    setActiveScope(scope);\n\
  }\n\
  activeScopeCount += 1;\n\
  activeCounted = true;\n\
  return scope;\n\
}\n\
function createProjectedLifetimeScope() {\n\
  return createProjectedLifetimeScopeImpl(true);\n\
}\n\
function withProjectedLifetimeScope(fn) {\n\
  if (typeof fn !== 'function') {\n\
    throw new TypeError('withProjectedLifetimeScope: expected a callback function');\n\
  }\n\
  const scope = createProjectedLifetimeScopeImpl(false);\n\
  let result;\n\
  let assimilated = null;\n\
  let isAsync = false;\n\
  let failed = false;\n\
  let bodyError;\n\
  const invoke = () => {\n\
    result = fn(scope);\n\
    if (result !== null && (typeof result === 'object' || typeof result === 'function')) {\n\
      if (isNativePromise(result)) {\n\
        isAsync = true;\n\
        if (!scopeStorage) {\n\
          try { Promise.prototype.then.call(result, undefined, () => {}); } catch {}\n\
          throw new TypeError('withProjectedLifetimeScope: async/thenable callbacks require Node.js AsyncLocalStorage (node:async_hooks)');\n\
        }\n\
        assimilated = result;\n\
      } else {\n\
        const then = result.then;\n\
        if (typeof then === 'function') {\n\
          isAsync = true;\n\
          if (!scopeStorage) {\n\
            throw new TypeError('withProjectedLifetimeScope: async/thenable callbacks require Node.js AsyncLocalStorage (node:async_hooks)');\n\
          }\n\
          assimilated = new Promise((resolve, reject) => {\n\
            then.call(result, resolve, reject);\n\
          });\n\
        }\n\
      }\n\
    }\n\
  };\n\
  try {\n\
    if (scopeStorage) {\n\
      scopeStorage.run(scope, invoke);\n\
    } else {\n\
      const previousScope = fallbackScope;\n\
      fallbackScope = scope;\n\
      try { invoke(); }\n\
      finally { fallbackScope = previousScope; }\n\
    }\n\
  } catch (error) {\n\
    failed = true;\n\
    bodyError = error;\n\
  }\n\
  if (failed) {\n\
    try { scope.dispose(); }\n\
    catch (disposeError) { throw combineDisposeErrors(bodyError, disposeError); }\n\
    throw bodyError;\n\
  }\n\
  if (isAsync) {\n\
    return Promise.resolve(assimilated).then(\n\
      async (value) => {\n\
        await scope.disposeAsync();\n\
        return value;\n\
      },\n\
      async (error) => {\n\
        try { await scope.disposeAsync(); }\n\
        catch (disposeError) { throw combineDisposeErrors(error, disposeError); }\n\
        throw error;\n\
      },\n\
    );\n\
  }\n\
  scope.dispose();\n\
  return result;\n\
}\n\
function implementationCheck(value, valid, label) {\n\
  if (!valid) throw new TypeError(`${label}: invalid implementation result`);\n\
  return value;\n\
}\n\
function implementationField(value, name, label) {\n\
  if (value === null || typeof value !== 'object') throw new TypeError(`${label}: expected a named result object`);\n\
  const field = Object.getOwnPropertyDescriptor(value, name);\n\
  if (!field || !Object.hasOwn(field, 'value')) throw new TypeError(`${label}: missing data field ${name}`);\n\
  return field.value;\n\
}\n\
function implementationArray(value, label, bytes = false, capacity = undefined) {\n\
  if (!Array.isArray(value) && !(bytes && value instanceof Uint8Array)) throw new TypeError(`${label}: expected an array`);\n\
  if (capacity !== undefined && value.length !== capacity) throw new RangeError(`${label}: FillArray result must match capacity ${capacity}`);\n\
  return Array.from(value);\n\
}\n\
function implementationReference(DynWinRtValue, value, label) {\n\
  if (value === null) return DynWinRtValue.nullValue();\n\
  const raw = value instanceof DynWinRtValue ? value : value?._obj;\n\
  if (!(raw instanceof DynWinRtValue)) throw new TypeError(`${label}: expected a managed WinRT value or null`);\n\
  return raw;\n\
}\n\
function implementationSync(value, label) {\n\
  if (value !== null && (typeof value === 'object' || typeof value === 'function')) {\n\
    if (isNativePromise(value)) {\n\
      Promise.prototype.then.call(value, undefined, () => {});\n\
    } else if (typeof value.then !== 'function') {\n\
      return value;\n\
    }\n\
    throw new TypeError(`${label}: implementation callbacks must return synchronously, not a Promise or thenable`);\n\
  }\n\
  return value;\n\
}\n\
function implementationArgc(args, expected) {\n\
  if (args.length !== expected) throw new TypeError('implementation argument count mismatch');\n\
}\n\
function implementationHandler(handlers, name, label) {\n\
  if (handlers === null || (typeof handlers !== 'object' && typeof handlers !== 'function')) throw new TypeError(`${label}: expected a handler object`);\n\
  let owner = handlers;\n\
  while (owner && owner !== Object.prototype && owner !== Function.prototype) {\n\
    const property = Object.getOwnPropertyDescriptor(owner, name);\n\
    if (property) {\n\
      const callback = property.value;\n\
      if (typeof callback !== 'function') throw new TypeError(`${label}: missing synchronous handler ${name} (accessors are not handlers)`);\n\
      if (Object.prototype.toString.call(callback) === '[object AsyncFunction]' || Object.prototype.toString.call(callback) === '[object AsyncGeneratorFunction]') {\n\
        throw new TypeError(`${label}.${name}: async handlers are not supported`);\n\
      }\n\
      return callback.bind(handlers);\n\
    }\n\
    owner = Object.getPrototypeOf(owner);\n\
  }\n\
  throw new TypeError(`${label}: missing synchronous handler ${name}`);\n\
}\n\
function implementationCallable(callback, label) {\n\
  if (typeof callback !== 'function') throw new TypeError(`${label}: expected a callback`);\n\
  const tag = Object.prototype.toString.call(callback);\n\
  if (tag === '[object AsyncFunction]' || tag === '[object AsyncGeneratorFunction]' || tag === '[object GeneratorFunction]') {\n\
    throw new TypeError(`${label}: async/generator handlers are not supported`);\n\
  }\n\
  return callback;\n\
}\n\
function requireDelegateArrays(DynWinRtValue) {\n\
  if (typeof DynWinRtValue.prototype.arrayValues !== 'function') throw new TypeError('Reference array handoff requires a matching dynwinrt runtime with arrayValues()');\n\
}\n\
function requireDelegateStructs(DynWinRtStruct) {\n\
  if (typeof DynWinRtStruct.prototype.release !== 'function') throw new TypeError('Reference struct handoff requires a matching dynwinrt runtime with DynWinRtStruct.release()');\n\
}\n\
function projectDelegateValues(DynWinRtValue, raw, ownedSlots, arraySlots, project, descriptor = false) {\n\
  const values = raw.slice();\n\
  const owners = new Set();\n\
  // Public descriptor calls borrow the input carriers, not extracted elements or views.\n\
  const delivered = descriptor && Object.getOwnPropertyDescriptor(raw, '__dynwinrtOwnedImplementationArgs')?.value;\n\
  const borrowed = descriptor ? new Set(values.filter((v, i) => delivered?.[i] !== v)) : null;\n\
  const arrays = arraySlots.map(slot => values[slot]);\n\
  const own = (value, read, adopt = true) => {\n\
    const ownsSource = !borrowed?.has(value);\n\
    if (ownsSource) owners.add(value);\n\
    const item = read(value);\n\
    const owner = adopt ? (item instanceof DynWinRtValue ? item : item?._obj) : undefined;\n\
    if (owner !== value) {\n\
      if (owner instanceof DynWinRtValue && !borrowed?.has(owner)) owners.add(owner);\n\
      if (ownsSource) {\n\
        value.release();\n\
        owners.delete(value);\n\
      }\n\
    }\n\
    return item;\n\
  };\n\
  try {\n\
    for (const slot of ownedSlots) if (!borrowed?.has(values[slot])) owners.add(values[slot]);\n\
    for (const slot of arraySlots) {\n\
      const elements = values[slot].arrayValues();\n\
      for (const element of elements) owners.add(element);\n\
      values[slot] = elements;\n\
    }\n\
    const result = project(values, own);\n\
    if (!descriptor && activeScopeCount) {\n\
      for (const owner of owners) trackProjectedValue(owner, 'Object');\n\
    }\n\
    return result;\n\
  } catch (error) {\n\
    for (const value of owners) { try { value.release(); } catch {} }\n\
    throw error;\n\
  } finally {\n\
    for (const source of arrays) if (!borrowed?.has(source)) { try { source.release(); } catch {} }\n\
  }\n\
}\n\
// Internal to impl in both support formats. Direct dispatch transfers the live\n\
// values to JS; only native capture invokes the non-enumerable cleanup hook.\n\
function implementationOutputs(write) {\n\
  const owned = [];\n\
  function release() {\n\
    let failure;\n\
    while (owned.length) {\n\
      try { owned.pop().release?.(); } catch (error) { failure ??= error; }\n\
    }\n\
    if (failure) throw failure;\n\
  }\n\
  try {\n\
    const outputs = write(value => { owned.push(value); return value; });\n\
    if (owned.length) Object.defineProperty(outputs, '__dynwinrtReleaseOutputs', { value: release });\n\
    return outputs;\n\
  } catch (error) {\n\
    release();\n\
    throw error;\n\
  }\n\
}\n\
function createImplementationDescriptor(plan, dispatch) {\n\
  return Object.freeze({\n\
    plan,\n\
    dispatch(vtableIndex, args) {\n\
      if (!Array.isArray(args)) throw new TypeError('implementation arguments must be an array');\n\
      return dispatch(vtableIndex, args);\n\
    },\n\
  });\n\
}\n\
function implementInterface(DynWinRtImplementationHandle, iface, handlers, additional) {\n\
  return DynWinRtImplementationHandle.create(\n\
    {\n\
      implementation: (h) => iface.implementation(h),\n\
      fromImplementation: (owner) => withoutProjectedLifetimeScope(() => iface.fromImplementation(owner)),\n\
    },\n\
    handlers,\n\
    additional,\n\
    (view) => view._obj.release(),\n\
  );\n\
}\n\
function fromImplementationOwner(DynWinRtImplementation, DynWinRtImplementationHandle, iface, owner) {\n\
  if (!(owner instanceof DynWinRtImplementation) && !(owner instanceof DynWinRtImplementationHandle)) {\n\
    throw new TypeError('fromImplementation requires a DynWinRtImplementation controller or handle');\n\
  }\n\
  const value = owner.toValue();\n\
  try {\n\
    return iface.from(value);\n\
  } finally {\n\
    value.release();\n\
  }\n\
}\n\
const compositionOwners = new WeakMap();\n\
function getCompositionOwner(value) {\n\
  return isObjectLike(value) ? (compositionOwners.get(value) ?? null) : null;\n\
}\n\
function disposeCompositionOwner(value) {\n\
  if (!isObjectLike(value)) return;\n\
  const owner = compositionOwners.get(value);\n\
  if (!owner) return;\n\
  compositionOwners.delete(value);\n\
  owner.dispose();\n\
}\n\
const disposeComposition = disposeCompositionOwner;\n\
function disposeComposedInstance(value) {\n\
  if (!isObjectLike(value)) return;\n\
  let hasFirstError = false;\n\
  let firstError;\n\
  const owner = compositionOwners.get(value);\n\
  if (owner) {\n\
    compositionOwners.delete(value);\n\
    try { owner.dispose(); }\n\
    catch (error) { if (!hasFirstError) { hasFirstError = true; firstError = error; } }\n\
  }\n\
  try {\n\
    const obj = value._obj;\n\
    if (isObjectLike(obj) && typeof obj.release === 'function') {\n\
      obj.release();\n\
      untrackProjectedValue(obj);\n\
    }\n\
  } catch (error) {\n\
    if (!hasFirstError) { hasFirstError = true; firstError = error; }\n\
  }\n\
  if (hasFirstError) throw firstError;\n\
}\n\
const disposedClosableComposed = new WeakSet();\n\
function disposeClosableComposedInstance(value) {\n\
  if (!isObjectLike(value)) return;\n\
  let hasCloseError = false;\n\
  let closeError;\n\
  try {\n\
    const obj = value._obj;\n\
    const objNull = isObjectLike(obj) && typeof obj.isNull === 'function' && obj.isNull();\n\
    if (!disposedClosableComposed.has(value) && !objNull) {\n\
      disposedClosableComposed.add(value);\n\
      const closeFn = value.close;\n\
      if (typeof closeFn === 'function') closeFn.call(value);\n\
    }\n\
  } catch (error) {\n\
    hasCloseError = true;\n\
    closeError = error;\n\
  }\n\
  let hasDisposeError = false;\n\
  let disposeError;\n\
  try { disposeComposedInstance(value); }\n\
  catch (error) { hasDisposeError = true; disposeError = error; }\n\
  if (hasCloseError) throw closeError;\n\
  if (hasDisposeError) throw disposeError;\n\
}\n\
function withBaseCast(obj, iid, fn) {\n\
  const base = obj.castBase(iid);\n\
  try { return fn(base); }\n\
  finally { base.release(); }\n\
}\n\
function collectNativeOverrides(targetProto, baseProto, allNames) {\n\
  const overridden = new Set();\n\
  let proto = targetProto;\n\
  while (proto && proto !== baseProto && proto !== Object.prototype) {\n\
    for (const name of allNames) {\n\
      if (!overridden.has(name) && Object.hasOwn(proto, name)) {\n\
        const desc = Object.getOwnPropertyDescriptor(proto, name);\n\
        if (!desc || typeof desc.value !== 'function') {\n\
          throw new TypeError(`${name}: WinRT override must be a synchronous method, not an accessor or non-function property`);\n\
        }\n\
        assertSyncCallback(desc.value, name);\n\
        overridden.add(name);\n\
      }\n\
    }\n\
    proto = Object.getPrototypeOf(proto);\n\
  }\n\
  return overridden;\n\
}\n\
function assertNoNativeOverrides(self, baseCtor, className, allNames) {\n\
  if (!allNames || allNames.length === 0) return;\n\
  const overridden = collectNativeOverrides(Object.getPrototypeOf(self), baseCtor.prototype, allNames);\n\
  if (overridden.size > 0) {\n\
    throw new TypeError(`${className} native overrides require composable construction: ${[...overridden].sort().join(', ')}`);\n\
  }\n\
}\n\
function composeWinRtSubclass(self, baseCtor, className, allNames, specs, PlanCtor, TypeCtor, factoryCall, projectValue) {\n\
  const overridden = allNames && allNames.length > 0\n\
    ? collectNativeOverrides(Object.getPrototypeOf(self), baseCtor.prototype, allNames)\n\
    : new Set();\n\
  if (overridden.size > 0) {\n\
    const supported = new Set();\n\
    const ambiguous = new Set();\n\
    const memberConflicts = new Set();\n\
    for (const spec of specs) {\n\
      for (const m of spec.methods) {\n\
        if (typeof m.name !== 'string') continue;\n\
        if (m.conflict === 'member') {\n\
          memberConflicts.add(m.name);\n\
          supported.delete(m.name);\n\
        } else if (m.conflict === 'ambiguous' || m.ambiguous || supported.has(m.name)) {\n\
          ambiguous.add(m.name);\n\
          supported.delete(m.name);\n\
        } else if (!ambiguous.has(m.name) && !memberConflicts.has(m.name)) {\n\
          supported.add(m.name);\n\
        }\n\
      }\n\
    }\n\
    const memberColliding = [...overridden].filter(n => memberConflicts.has(n)).sort();\n\
    if (memberColliding.length > 0) {\n\
      throw new TypeError(`${className} native override conflicts with an existing class member: ${memberColliding.join(', ')}`);\n\
    }\n\
    const conflicting = [...overridden].filter(n => ambiguous.has(n)).sort();\n\
    if (conflicting.length > 0) {\n\
      throw new TypeError(`${className} native override is ambiguous across multiple overridable interfaces: ${conflicting.join(', ')}`);\n\
    }\n\
    const unsupported = [...overridden].filter(n => !supported.has(n)).sort();\n\
    if (unsupported.length > 0) {\n\
      throw new TypeError(`${className} native override ABI is unsupported: ${unsupported.join(', ')}`);\n\
    }\n\
  }\n\
  const overrideSpecs = [];\n\
  const dispatchers = [];\n\
  if (overridden.size > 0) {\n\
    for (const spec of specs) {\n\
      const slots = [];\n\
      const slotMap = new Map();\n\
      for (const m of spec.methods) {\n\
        if (typeof m.name === 'string' && !m.conflict && !m.ambiguous && overridden.has(m.name)) {\n\
          slots.push(m.slot);\n\
          slotMap.set(m.slot, m);\n\
        }\n\
      }\n\
      if (slots.length === 0) continue;\n\
      if (spec.check) spec.check();\n\
      if (!spec.planBox[0]) {\n\
        spec.planBox[0] = PlanCtor.create(\n\
          spec.name,\n\
          TypeCtor.interface(spec.iid),\n\
          spec.methods.map(m => ({ name: m.abiName, vtableIndex: m.slot, signature: m.sig() })),\n\
        );\n\
      }\n\
      overrideSpecs.push({ plan: spec.planBox[0], overriddenSlots: slots });\n\
      dispatchers.push(slotMap);\n\
    }\n\
  }\n\
  const dispatcher = overrideSpecs.length > 0\n\
    ? (ifaceIndex, vtableIndex, args) => {\n\
        const slotMap = dispatchers[ifaceIndex];\n\
        const entry = slotMap?.get(vtableIndex);\n\
        if (!entry) throw new RangeError(`Unknown override slot ${vtableIndex} on interface ${ifaceIndex}`);\n\
        if (!Array.isArray(args) || args.length !== entry.arity) {\n\
          throw new TypeError(`${entry.name}: override argument count mismatch`);\n\
        }\n\
        return entry.invoke(self, args);\n\
      }\n\
    : null;\n\
  const result = factoryCall(overrideSpecs, dispatcher);\n\
  try {\n\
    self._obj = projectValue(result.value);\n\
  } catch (error) {\n\
    try { result.owner?.dispose(); } catch {}\n\
    try { result.value?.release?.(); } catch {}\n\
    throw error;\n\
  }\n\
  if (result.owner) {\n\
    compositionOwners.set(self, result.owner);\n\
  }\n\
}\n\
function ovrOwnedArray(value, label, bytes, capacity, elementType, writeElem, ArrayCtor) {\n\
  const items = [];\n\
  const temps = [];\n\
  try {\n\
    for (const v of implementationArray(value, label, bytes, capacity)) {\n\
      const el = writeElem(v);\n\
      if (v !== null && el !== v && el !== v?._obj) temps.push(el);\n\
      items.push(el);\n\
    }\n\
    const array = ArrayCtor.fromObjectValues(items, elementType);\n\
    try { return array.toValue(); } finally { array.release?.(); }\n\
  } finally {\n\
    for (let i = temps.length - 1; i >= 0; i--) {\n\
      try { temps[i].release?.(); } catch {}\n\
    }\n\
  }\n\
}\n\
function ovrSync(value, label) {\n\
  rejectThenableResult(value, label);\n\
  return value;\n\
}\n"
    };
}

// Also emitted by package-local shims for v1 runtimes predating factory handles.
macro_rules! factory_binding {
    () => {
        r#"function bindFactoryMethodHandle(methodAt, name, iid, withFactory) {
  const slots = [];
  return slot => {
    if (slots[slot]) return slots[slot];
    const method = methodAt(slot);
    return slots[slot] = typeof method.bindFactory === 'function'
      ? method.bindFactory(name, iid)
      : new Proxy({}, { get: (_, key) => (...args) => withFactory(factory => method[key](factory, ...args)) });
  };
}
"#
    };
}

macro_rules! lifetime_cjs_exports {
    () => {
        "\
exports.assertSyncCallback = assertSyncCallback;\n\
exports.defineSymbolDispose = defineSymbolDispose;\n\
exports.trackProjectedValue = trackProjectedValue;\n\
exports.withoutProjectedLifetimeScope = withoutProjectedLifetimeScope;\n\
exports.castProjectedValue = castProjectedValue;\n\
exports.castProjectedValueOwned = castProjectedValueOwned;\n\
exports.castProjectedValueBorrowed = castProjectedValueBorrowed;\n\
exports.withTemporaryCast = withTemporaryCast;\n\
exports.installInterfaceMixin = installInterfaceMixin;\n\
exports.bindMethodHandle = bindMethodHandle;\n\
exports.bindFactoryMethodHandle = bindFactoryMethodHandle;\n\
exports.withOwnedInputs = withOwnedInputs;\n\
exports.withActivationFactory = withActivationFactory;\n\
exports.boxOwnedObject = boxOwnedObject;\n\
exports.awaitAbortableAsync = awaitAbortableAsync;\n\
exports.createProgressAsync = createProgressAsync;\n\
exports.createEventUnsubscribe = createEventUnsubscribe;\n\
exports.createOnceEvent = createOnceEvent;\n\
exports.removeEventToken = removeEventToken;\n\
exports.ev = Object.freeze({\n\
  sub: subscribeEvent,\n\
  subCast: subscribeEventCast,\n\
  subLegacy: subscribeLegacyEvent,\n\
  subLegacyCast: subscribeLegacyEventCast,\n\
  once: createOnceEvent,\n\
  off: removeEventToken,\n\
  offCast: removeEventTokenCast,\n\
});\n\
exports.createWinRtMapIterMeta = createWinRtMapIterMeta;\n\
exports.iterateWinRtMap = iterateWinRtMap;\n\
exports.projectOwnedDelegate = projectOwnedDelegate;\n\
exports.projectOwnedDelegateArray = projectOwnedDelegateArray;\n\
exports.projectOwnedArrayValue = projectOwnedArrayValue;\n\
exports.consumeOwnedArrayValue = consumeOwnedArrayValue;\n\
exports.projectOwnedOutputs = projectOwnedOutputs;\n\
exports.projectAs = projectAs;\n\
exports.releaseProjected = releaseProjected;\n\
exports.ProjectedLifetimeErrorCode = ProjectedLifetimeErrorCode;\n\
exports.createProjectedLifetimeScope = createProjectedLifetimeScope;\n\
exports.withProjectedLifetimeScope = withProjectedLifetimeScope;\n\
exports.isTypedArray = isTypedArray;\n\
exports.getCompositionOwner = getCompositionOwner;\n\
exports.disposeComposition = disposeComposition;\n\
exports.disposeCompositionOwner = disposeCompositionOwner;\n\
exports.disposeComposedInstance = disposeComposedInstance;\n\
exports.disposeClosableComposedInstance = disposeClosableComposedInstance;\n\
exports.withBaseCast = withBaseCast;\n\
exports.assertNoNativeOverrides = assertNoNativeOverrides;\n\
exports.composeWinRtSubclass = composeWinRtSubclass;\n\
exports.ovrOwnedArray = ovrOwnedArray;\n\
exports.ovrSync = ovrSync;\n\
exports.impl = Object.freeze({\n\
  pack, tempValue, box, wrapRef, cast, unbox,\n\
  check: implementationCheck,\n\
  field: implementationField,\n\
  array: implementationArray,\n\
  ref: implementationReference,\n\
  sync: implementationSync,\n\
  argc: implementationArgc,\n\
  handler: implementationHandler,\n\
  callable: implementationCallable,\n\
  reqArrays: requireDelegateArrays,\n\
  reqStructs: requireDelegateStructs,\n\
  project: projectDelegateValues,\n\
  outputs: implementationOutputs,\n\
  fields: projectStructFields,\n\
  unboxed, consumeMapValue, step, iter,\n\
  descriptor: createImplementationDescriptor,\n\
  implement: implementInterface,\n\
  fromOwner: fromImplementationOwner,\n\
});\n"
    };
}

macro_rules! lifetime_esm_exports {
    () => {
        "\
const ev = /*#__PURE__*/ Object.freeze({\n\
  sub: subscribeEvent,\n\
  subCast: subscribeEventCast,\n\
  subLegacy: subscribeLegacyEvent,\n\
  subLegacyCast: subscribeLegacyEventCast,\n\
  once: createOnceEvent,\n\
  off: removeEventToken,\n\
  offCast: removeEventTokenCast,\n\
});\n\
const impl = /*#__PURE__*/ Object.freeze({\n\
  pack, tempValue, box, wrapRef, cast, unbox,\n\
  check: implementationCheck,\n\
  field: implementationField,\n\
  array: implementationArray,\n\
  ref: implementationReference,\n\
  sync: implementationSync,\n\
  argc: implementationArgc,\n\
  handler: implementationHandler,\n\
  callable: implementationCallable,\n\
  reqArrays: requireDelegateArrays,\n\
  reqStructs: requireDelegateStructs,\n\
  project: projectDelegateValues,\n\
  outputs: implementationOutputs,\n\
  fields: projectStructFields,\n\
  unboxed, consumeMapValue, step, iter,\n\
  descriptor: createImplementationDescriptor,\n\
  implement: implementInterface,\n\
  fromOwner: fromImplementationOwner,\n\
});\n\
export {\n"
    };
}

macro_rules! support_exports {
    () => {
        "\
  assertSyncCallback,\n\
  defineSymbolDispose,\n\
  trackProjectedValue,\n\
  withoutProjectedLifetimeScope,\n\
  castProjectedValue,\n\
  castProjectedValueOwned,\n\
  castProjectedValueBorrowed,\n\
  withTemporaryCast,\n\
  installInterfaceMixin,\n\
  bindMethodHandle,\n\
  withOwnedInputs,\n\
  withActivationFactory,\n\
  boxOwnedObject,\n\
  awaitAbortableAsync,\n\
  createProgressAsync,\n\
  createEventUnsubscribe,\n\
  createOnceEvent,\n\
  removeEventToken,\n\
  ev,\n\
  createWinRtMapIterMeta,\n\
  iterateWinRtMap,\n\
  projectOwnedDelegate,\n\
  projectOwnedDelegateArray,\n\
  projectOwnedArrayValue,\n\
  consumeOwnedArrayValue,\n\
  projectOwnedOutputs,\n\
  projectAs,\n\
  releaseProjected,\n\
  ProjectedLifetimeErrorCode,\n\
  createProjectedLifetimeScope,\n\
  withProjectedLifetimeScope,\n\
  isTypedArray,\n\
  getCompositionOwner,\n\
  disposeComposition,\n\
  disposeCompositionOwner,\n\
  disposeComposedInstance,\n\
  disposeClosableComposedInstance,\n\
  withBaseCast,\n\
  assertNoNativeOverrides,\n\
  composeWinRtSubclass,\n\
  ovrOwnedArray,\n\
  ovrSync,\n\
  impl,\n"
    };
}

pub const LIFETIME_MODULE_JS: &str = concat!(
    lifetime_cjs_preamble!(),
    lifetime_part1!(),
    lifetime_cjs_is_promise!(),
    lifetime_part2!(),
    lifetime_cjs_bind_als!(),
    lifetime_part3!(),
    factory_binding!(),
    lifetime_cjs_exports!(),
);

pub const LIFETIME_MODULE_ESM_JS: &str = concat!(
    lifetime_esm_preamble!(),
    lifetime_part1!(),
    lifetime_esm_is_promise!(),
    lifetime_part2!(),
    lifetime_esm_bind_als!(),
    lifetime_part3!(),
    factory_binding!(),
    lifetime_esm_exports!(),
    "  bindFactoryMethodHandle,\n",
    // The export list is shared with the package-local shims.
    support_exports!(),
    "};\n",
);

pub fn lifetime_module_js(format: JavaScriptModuleFormat) -> &'static str {
    match format {
        JavaScriptModuleFormat::Cjs => LIFETIME_MODULE_JS,
        JavaScriptModuleFormat::Esm => LIFETIME_MODULE_ESM_JS,
    }
}

#[derive(Default)]
pub struct SupportCapabilities(std::collections::BTreeSet<&'static str>);

pub const WINRT_SUPPORT_VERSION: u32 = 1;

fn winrt_support_path() -> String {
    format!("winrt-support/v{WINRT_SUPPORT_VERSION}")
}

pub fn support_subpath(runtime: &str) -> Option<String> {
    (runtime == "@microsoft/dynwinrt").then(winrt_support_path)
}

impl SupportCapabilities {
    // Inspect emitted call sites, not runtime imports (which include unused types)
    // or the original metadata (which may contain unsupported signatures). Retained
    // modules from incremental generation use the same calling conventions.
    pub fn include_module(&mut self, js: &str) {
        super::render::javascript::visit_js_code_identifiers(js, |start, ident| {
            let before = &js[..start];
            let after = &js[start + ident.len()..];
            if !before.ends_with('.') || !after.starts_with('(') {
                return;
            }
            let capability = match ident {
                "arrayType" | "addOutFill" | "asArray" => "arrays",
                "withoutFillCount" => "uncounted-fill",
                "structType" | "asStruct" => "structs",
                "fromFields" if before.ends_with("DynWinRtStruct.") => "struct-fields",
                "toStructFields" => "struct-fields",
                "create" if before.ends_with("DynWinRtStruct.") => "structs",
                "implement" if after.starts_with("(DynWinRtImplementationHandle,") => {
                    "implementations"
                }
                _ if before.ends_with("DynWinRtArray.") => "arrays",
                "reqArrays" if after.starts_with("(DynWinRtValue)") => "delegate-arrays",
                "reqStructs" if after.starts_with("(DynWinRtStruct)") => "delegate-structs",
                "delegate" if after.starts_with("(WinGuid.parse(") => "delegates",
                "create" | "createWithSignature" if before.ends_with("DynWinRtDelegate.") => {
                    "delegates"
                }
                "create" if before.ends_with("DynWinRtDelegateMethod.") => "delegates",
                "invokeDelegate" => "delegates",
                "iAsyncAction" | "iAsyncOperation" => "async",
                "iAsyncActionWithProgress" | "iAsyncOperationWithProgress" => "progress",
                "invokeScheduled" => "scheduled",
                "invokeComposed" => "composition",
                _ => return,
            };
            self.0.insert(capability);
        });
        // array-release and full-methods are optional: generated arrays guard
        // release?.() and bindMethodHandle supplies the scalar fast-path fallback.
    }

    pub fn shim(&self, format: JavaScriptModuleFormat) -> String {
        use std::fmt::Write;
        // The v1 managed handoff checks already include the forward contracts.
        let mut required = self.0.clone();
        if required.contains("delegate-arrays") {
            required.remove("arrays");
        }
        if required.contains("delegate-structs") {
            required.remove("structs");
        }
        let capabilities = serde_json::to_string(&required).unwrap();
        let subpath = winrt_support_path();
        let mut js = match format {
            JavaScriptModuleFormat::Cjs => format!(
                "'use strict';\n\
                     const runtime = require('@microsoft/dynwinrt');\n\
                     const {{ createWinrtSupport }} = require('@microsoft/dynwinrt/{subpath}');\n",
            ),
            JavaScriptModuleFormat::Esm => format!(
                "import * as runtime from '@microsoft/dynwinrt';\n\
                     import {{ createWinrtSupport }} from '@microsoft/dynwinrt/{subpath}';\n",
            ),
        };
        writeln!(
            js,
            "const support = createWinrtSupport(runtime, {WINRT_SUPPORT_VERSION}, {capabilities});"
        )
        .unwrap();
        js.push_str(factory_binding!());
        match format {
            JavaScriptModuleFormat::Cjs => {
                js.push_str("exports.bindFactoryMethodHandle = support.bindFactoryMethodHandle ?? bindFactoryMethodHandle;\n");
                // Static assignments preserve Node's named imports from CommonJS.
                for name in support_exports!().split_terminator(",\n") {
                    writeln!(js, "exports.{name} = support.{name};").unwrap();
                }
            }
            JavaScriptModuleFormat::Esm => {
                js.push_str("export { bindFactoryMethodHandle };\n");
                js.push_str(concat!(
                    "export const {\n",
                    support_exports!(),
                    "} = support;\n"
                ));
            }
        }
        js
    }
}

pub fn lifetime_module_dts(runtime_import: &str) -> String {
    format!(
        "import type {{ DynWinRtValue, WinRtObject }} from '{runtime_import}';\n\
export declare function trackProjectedValue<T extends object>(value: T, typeName: string): T;\n\
export declare function withoutProjectedLifetimeScope<T>(fn: () => T): T;\n\
export declare function castProjectedValue<T extends object>(value: T, iid: unknown, typeName: string): T;\n\
export declare function castProjectedValueOwned<T extends object>(value: T, iid: unknown, typeName: string): T;\n\
export declare function castProjectedValueBorrowed<T extends object>(value: T, iid: unknown, typeName: string): T;\n\
export declare function projectOwnedDelegate<T extends object>(value: DynWinRtValue, fromValue: (value: DynWinRtValue) => T | null): T | null;\n\
export declare function projectOwnedDelegateArray<T extends object>(arrayValue: DynWinRtValue, fromValue: (value: DynWinRtValue) => T | null, limit?: number): Array<T | null>;\n\
export interface ProjectedType<T extends WinRtObject> {{\n\
  readonly prototype: T;\n\
}}\n\
/**\n\
 * Borrows a raw projected value or wrapper and exposes it as a generated runtime class or interface type.\n\
 * The input remains valid; the returned projection owns its interface view and\n\
 * must be released independently or retained by a projected lifetime scope.\n\
 */\n\
export declare function projectAs<T extends WinRtObject>(value: DynWinRtValue | WinRtObject, type: ProjectedType<T>): T;\n\
export declare function releaseProjected(...values: Array<WinRtObject | DynWinRtValue | null | undefined>): void;\n\
type _DisposableProjectedLifetimeScope = SymbolConstructor extends {{\n\
  readonly dispose: infer DisposeSymbol extends symbol;\n\
}}\n\
  ? {{ [K in DisposeSymbol]: () => void }}\n\
  : {{}};\n\
type _AsyncDisposableProjectedLifetimeScope = SymbolConstructor extends {{\n\
  readonly asyncDispose: infer AsyncDisposeSymbol extends symbol;\n\
}}\n\
  ? {{ [K in AsyncDisposeSymbol]: () => Promise<void> }}\n\
  : {{}};\n\
export declare const ProjectedLifetimeErrorCode: {{\n\
  readonly SCOPE_DISPOSED: 'DYNWINRT_SCOPE_DISPOSED';\n\
  readonly SCOPE_LIFO_VIOLATION: 'DYNWINRT_SCOPE_LIFO_VIOLATION';\n\
  readonly SCOPE_PENDING_ASYNC: 'DYNWINRT_SCOPE_PENDING_ASYNC';\n\
  readonly SCOPE_ASYNC_TIMEOUT: 'DYNWINRT_SCOPE_ASYNC_TIMEOUT';\n\
}};\n\
export type ProjectedLifetimeErrorCode = (typeof ProjectedLifetimeErrorCode)[keyof typeof ProjectedLifetimeErrorCode];\n\
export type ProjectedLifetimeScope = {{\n\
  readonly disposed: boolean;\n\
  readonly pendingAsyncCount: number;\n\
  readonly hasPendingAsync: boolean;\n\
  createChildScope(): ProjectedLifetimeScope;\n\
  run<T>(fn: (scope: ProjectedLifetimeScope) => T): T;\n\
  dispose(): void;\n\
  disposeAsync(timeoutMs?: number): Promise<void>;\n\
}} & _DisposableProjectedLifetimeScope & _AsyncDisposableProjectedLifetimeScope;\n\
export declare function createProjectedLifetimeScope(): ProjectedLifetimeScope;\n\
export declare function withProjectedLifetimeScope<T>(fn: (scope: ProjectedLifetimeScope) => PromiseLike<T>): Promise<T>;\n\
export declare function withProjectedLifetimeScope<T>(fn: (scope: ProjectedLifetimeScope) => T): T;\n\
export declare function isTypedArray(value: unknown, tag: string): boolean;\n\
/**\n\
 * Non-owning lifecycle and diagnostics controller returned by `getCompositionOwner()`\n\
 * for a composed WinRT subclass instance with active native overrides.\n\
 */\n\
export type ProjectedCompositionOwner = {{\n\
  disconnect(): void;\n\
  dispose(): void;\n\
  readonly isClosed: boolean;\n\
  readonly isAlive: boolean;\n\
  takeError(): string | null;\n\
}} & _DisposableProjectedLifetimeScope;\n\
/**\n\
 * Return the composition owner controller for a composed WinRT subclass instance\n\
 * with native overrides, or `null` if the instance has no active native overrides.\n\
 */\n\
export declare function getCompositionOwner(value: WinRtObject): ProjectedCompositionOwner | null;\n\
/**\n\
 * Disconnect any active native override callbacks on a composed WinRT subclass instance\n\
 * without releasing `value._obj`. Idempotent.\n\
 */\n\
export declare function disposeComposition(value: WinRtObject): void;\n"
    )
}

pub const LIFETIME_MODULE_DTS: &str = "\
import type { DynWinRtValue, WinRtObject } from '@microsoft/dynwinrt';\n\
export declare function trackProjectedValue<T extends object>(value: T, typeName: string): T;\n\
export declare function withoutProjectedLifetimeScope<T>(fn: () => T): T;\n\
export declare function castProjectedValue<T extends object>(value: T, iid: unknown, typeName: string): T;\n\
export declare function castProjectedValueOwned<T extends object>(value: T, iid: unknown, typeName: string): T;\n\
export declare function castProjectedValueBorrowed<T extends object>(value: T, iid: unknown, typeName: string): T;\n\
export declare function projectOwnedDelegate<T extends object>(value: DynWinRtValue, fromValue: (value: DynWinRtValue) => T | null): T | null;\n\
export declare function projectOwnedDelegateArray<T extends object>(arrayValue: DynWinRtValue, fromValue: (value: DynWinRtValue) => T | null, limit?: number): Array<T | null>;\n\
export interface ProjectedType<T extends WinRtObject> {\n\
  readonly prototype: T;\n\
}\n\
/**\n\
 * Borrows a raw projected value or wrapper and exposes it as a generated runtime class or interface type.\n\
 * The input remains valid; the returned projection owns its interface view and\n\
 * must be released independently or retained by a projected lifetime scope.\n\
 */\n\
export declare function projectAs<T extends WinRtObject>(value: DynWinRtValue | WinRtObject, type: ProjectedType<T>): T;\n\
export declare function releaseProjected(...values: Array<WinRtObject | DynWinRtValue | null | undefined>): void;\n\
type _DisposableProjectedLifetimeScope = SymbolConstructor extends {\n\
  readonly dispose: infer DisposeSymbol extends symbol;\n\
}\n\
  ? { [K in DisposeSymbol]: () => void }\n\
  : {};\n\
type _AsyncDisposableProjectedLifetimeScope = SymbolConstructor extends {\n\
  readonly asyncDispose: infer AsyncDisposeSymbol extends symbol;\n\
}\n\
  ? { [K in AsyncDisposeSymbol]: () => Promise<void> }\n\
  : {};\n\
export declare const ProjectedLifetimeErrorCode: {\n\
  readonly SCOPE_DISPOSED: 'DYNWINRT_SCOPE_DISPOSED';\n\
  readonly SCOPE_LIFO_VIOLATION: 'DYNWINRT_SCOPE_LIFO_VIOLATION';\n\
  readonly SCOPE_PENDING_ASYNC: 'DYNWINRT_SCOPE_PENDING_ASYNC';\n\
  readonly SCOPE_ASYNC_TIMEOUT: 'DYNWINRT_SCOPE_ASYNC_TIMEOUT';\n\
};\n\
export type ProjectedLifetimeErrorCode = (typeof ProjectedLifetimeErrorCode)[keyof typeof ProjectedLifetimeErrorCode];\n\
export type ProjectedLifetimeScope = {\n\
  readonly disposed: boolean;\n\
  readonly pendingAsyncCount: number;\n\
  readonly hasPendingAsync: boolean;\n\
  createChildScope(): ProjectedLifetimeScope;\n\
  run<T>(fn: (scope: ProjectedLifetimeScope) => T): T;\n\
  dispose(): void;\n\
  disposeAsync(timeoutMs?: number): Promise<void>;\n\
} & _DisposableProjectedLifetimeScope & _AsyncDisposableProjectedLifetimeScope;\n\
export declare function createProjectedLifetimeScope(): ProjectedLifetimeScope;\n\
export declare function withProjectedLifetimeScope<T>(fn: (scope: ProjectedLifetimeScope) => PromiseLike<T>): Promise<T>;\n\
export declare function withProjectedLifetimeScope<T>(fn: (scope: ProjectedLifetimeScope) => T): T;\n\
export declare function isTypedArray(value: unknown, tag: string): boolean;\n\
/**\n\
 * Non-owning lifecycle and diagnostics controller returned by `getCompositionOwner()`\n\
 * for a composed WinRT subclass instance with active native overrides.\n\
 */\n\
export type ProjectedCompositionOwner = {\n\
  disconnect(): void;\n\
  dispose(): void;\n\
  readonly isClosed: boolean;\n\
  readonly isAlive: boolean;\n\
  takeError(): string | null;\n\
} & _DisposableProjectedLifetimeScope;\n\
/**\n\
 * Return the composition owner controller for a composed WinRT subclass instance\n\
 * with native overrides, or `null` if the instance has no active native overrides.\n\
 */\n\
export declare function getCompositionOwner(value: WinRtObject): ProjectedCompositionOwner | null;\n\
/**\n\
 * Disconnect any active native override callbacks on a composed WinRT subclass instance\n\
 * without releasing `value._obj`. Idempotent.\n\
 */\n\
export declare function disposeComposition(value: WinRtObject): void;\n";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_ignore_documentation_and_distinguish_progress_from_async() {
        let mut requirements = SupportCapabilities::default();
        requirements.include_module(
            r#"/** Example: m.invokeComposed() */
            const label = "DynWinRtDelegate.create()";
            _T2.iAsyncOperationWithProgress(t, u);"#,
        );
        assert!(
            requirements
                .shim(JavaScriptModuleFormat::Esm)
                .contains(r#"["progress"]"#)
        );
    }

    #[test]
    fn esm_lifetime_uses_native_node_imports_and_matches_cjs_exports() {
        assert!(!LIFETIME_MODULE_ESM_JS.contains("require("));
        assert!(!LIFETIME_MODULE_ESM_JS.contains("exports."));
        assert!(
            LIFETIME_MODULE_ESM_JS
                .contains("import { AsyncLocalStorage, AsyncResource } from 'node:async_hooks';")
        );
        assert!(LIFETIME_MODULE_ESM_JS.contains("import { types as utilTypes } from 'node:util';"));
        assert!(LIFETIME_MODULE_JS.starts_with("'use strict';\n"));

        let cjs_exports: std::collections::BTreeSet<&str> = LIFETIME_MODULE_JS
            .lines()
            .filter_map(|line| line.strip_prefix("exports."))
            .filter_map(|rest| rest.split('=').next())
            .map(str::trim)
            .collect();
        let esm_block = LIFETIME_MODULE_ESM_JS
            .split("export {\n")
            .nth(1)
            .and_then(|rest| rest.split("};").next())
            .expect("export block in LIFETIME_MODULE_ESM_JS");
        let esm_exports: std::collections::BTreeSet<&str> = esm_block
            .lines()
            .map(|line| line.trim().trim_end_matches(','))
            .filter(|name| !name.is_empty())
            .collect();
        assert_eq!(cjs_exports, esm_exports);
    }
}
