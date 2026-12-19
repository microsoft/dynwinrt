// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

function createComSupport({ DynCom, __registerComProjection }) {
  const _pendingOwnedIid = new WeakMap()
  const _isNativePromise = (() => {
    try {
      if (typeof require === 'function') {
        const { types } = require('node:util')
        if (typeof types?.isPromise === 'function') return (v) => types.isPromise(v)
      }
    } catch {}
    return (v) =>
      (typeof Promise === 'function' && v instanceof Promise) ||
      Object.prototype.toString.call(v) === '[object Promise]'
  })()
  function _assertSyncCallback(callback, label) {
    if (typeof callback !== 'function') throw new TypeError(`${label} must be a function`)
    const tag = Object.prototype.toString.call(callback)
    if (
      tag === '[object AsyncFunction]' ||
      tag === '[object AsyncGeneratorFunction]' ||
      tag === '[object GeneratorFunction]'
    ) {
      throw new TypeError(`${label}: async/generator handlers are not supported`)
    }
    return callback
  }
  function _rejectThenableResult(value) {
    if (value !== null && (typeof value === 'object' || typeof value === 'function')) {
      if (_isNativePromise(value)) {
        try {
          Promise.prototype.then.call(value, undefined, () => {})
        } catch {}
        throw new TypeError('COM implementation handlers must return synchronously')
      }
      if (typeof value.then === 'function') {
        throw new TypeError('COM implementation handlers must return synchronously')
      }
    }
  }
  function _bindComObjectOrRelease(obj) {
    try {
      DynCom.bindComObject(obj)
      return obj
    } catch (error) {
      try {
        obj.release()
      } catch {}
      throw error
    }
  }
  function _castAndBind(obj, iid) {
    return _bindComObjectOrRelease(obj.cast(iid))
  }
  function _wrapOwned(proto, obj) {
    return Object.assign(Object.create(proto), { _obj: _bindComObjectOrRelease(obj) })
  }
  function _coCreateOwned(clsid, iid, clsctx) {
    const obj = clsctx === undefined
      ? DynCom.coCreateInstance(clsid, iid)
      : DynCom.coCreateInstance(clsid, iid, clsctx)
    _pendingOwnedIid.set(obj, iid)
    return obj
  }
  function _abortPendingOwned(obj) {
    if (obj !== null && (typeof obj === 'object' || typeof obj === 'function') && _pendingOwnedIid.delete(obj)) {
      try {
        obj.release()
      } catch {}
    }
  }
  function _claimOwnedOrCast(obj, iid) {
    if (obj !== null && (typeof obj === 'object' || typeof obj === 'function') && _pendingOwnedIid.get(obj) === iid) {
      _pendingOwnedIid.delete(obj)
      return _bindComObjectOrRelease(obj)
    }
    return _castAndBind(obj, iid)
  }
  function _fromNativeCast(ctor, obj, iid) {
    return Object.assign(Object.create(ctor.prototype), { _obj: _castAndBind(obj, iid) })
  }
  function _registerComClass(ctor, iid) {
    __registerComProjection(ctor, iid)
    if (typeof Symbol !== 'undefined' && typeof Symbol.dispose === 'symbol') {
      Object.defineProperty(ctor.prototype, Symbol.dispose, {
        value() {
          this.release()
        },
        writable: true,
        enumerable: false,
        configurable: true,
      })
    }
  }
  function _createLazyInterface(factory) {
    let cache
    const get = () => (cache ??= factory())
    const proxy = new Proxy(
      {},
      {
        get(_target, prop) {
          const iface = get()
          const value = iface[prop]
          return typeof value === 'function' ? value.bind(iface) : value
        },
      },
    )
    return [get, proxy]
  }
  function _normalizeStringBufferCount(value, name) {
    if (!Number.isInteger(value) || value <= 0) throw new TypeError(`${name} must be a positive integer`)
    return value
  }
  function _decodeWideString(buffer) {
    let end = 0
    while (end + 1 < buffer.length && buffer.readUInt16LE(end) !== 0) end += 2
    return buffer.subarray(0, end).toString('utf16le')
  }
  function _createImplementation(className, iid, getIface, specs, handlers) {
    if (handlers === null || typeof handlers !== 'object' || Array.isArray(handlers)) {
      throw new TypeError(`${className} implementation handlers must be an object`)
    }
    const bySlot = new Map()
    for (const spec of specs) {
      _assertSyncCallback(handlers[spec[1]], spec[1])
      bySlot.set(spec[0], spec)
    }
    const dispatch = (vtableIndex, ...args) => {
      const spec = bySlot.get(vtableIndex)
      if (spec === undefined) throw new RangeError(`Unexpected COM sink vtable index ${vtableIndex}`)
      const [, name, conv, outputCount, unwrapArgs, wrapResult] = spec
      const callArgs = unwrapArgs ? unwrapArgs(args) : []
      const result = handlers[name].call(handlers, ...callArgs)
      _rejectThenableResult(result)
      if (conv === 0) {
        if (outputCount === 0) return result === undefined ? 0 : result
        if (outputCount === 1) {
          const explicit = Array.isArray(result)
          return [explicit ? result[0] : 0, wrapResult(explicit ? result[1] : result)]
        }
        const explicit = result !== null && typeof result === 'object' && !Array.isArray(result) && 'hresult' in result
        const values = explicit ? result.values : result
        if (!Array.isArray(values) || values.length !== outputCount) {
          throw new TypeError(`COM sink handler must return ${outputCount} output values`)
        }
        return [explicit ? result.hresult : 0, ...wrapResult(values)]
      }
      if (conv === 1) {
        if (outputCount === 0) return result
        const expected = outputCount + 1
        if (!Array.isArray(result) || result.length !== expected) {
          throw new TypeError(`COM sink semantic HRESULT handler must return ${expected} values`)
        }
        return [result[0], ...wrapResult(result)]
      }
      if (conv === 2) {
        if (outputCount === 0) return undefined
        if (outputCount === 1) return [wrapResult(result)]
        if (!Array.isArray(result) || result.length !== outputCount) {
          throw new TypeError(`COM sink void handler must return ${outputCount} output values`)
        }
        return wrapResult(result)
      }
      if (outputCount === 0) return wrapResult(result)
      const expected = outputCount + 1
      if (!Array.isArray(result) || result.length !== expected) {
        throw new TypeError(`COM sink direct-return handler must return ${expected} values`)
      }
      return wrapResult(result)
    }
    return Object.freeze({ interfaceType: getIface(), iid, dispatch })
  }
  function _implementCom(ctor, iidObj, handlers, additional) {
    const primary = ctor.implementation(handlers)
    if (additional.length === 0)
      return _wrapOwned(ctor.prototype, DynCom.createIUnknownSink(primary.interfaceType, primary.dispatch))
    const implementations = [primary, ...additional]
    const byIid = new Map()
    for (const implementation of implementations) {
      if (
        implementation === null ||
        typeof implementation !== 'object' ||
        implementation.interfaceType == null ||
        typeof implementation.iid !== 'string' ||
        typeof implementation.dispatch !== 'function'
      ) {
        throw new TypeError('Invalid generated COM implementation descriptor')
      }
      const iid = implementation.iid.toLowerCase()
      if (byIid.has(iid)) throw new TypeError(`Duplicate COM implementation IID ${implementation.iid}`)
      byIid.set(iid, implementation)
    }
    const identity = DynCom.createComObject(
      implementations.map((implementation) => implementation.interfaceType),
      (iid, vtableIndex, ...args) => {
        const implementation = byIid.get(iid.toLowerCase())
        if (implementation === undefined) throw new RangeError(`Unexpected COM implementation IID ${iid}`)
        return implementation.dispatch(vtableIndex, ...args)
      },
    )
    try {
      return _wrapOwned(ctor.prototype, identity.cast(iidObj))
    } finally {
      identity.release()
    }
  }
  function _registerDisposable(ctor) {
    if (typeof Symbol !== 'undefined' && typeof Symbol.dispose === 'symbol') {
      Object.defineProperty(ctor.prototype, Symbol.dispose, {
        value() {
          this.dispose()
        },
        writable: true,
        enumerable: false,
        configurable: true,
      })
    }
  }
  function _unwrapNativeStruct(value) {
    return value !== null && typeof value === 'object' && '_struct' in value ? value._struct : value
  }
  function _unwrapNativeStructArray(value) {
    return value !== null && typeof value === 'object' && '_array' in value ? value._array : value
  }
  function _unwrapNativeUnion(value) {
    return value !== null && typeof value === 'object' && '_union' in value ? value._union : value
  }
  function _nonHwndHandleValue(value) {
    if (typeof value !== 'bigint' && typeof value !== 'number') {
      throw new TypeError('Handle value must be a bigint or number; Buffer/Uint8Array is only accepted for HWND')
    }
    return DynCom.handleValue(value)
  }
  return {
    _coCreateOwned,
    _abortPendingOwned,
    _claimOwnedOrCast,
    _fromNativeCast,
    _registerComClass,
    _registerDisposable,
    _unwrapNativeStruct,
    _unwrapNativeStructArray,
    _unwrapNativeUnion,
    _nonHwndHandleValue,
    _createLazyInterface,
    _normalizeStringBufferCount,
    _decodeWideString,
    _assertSyncCallback,
    _rejectThenableResult,
    _createImplementation,
    _implementCom,
  }
}
