// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

const WINRT_SUPPORT_VERSION = 1

const fullMethods = [
  'getString',
  'getI32',
  'getU32',
  'getI64',
  'getU64',
  'getF32',
  'getF64',
  'getBool',
  'getObj',
  'getStringOnIid',
  'getI32OnIid',
  'getBoolOnIid',
  'getU32OnIid',
  'getF64OnIid',
  'getObjOnIid',
  'setHstring',
  'setBool',
  'setI32',
  'setU32',
  'setI64',
  'setU64',
  'setF32',
  'setF64',
  'setObj',
  'invokeHstring',
  'invokeHstringToString',
  'invoke2Hstring',
  'invokeI32',
  'invokeU32',
  'invokeF64',
  'invokeBool',
  'invokeObj',
  'invokeObjToBool',
]

function _hasFullMethodHandleApi(method) {
  return fullMethods.every((name) => typeof method[name] === 'function')
}

function requireWinrtSupport(runtime, version, capabilities = []) {
  function mismatch(reason) {
    throw new Error(
      `@microsoft/dynwinrt/winrt-support/v1: ${reason}. Install matching @microsoft/dynwinrt JS and native .node packages or regenerate the bindings.`,
    )
  }
  if (version !== WINRT_SUPPORT_VERSION)
    mismatch(`generated bindings require support v${version}, installed v${WINRT_SUPPORT_VERSION}`)
  function check(name, methods = [], statics = []) {
    const ctor = runtime?.[name]
    if (typeof ctor !== 'function') mismatch(`runtime lacks ${name}`)
    for (const method of methods) {
      const fn = ctor.prototype?.[method]
      if (typeof fn !== 'function' || fn === Object.prototype[method])
        mismatch(`native addon lacks ${name}.prototype.${method}()`)
    }
    for (const method of statics) {
      if (typeof ctor[method] !== 'function') mismatch(`native addon lacks ${name}.${method}()`)
    }
  }
  // Registration and scalar conversions are shared by generated methods and
  // bindMethodHandle's fallback. The cached factory and fast methods are optional.
  check(
    'DynWinRtValue',
    ['release', 'cast', 'isNull', 'toNumber', 'toBool', 'toString', 'toF64', 'toI64Bigint', 'toU64Bigint'],
    [
      'activationFactory',
      'nullValue',
      'hstring',
      'boolValue',
      'i8Value',
      'u8Value',
      'i16',
      'u16',
      'i32',
      'u32',
      'i64',
      'u64',
      'f32',
      'f64',
      'guid',
      'enumValue',
      'hresult',
    ],
  )
  check('DynWinRtMethodHandle', ['invoke', 'invokeAll'])
  check('WinGuid', ['toString'], ['parse'])
  check('DynWinRtMethodSig', ['addIn', 'addOut'])
  check(
    'DynWinRtType',
    ['addMethod', 'method', 'iid'],
    [
      'registerInterface',
      'parameterized',
      'runtimeClass',
      'interface',
      'object',
      'boolType',
      'char16',
      'i8Type',
      'u8',
      'i16',
      'u16',
      'i32',
      'u32',
      'i64',
      'u64',
      'f32',
      'f64',
      'guidType',
      'enumType',
      'hresult',
      'hstring',
    ],
  )
  if (!Array.isArray(capabilities)) mismatch('expected a list of native capabilities')
  for (const capability of capabilities) {
    switch (capability) {
      case 'uncounted-fill':
        check('DynWinRtMethodSig', ['withoutFillCount'])
        break
      case 'array-release':
        check('DynWinRtArray', ['release'])
        break
      case 'arrays':
      case 'delegate-arrays':
        if (capability === 'delegate-arrays') check('DynWinRtValue', ['arrayValues'])
        check('DynWinRtValue', ['asArray'])
        check(
          'DynWinRtArray',
          ['toValue', 'toValues', 'toBuffer', 'toStringVec'],
          ['fromObjectValues', 'fromStringValues', 'fromHresultValues', 'fromU8Values'],
        )
        for (const element of ['I8', 'I16', 'U16', 'I32', 'U32', 'I64', 'U64', 'F32', 'F64']) {
          check('DynWinRtArray', [`to${element}Vec`], [`from${element}Values`])
        }
        for (const typed of [
          'Int8',
          'Uint8',
          'Int16',
          'Uint16',
          'Int32',
          'Uint32',
          'BigInt64',
          'BigUint64',
          'Float32',
          'Float64',
        ]) {
          check('DynWinRtArray', [], [`from${typed}Array`])
        }
        check('DynWinRtType', [], ['arrayType'])
        check('DynWinRtMethodSig', ['addOutFill'])
        break
      case 'struct-fields':
        check('DynWinRtStruct', ['toFields'], ['fromFields'])
        check('DynWinRtValue', ['toStructFields'])
        break
      case 'structs':
      case 'delegate-structs':
        check('DynWinRtValue', ['asStruct'])
        check('DynWinRtStruct', ['release', 'toValue'], ['create'])
        for (const field of [
          'Object',
          'Struct',
          'Guid',
          'Hstring',
          'I8',
          'U8',
          'I16',
          'U16',
          'I32',
          'U32',
          'I64',
          'U64',
          'F32',
          'F64',
        ]) {
          check('DynWinRtStruct', [`get${field}`, `set${field}`])
        }
        check('DynWinRtType', [], ['structType'])
        break
      case 'implementations':
        check('DynWinRtInterfacePlan', [], ['create'])
        for (const name of ['DynWinRtImplementation', 'DynWinRtImplementationHandle']) {
          check(name, ['toValue', 'release', 'disconnect', 'dispose', 'takeError'], ['create'])
          // Accessing these getters on the prototype would invoke them without an owner.
          for (const key of name === 'DynWinRtImplementation' ? ['isClosed'] : ['isClosed', 'value']) {
            let proto = runtime[name].prototype
            while (proto && !Object.hasOwn(proto, key)) proto = Object.getPrototypeOf(proto)
            if (!proto || typeof Object.getOwnPropertyDescriptor(proto, key).get !== 'function')
              mismatch(`native addon lacks ${name}.prototype.${key}`)
          }
        }
        break
      case 'delegates':
        if (typeof runtime.sameWinrtObject !== 'function') mismatch('runtime lacks sameWinrtObject()')
        check('DynWinRtDelegateMethod', ['invoke'], ['create'])
        check('DynWinRtDelegate', ['release', 'toValue'], ['create', 'createWithSignature'])
        check('DynWinRtValue', ['invokeDelegate'])
        check('DynWinRtType', [], ['delegate'])
        break
      case 'async':
      case 'progress':
        check('DynWinRtValue', ['toPromise', 'cancel'])
        if (capability === 'progress') {
          check('DynWinRtType', [], ['iAsyncActionWithProgress', 'iAsyncOperationWithProgress'])
          check('DynWinRtValue', ['onProgress', 'asyncId', 'asyncStatus', 'asyncErrorCode'])
        } else {
          check('DynWinRtType', [], ['iAsyncAction', 'iAsyncOperation'])
        }
        break
      case 'scheduled':
        check('DynWinRtMethodHandle', ['invokeScheduled'])
        break
      case 'composition':
        check('DynWinRtMethodHandle', ['invokeComposed'])
        check('DynWinRtValue', ['castBase'])
        check('DynWinRtInterfacePlan', [], ['create'])
        check('DynWinRtMethodSig', ['bindSlot'])
        check('DynWinRtCompositionOwner', ['dispose', 'disconnect', 'takeError'])
        break
      case 'full-methods':
        check('DynWinRtMethodHandle', fullMethods)
        break
      default:
        mismatch(`unsupported native capability '${capability}'`)
    }
  }
}

function createWinrtSupport(runtime, version, capabilities) {
  requireWinrtSupport(runtime, version, capabilities)
  const scopeStorage = typeof AsyncLocalStorage === 'function' ? new AsyncLocalStorage() : null
  const runStorage = typeof AsyncLocalStorage === 'function' ? new AsyncLocalStorage() : null
  let fallbackScope = null
  let fallbackRun = null
  let activeScopeCount = 0
  const trackScope = Object.getOwnPropertyDescriptor(
    runtime.getRuntimeDiagnostics ?? {},
    Symbol.for('dynwinrt.trackProjectedScope'),
  )?.value
  const trackedScopes = new WeakMap()
  const scopePendingCancelled = new WeakMap()
  function getActiveScope() {
    if (activeScopeCount === 0) return null
    let scope = scopeStorage ? (scopeStorage.getStore() ?? null) : fallbackScope
    while (scope && scope._closed) scope = scope._parent
    return scope
  }
  function getActiveRun() {
    return runStorage ? (runStorage.getStore() ?? null) : fallbackRun
  }
  function setActiveScope(scope) {
    if (scopeStorage) scopeStorage.enterWith(scope)
    else fallbackScope = scope
  }
  function runInScope(scope, fn) {
    const target = scope && !scope.disposed && !scope._closed ? scope : null
    if (scopeStorage) return scopeStorage.run(target, fn)
    const previousScope = fallbackScope
    fallbackScope = target
    try {
      return fn()
    } finally {
      fallbackScope = previousScope
    }
  }
  function combineDisposeErrors(bodyError, disposeError) {
    if (typeof SuppressedError === 'function') {
      return new SuppressedError(
        disposeError,
        bodyError,
        'An error occurred while disposing a projection lifetime scope.',
      )
    }
    return bodyError
  }
  function assertSyncCallback(callback, label) {
    if (typeof callback !== 'function') {
      throw new TypeError(`${label}: expected a callback function`)
    }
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
  const isNativePromise =
    typeof utilTypes?.isPromise === 'function'
      ? (v) => utilTypes.isPromise(v)
      : (v) =>
          (typeof Promise === 'function' && v instanceof Promise) ||
          Object.prototype.toString.call(v) === '[object Promise]'
  function observeNativePromise(promise) {
    let ctor
    try {
      ctor = promise.constructor
    } catch {
      ctor = undefined
    }
    if (ctor === Promise) return promise
    return new Promise((resolve, reject) => {
      try {
        Promise.prototype.then.call(promise, resolve, reject)
      } catch (speciesError) {
        const ownDesc = Object.getOwnPropertyDescriptor(promise, 'constructor')
        const canShadow = ownDesc ? ownDesc.configurable === true : Object.isExtensible(promise)
        if (!canShadow) {
          reject(speciesError)
          return
        }
        try {
          Object.defineProperty(promise, 'constructor', {
            value: Promise,
            writable: true,
            enumerable: false,
            configurable: true,
          })
          Promise.prototype.then.call(promise, resolve, reject)
        } catch (fallbackError) {
          reject(fallbackError)
        } finally {
          try {
            if (ownDesc) Object.defineProperty(promise, 'constructor', ownDesc)
            else delete promise.constructor
          } catch {}
        }
      }
    })
  }
  function rejectThenableResult(value, label) {
    if (value !== null && (typeof value === 'object' || typeof value === 'function')) {
      if (isNativePromise(value)) {
        try {
          Promise.prototype.then.call(value, undefined, () => {})
        } catch {}
        throw new TypeError(`${label}: handlers must return synchronously, not a Promise/thenable`)
      }
      if (typeof value.then === 'function') {
        throw new TypeError(`${label}: handlers must return synchronously, not a Promise/thenable`)
      }
    }
  }
  function defineSymbolDispose(ctor, disposeFn, isClose = false) {
    if (typeof Symbol !== 'undefined' && typeof Symbol.dispose === 'symbol') {
      Object.defineProperty(ctor.prototype, Symbol.dispose, {
        value:
          (!isClose && disposeFn) ||
          function () {
            if (this._obj?.isNull()) return
            try {
              if (disposeFn) disposeFn.call(this)
              else this.close()
            } catch (error) {
              // Older native builds report the same lease guard as GenericFailure.
              if (
                error?.code === 'ERR_WINRT_MEMORY_BUFFER_IN_USE' ||
                (error?.code === 'GenericFailure' &&
                  error.message?.startsWith('Cannot close a WinRT IMemoryBuffer or IMemoryBufferReference while '))
              )
                throw error
              try {
                releaseProjected(this)
              } catch {}
              throw error
            }
            if (this._obj) releaseProjected(this)
          },
        writable: true,
        enumerable: false,
        configurable: true,
      })
    }
  }
  function trackProjectedValue(value, typeName) {
    if (activeScopeCount === 0) return value
    getActiveScope()?._track(value, typeName)
    return value
  }
  function withoutProjectedLifetimeScope(fn) {
    if (scopeStorage) return scopeStorage.run(null, fn)
    const previousScope = fallbackScope
    fallbackScope = null
    try {
      return fn()
    } finally {
      fallbackScope = previousScope
    }
  }
  function isObjectLike(value) {
    return value !== null && (typeof value === 'object' || typeof value === 'function')
  }
  const _typedArrayTag = Object.getOwnPropertyDescriptor(
    Object.getPrototypeOf(Uint8Array.prototype),
    Symbol.toStringTag,
  ).get
  function isTypedArray(value, tag) {
    return ArrayBuffer.isView(value) && _typedArrayTag.call(value) === tag
  }
  function removeTracking(scope, value) {
    const scopes = trackedScopes.get(value)
    if (!scopes) return
    scopes.delete(scope)
    if (scopes.size === 0) trackedScopes.delete(value)
  }
  function untrackProjectedValue(value) {
    const scopes = trackedScopes.get(value)
    if (!scopes) return
    for (const scope of [...scopes]) scope._untrack(value)
  }
  function castProjectedValueOwned(value, iid, typeName) {
    let projected
    try {
      projected = value.cast(iid)
    } catch (error) {
      try {
        value.release()
        untrackProjectedValue(value)
      } catch {}
      throw error
    }
    if (projected !== value) {
      try {
        value.release()
        untrackProjectedValue(value)
      } catch (error) {
        try {
          projected.release()
        } catch {}
        throw error
      }
    }
    return trackProjectedValue(projected, typeName)
  }
  function castProjectedValueBorrowed(value, iid, typeName) {
    return trackProjectedValue(value.cast(iid), typeName)
  }
  const castProjectedValue = castProjectedValueOwned
  function withTemporaryCast(obj, iid, fn) {
    const target = obj.cast(iid)
    try {
      return fn(target)
    } finally {
      target.release()
    }
  }
  function installInterfaceMixin(proto, ...sources) {
    for (const source of sources) {
      for (const key of Reflect.ownKeys(source)) {
        if (key === 'constructor' || Object.prototype.hasOwnProperty.call(proto, key)) continue
        Object.defineProperty(proto, key, Object.getOwnPropertyDescriptor(source, key))
      }
    }
  }
  let _fullMethodHandleProto = null

  function _releaseFallbackTemp(value) {
    if (typeof value?.release === 'function') {
      try {
        value.release()
      } catch {}
    }
  }
  function bindMethodHandle(method, DynWinRtValue) {
    if (!isObjectLike(method)) return method
    const proto = Object.getPrototypeOf(method)
    if (proto !== null && proto === _fullMethodHandleProto) return method
    if (_hasFullMethodHandleApi(method)) {
      if (proto !== null && proto !== Object.prototype) _fullMethodHandleProto = proto
      return method
    }
    const getString =
      typeof method.getString === 'function'
        ? (obj) => method.getString(obj)
        : (obj) => {
            const r = method.invoke(obj, [])
            try {
              return r.toString()
            } finally {
              _releaseFallbackTemp(r)
            }
          }
    const getI32 =
      typeof method.getI32 === 'function'
        ? (obj) => method.getI32(obj)
        : (obj) => {
            const r = method.invoke(obj, [])
            try {
              return r.toNumber()
            } finally {
              _releaseFallbackTemp(r)
            }
          }
    const getU32 =
      typeof method.getU32 === 'function'
        ? (obj) => method.getU32(obj)
        : (obj) => {
            const r = method.invoke(obj, [])
            try {
              return r.toNumber()
            } finally {
              _releaseFallbackTemp(r)
            }
          }
    const getI64 =
      typeof method.getI64 === 'function'
        ? (obj) => method.getI64(obj)
        : (obj) => {
            const r = method.invoke(obj, [])
            try {
              return r.toI64Bigint()
            } finally {
              _releaseFallbackTemp(r)
            }
          }
    const getU64 =
      typeof method.getU64 === 'function'
        ? (obj) => method.getU64(obj)
        : (obj) => {
            const r = method.invoke(obj, [])
            try {
              return r.toU64Bigint()
            } finally {
              _releaseFallbackTemp(r)
            }
          }
    const getF32 =
      typeof method.getF32 === 'function'
        ? (obj) => method.getF32(obj)
        : (obj) => {
            const r = method.invoke(obj, [])
            try {
              return r.toF64()
            } finally {
              _releaseFallbackTemp(r)
            }
          }
    const getF64 =
      typeof method.getF64 === 'function'
        ? (obj) => method.getF64(obj)
        : (obj) => {
            const r = method.invoke(obj, [])
            try {
              return r.toF64()
            } finally {
              _releaseFallbackTemp(r)
            }
          }
    const getBool =
      typeof method.getBool === 'function'
        ? (obj) => method.getBool(obj)
        : (obj) => {
            const r = method.invoke(obj, [])
            try {
              return r.toBool()
            } finally {
              _releaseFallbackTemp(r)
            }
          }
    const getObj = typeof method.getObj === 'function' ? (obj) => method.getObj(obj) : (obj) => method.invoke(obj, [])
    const invokeHstring =
      typeof method.invokeHstring === 'function'
        ? (obj, a) => method.invokeHstring(obj, a)
        : (obj, a) => {
            const v = DynWinRtValue.hstring(a)
            try {
              return method.invoke(obj, [v])
            } finally {
              _releaseFallbackTemp(v)
            }
          }
    const invokeObj =
      typeof method.invokeObj === 'function'
        ? (obj, a) => method.invokeObj(obj, a)
        : (obj, a) => method.invoke(obj, [a])
    return {
      invoke: (obj, args) => method.invoke(obj, args),
      invokeAll: (obj, args) => method.invokeAll(obj, args),
      invokeScheduled: (obj, args) => method.invokeScheduled(obj, args),
      invokeComposed: (...args) => method.invokeComposed(...args),
      getString,
      getI32,
      getU32,
      getI64,
      getU64,
      getF32,
      getF64,
      getBool,
      getObj,
      getStringOnIid:
        typeof method.getStringOnIid === 'function'
          ? (obj, iid) => method.getStringOnIid(obj, iid)
          : (obj, iid) => withTemporaryCast(obj, iid, getString),
      getI32OnIid:
        typeof method.getI32OnIid === 'function'
          ? (obj, iid) => method.getI32OnIid(obj, iid)
          : (obj, iid) => withTemporaryCast(obj, iid, getI32),
      getBoolOnIid:
        typeof method.getBoolOnIid === 'function'
          ? (obj, iid) => method.getBoolOnIid(obj, iid)
          : (obj, iid) => withTemporaryCast(obj, iid, getBool),
      getU32OnIid:
        typeof method.getU32OnIid === 'function'
          ? (obj, iid) => method.getU32OnIid(obj, iid)
          : (obj, iid) => withTemporaryCast(obj, iid, getU32),
      getF64OnIid:
        typeof method.getF64OnIid === 'function'
          ? (obj, iid) => method.getF64OnIid(obj, iid)
          : (obj, iid) => withTemporaryCast(obj, iid, getF64),
      getObjOnIid:
        typeof method.getObjOnIid === 'function'
          ? (obj, iid) => method.getObjOnIid(obj, iid)
          : (obj, iid) => withTemporaryCast(obj, iid, getObj),
      setHstring:
        typeof method.setHstring === 'function'
          ? (obj, val) => method.setHstring(obj, val)
          : (obj, val) => {
              const v = DynWinRtValue.hstring(val)
              try {
                method.invoke(obj, [v])
              } finally {
                _releaseFallbackTemp(v)
              }
            },
      setBool:
        typeof method.setBool === 'function'
          ? (obj, val) => method.setBool(obj, val)
          : (obj, val) => {
              const v = DynWinRtValue.boolValue(val)
              try {
                method.invoke(obj, [v])
              } finally {
                _releaseFallbackTemp(v)
              }
            },
      setI32:
        typeof method.setI32 === 'function'
          ? (obj, val) => method.setI32(obj, val)
          : (obj, val) => {
              const v = DynWinRtValue.i32(val)
              try {
                method.invoke(obj, [v])
              } finally {
                _releaseFallbackTemp(v)
              }
            },
      setU32:
        typeof method.setU32 === 'function'
          ? (obj, val) => method.setU32(obj, val)
          : (obj, val) => {
              const v = DynWinRtValue.u32(val)
              try {
                method.invoke(obj, [v])
              } finally {
                _releaseFallbackTemp(v)
              }
            },
      setI64:
        typeof method.setI64 === 'function'
          ? (obj, val) => method.setI64(obj, val)
          : (obj, val) => {
              const v = DynWinRtValue.i64(val)
              try {
                method.invoke(obj, [v])
              } finally {
                _releaseFallbackTemp(v)
              }
            },
      setU64:
        typeof method.setU64 === 'function'
          ? (obj, val) => method.setU64(obj, val)
          : (obj, val) => {
              const v = DynWinRtValue.u64(val)
              try {
                method.invoke(obj, [v])
              } finally {
                _releaseFallbackTemp(v)
              }
            },
      setF32:
        typeof method.setF32 === 'function'
          ? (obj, val) => method.setF32(obj, val)
          : (obj, val) => {
              const v = DynWinRtValue.f32(val)
              try {
                method.invoke(obj, [v])
              } finally {
                _releaseFallbackTemp(v)
              }
            },
      setF64:
        typeof method.setF64 === 'function'
          ? (obj, val) => method.setF64(obj, val)
          : (obj, val) => {
              const v = DynWinRtValue.f64(val)
              try {
                method.invoke(obj, [v])
              } finally {
                _releaseFallbackTemp(v)
              }
            },
      setObj:
        typeof method.setObj === 'function'
          ? (obj, val) => method.setObj(obj, val)
          : (obj, val) => {
              method.invoke(obj, [val])
            },
      invokeHstring,
      invokeHstringToString:
        typeof method.invokeHstringToString === 'function'
          ? (obj, a) => method.invokeHstringToString(obj, a)
          : (obj, a) => {
              const r = invokeHstring(obj, a)
              try {
                return r.toString()
              } finally {
                _releaseFallbackTemp(r)
              }
            },
      invoke2Hstring:
        typeof method.invoke2Hstring === 'function'
          ? (obj, a, b) => method.invoke2Hstring(obj, a, b)
          : (obj, a, b) => {
              const va = DynWinRtValue.hstring(a)
              let vb
              try {
                vb = DynWinRtValue.hstring(b)
                return method.invoke(obj, [va, vb])
              } finally {
                if (vb !== undefined) _releaseFallbackTemp(vb)
                _releaseFallbackTemp(va)
              }
            },
      invokeI32:
        typeof method.invokeI32 === 'function'
          ? (obj, a) => method.invokeI32(obj, a)
          : (obj, a) => {
              const v = DynWinRtValue.i32(a)
              try {
                return method.invoke(obj, [v])
              } finally {
                _releaseFallbackTemp(v)
              }
            },
      invokeU32:
        typeof method.invokeU32 === 'function'
          ? (obj, a) => method.invokeU32(obj, a)
          : (obj, a) => {
              const v = DynWinRtValue.u32(a)
              try {
                return method.invoke(obj, [v])
              } finally {
                _releaseFallbackTemp(v)
              }
            },
      invokeF64:
        typeof method.invokeF64 === 'function'
          ? (obj, a) => method.invokeF64(obj, a)
          : (obj, a) => {
              const v = DynWinRtValue.f64(a)
              try {
                return method.invoke(obj, [v])
              } finally {
                _releaseFallbackTemp(v)
              }
            },
      invokeBool:
        typeof method.invokeBool === 'function'
          ? (obj, a) => method.invokeBool(obj, a)
          : (obj, a) => {
              const v = DynWinRtValue.boolValue(a)
              try {
                return method.invoke(obj, [v])
              } finally {
                _releaseFallbackTemp(v)
              }
            },
      invokeObj,
      invokeObjToBool:
        typeof method.invokeObjToBool === 'function'
          ? (obj, a) => method.invokeObjToBool(obj, a)
          : (obj, a) => {
              const r = invokeObj(obj, a)
              try {
                return r.toBool()
              } finally {
                _releaseFallbackTemp(r)
              }
            },
    }
  }
  function bindFactoryMethodHandle(methodAt, name, iid, withFactory) {
    const slots = []
    return (slot) => {
      if (slots[slot]) return slots[slot]
      const method = methodAt(slot)
      return (slots[slot] =
        typeof method.bindFactory === 'function'
          ? method.bindFactory(name, iid)
          : new Proxy(
              {},
              {
                get:
                  (_, key) =>
                  (...args) =>
                    withFactory((factory) => method[key](factory, ...args)),
              },
            ))
    }
  }
  function withActivationFactory(Value, name, iid, invoke) {
    let factory
    if (typeof Value._cachedActivationFactory === 'function') {
      factory = Value._cachedActivationFactory(name, iid)
    } else {
      const base = Value.activationFactory(name)
      if (iid == null) factory = base
      else {
        try {
          factory = base.cast(iid)
        } finally {
          base.release()
        }
      }
    }
    try {
      return invoke(factory)
    } finally {
      factory.release()
    }
  }
  function withOwnedInputs(fn) {
    const owned = []
    const own = (value) => {
      owned.push(value)
      return value
    }
    try {
      return fn(own)
    } finally {
      for (let i = owned.length - 1; i >= 0; i--) {
        try {
          owned[i].release()
        } catch {}
      }
    }
  }
  // Keep these primitives in sync with the embedded lifetime.js fallback.
  function pack(carrier) {
    try {
      return carrier.toValue()
    } finally {
      carrier.release()
    }
  }
  // Arrays and reverse-call struct carriers support older addons without release.
  function tempValue(carrier) {
    try {
      return carrier.toValue()
    } finally {
      carrier.release?.()
    }
  }
  function box(Value, payload, type) {
    try {
      return Value.boxReference(payload, type())
    } finally {
      payload.release?.()
    }
  }
  function wrapRef(Value, value, makePayload, type, own) {
    if (value != null) {
      if (value instanceof Value) return value
      const raw = value._obj
      if (raw != null) return raw
    }
    const result = value == null ? Value.nullValue() : box(Value, makePayload(value), type)
    return own ? own(result) : result
  }
  function cast(Value, value, iid, own) {
    // A released handle also reports null. Let native dispatch reject it.
    if (value instanceof Value && value.isNull()) return value
    const view = value.cast(iid())
    return own ? own(view) : view
  }
  function unbox(value, project, read) {
    if (value.isNull()) return null
    const ref = project(value)
    try {
      return read ? read(ref) : ref.value
    } finally {
      releaseProjected(ref)
    }
  }
  const BOX_WITH_OWNERSHIP = Symbol.for('dynwinrt.toWinrtObjectWithOwnership')
  function boxOwnedObject(toWinrtObject, DynWinRtValue, value, own) {
    if (value === null) return own(DynWinRtValue.nullValue())
    const withOwnership = toWinrtObject?.[BOX_WITH_OWNERSHIP]
    if (typeof withOwnership === 'function') {
      const [boxed, owned] = withOwnership(value)
      return owned ? own(boxed) : boxed
    }
    if (typeof DynWinRtValue === 'function' && value instanceof DynWinRtValue) return value
    if (isObjectLike(value)) {
      const desc = Object.getOwnPropertyDescriptor(value, '_obj')
      if (
        desc &&
        'value' in desc &&
        isObjectLike(desc.value) &&
        (typeof DynWinRtValue !== 'function' || desc.value instanceof DynWinRtValue)
      )
        return desc.value
    }
    throw new TypeError(
      'Object auto-boxing requires a matching @microsoft/dynwinrt runtime with toWinrtObject ownership support.',
    )
  }
  const MAX_TIMEOUT_MS = 2147483647
  function nowMs() {
    return typeof performance !== 'undefined' && typeof performance.now === 'function' ? performance.now() : Date.now()
  }
  const bindAls =
    typeof AsyncLocalStorage?.snapshot === 'function'
      ? (fn) => {
          const snap = AsyncLocalStorage.snapshot()
          return (...args) => snap(fn, ...args)
        }
      : typeof AsyncResource?.bind === 'function'
        ? (fn) => AsyncResource.bind(fn)
        : (fn) => fn
  function isOpConfirmedTerminal(op, cancelFailed) {
    if (typeof op?.isTerminal === 'function') {
      try {
        return op.isTerminal() === true
      } catch {
        return false
      }
    }
    return !cancelFailed
  }
  function raceWithTimeout(promise, ms) {
    if (ms === undefined) return promise
    return new Promise((res, rej) => {
      let done = false
      let timer = null
      const deadline = nowMs() + ms
      const clear = () => {
        if (timer !== null) {
          clearTimeout(timer)
          timer = null
        }
      }
      const arm = () => {
        if (done) return
        const remaining = deadline - nowMs()
        if (remaining <= 0) {
          done = true
          clear()
          res(false)
          return
        }
        timer = setTimeout(
          () => {
            timer = null
            arm()
          },
          Math.min(remaining, MAX_TIMEOUT_MS),
        )
        if (typeof timer?.unref === 'function') timer.unref()
      }
      arm()
      promise.then(
        (value) => {
          if (!done) {
            done = true
            clear()
            res(value)
          }
        },
        (error) => {
          if (!done) {
            done = true
            clear()
            rej(error)
          }
        },
      )
    })
  }
  async function awaitAbortableAsync(signal, startOp, convertResult) {
    if (signal?.aborted) throw signal.reason
    const ownerScope = getActiveScope()
    const op = startOp()
    let settled = false
    let released = false
    let cancelFailed = false
    let cancelEntry = null
    let resolveDone
    const donePromise = new Promise((r) => {
      resolveDone = r
    })
    const releaseOp = () => {
      if (released) return
      released = true
      if (typeof op?.release === 'function') {
        try {
          op.release()
        } catch {}
      }
    }
    const markCancelled = () => {
      if (settled || cancelEntry || !ownerScope) return
      const set = scopePendingCancelled.get(ownerScope)
      if (!set) return
      cancelEntry = {
        isSettled: typeof op?.isTerminal === 'function' ? () => op.isTerminal() : () => settled && !cancelFailed,
        wait:
          typeof op?.waitTerminal === 'function'
            ? (ms) => (ms === undefined ? op.waitTerminal() : op.waitTerminal(ms))
            : (ms) =>
                raceWithTimeout(
                  donePromise.then(() => !cancelFailed),
                  ms,
                ),
        release: releaseOp,
      }
      set.add(cancelEntry)
    }
    const clearCancelled = () => {
      if (cancelEntry && ownerScope) {
        scopePendingCancelled.get(ownerScope)?.delete(cancelEntry)
        cancelEntry = null
      }
    }
    const onAbort = signal
      ? () => {
          markCancelled()
          try {
            op.cancel()
          } catch {
            cancelFailed = true
          }
        }
      : undefined
    try {
      if (onAbort) {
        signal.addEventListener('abort', onAbort, { once: true })
        if (signal.aborted) onAbort()
      }
      const value = await op.toPromise()
      return convertResult ? runInScope(ownerScope, () => convertResult(value)) : undefined
    } catch (error) {
      if (signal?.aborted) throw signal.reason
      throw error
    } finally {
      settled = true
      resolveDone()
      if (onAbort) signal.removeEventListener('abort', onAbort)
      const terminal = cancelEntry ? isOpConfirmedTerminal(op, cancelFailed) : true
      if (terminal) {
        clearCancelled()
        releaseOp()
      }
    }
  }
  function createProgressAsync(signal, startOp, convertResult, convertProgress) {
    if (signal?.aborted) {
      const rej = Promise.reject(signal.reason)
      rej.catch(() => {})
      const abortedAsync = Object.assign(rej, {
        progress(cb) {
          assertSyncCallback(cb, 'WinRT progress')
          return this
        },
        toPromise() {
          return rej
        },
        cancel() {},
        waitTerminal() {
          return Promise.resolve(true)
        },
      })
      Object.defineProperties(abortedAsync, {
        id: { get: () => 0, enumerable: true, configurable: true },
        status: { get: () => 2, enumerable: true, configurable: true },
        errorCode: { get: () => -2147467260, enumerable: true, configurable: true },
      })
      return abortedAsync
    }
    const ownerScope = getActiveScope()
    const op = startOp()
    let settled = false
    let released = false
    let attached = false
    let cancelFailed = false
    let nativeProgressRegistered = false
    let cancelEntry = null
    let cachedId
    let cachedStatus
    let cachedErrorCode
    const listeners = []
    let resolvePromise, rejectPromise
    const promise = new Promise((res, rej) => {
      resolvePromise = res
      rejectPromise = rej
    })
    const snapshotAsyncInfo = (fallbackStatus, fallbackErrorCode, forceDetach) => {
      if (cachedId === undefined) {
        if (!released && typeof op?.asyncId === 'function') {
          try {
            cachedId = op.asyncId()
          } catch {
            cachedId = 0
          }
        } else {
          cachedId = 0
        }
      }
      let liveStatus
      if (!released && typeof op?.asyncStatus === 'function') {
        try {
          liveStatus = op.asyncStatus()
        } catch {}
      }
      let liveErrorCode
      if (!released && typeof op?.asyncErrorCode === 'function') {
        try {
          liveErrorCode = op.asyncErrorCode()
        } catch {}
      }
      if (forceDetach && (liveStatus === undefined || liveStatus === 0)) {
        cachedStatus = fallbackStatus
        cachedErrorCode = fallbackErrorCode
        return
      }
      if (liveStatus !== undefined) cachedStatus = liveStatus
      else if (fallbackStatus !== undefined) cachedStatus = fallbackStatus
      if (liveErrorCode !== undefined) cachedErrorCode = liveErrorCode
      else if (fallbackErrorCode !== undefined) cachedErrorCode = fallbackErrorCode
    }
    const readAsyncId = () => {
      if (cachedId !== undefined) return cachedId
      if (!released && typeof op?.asyncId === 'function') {
        try {
          return (cachedId = op.asyncId())
        } catch {}
      }
      return 0
    }
    const readAsyncStatus = () => {
      if (!released && typeof op?.asyncStatus === 'function') {
        try {
          return op.asyncStatus()
        } catch {}
      }
      return cachedStatus ?? (settled ? 1 : 0)
    }
    const readAsyncErrorCode = () => {
      if (!released && typeof op?.asyncErrorCode === 'function') {
        try {
          return op.asyncErrorCode()
        } catch {}
      }
      return cachedErrorCode ?? 0
    }
    const releaseOp = (fallbackStatus, fallbackErrorCode, forceDetach = false) => {
      if (released) return
      snapshotAsyncInfo(fallbackStatus, fallbackErrorCode, forceDetach)
      released = true
      if (typeof op?.release === 'function') {
        try {
          op.release()
        } catch {}
      }
    }
    const clearCancelled = () => {
      if (cancelEntry && ownerScope) {
        scopePendingCancelled.get(ownerScope)?.delete(cancelEntry)
        cancelEntry = null
      }
    }
    const markCancelled = () => {
      if (settled || cancelEntry || !ownerScope) return
      const set = scopePendingCancelled.get(ownerScope)
      if (!set) return
      cancelEntry = {
        isSettled:
          typeof op?.isTerminal === 'function'
            ? () => op.isTerminal()
            : typeof op?.waitTerminal === 'function'
              ? () => false
              : () => settled && !cancelFailed,
        wait:
          typeof op?.waitTerminal === 'function'
            ? (ms) => (ms === undefined ? op.waitTerminal() : op.waitTerminal(ms))
            : (ms) =>
                raceWithTimeout(
                  promise.then(
                    () => !cancelFailed,
                    () => !cancelFailed,
                  ),
                  ms,
                ),
        release: () => releaseOp(2, -2147467260),
      }
      set.add(cancelEntry)
    }
    const onAbort = signal
      ? () => {
          markCancelled()
          try {
            op.cancel()
          } catch {
            cancelFailed = true
          }
        }
      : undefined
    const removeAbortListener = () => {
      if (onAbort) {
        try {
          signal.removeEventListener('abort', onAbort)
        } catch {}
      }
    }
    try {
      if (onAbort) {
        signal.addEventListener('abort', onAbort, { once: true })
        if (signal.aborted) onAbort()
      }
    } catch (error) {
      removeAbortListener()
      if (!cancelEntry || isOpConfirmedTerminal(op, cancelFailed)) {
        clearCancelled()
        releaseOp(3, typeof error?.hresult === 'number' ? error.hresult : -2147467259)
      }
      throw error
    }
    const attach = () => {
      if (attached || settled) return
      attached = true
      let rawPromise
      try {
        rawPromise = op.toPromise()
      } catch (error) {
        settled = true
        removeAbortListener()
        if (!cancelEntry || isOpConfirmedTerminal(op, cancelFailed)) {
          clearCancelled()
          releaseOp(3, typeof error?.hresult === 'number' ? error.hresult : -2147467259)
        }
        rejectPromise(error)
        return
      }
      rawPromise.then(
        (v) => {
          if (settled) return
          settled = true
          removeAbortListener()
          const terminal = !cancelEntry || isOpConfirmedTerminal(op, cancelFailed)
          if (terminal) clearCancelled()
          try {
            const converted = convertResult ? runInScope(ownerScope, () => convertResult(v)) : undefined
            if (terminal) releaseOp(1, 0)
            resolvePromise(converted)
          } catch (error) {
            if (terminal) releaseOp(3, typeof error?.hresult === 'number' ? error.hresult : -2147467259)
            rejectPromise(error)
          }
        },
        (e) => {
          if (settled) return
          settled = true
          removeAbortListener()
          const fallbackStatus = signal?.aborted || cancelEntry ? 2 : 3
          const fallbackHr =
            fallbackStatus === 2 ? -2147467260 : typeof e?.hresult === 'number' ? e.hresult : -2147467259
          if (!cancelEntry || isOpConfirmedTerminal(op, cancelFailed)) {
            clearCancelled()
            releaseOp(fallbackStatus, fallbackHr)
          }
          rejectPromise(signal?.aborted ? signal.reason : e)
        },
      )
    }
    Promise.resolve().then(attach)
    const asyncObj = Object.assign(promise, {
      progress(cb) {
        assertSyncCallback(cb, 'WinRT progress')
        if (settled) return this
        const bound = bindAls(cb)
        if (!nativeProgressRegistered) {
          op.onProgress((rawProgress) => {
            if (settled) {
              if (typeof rawProgress?.release === 'function') {
                try {
                  rawProgress.release()
                } catch {}
              }
              return
            }
            let value
            let releaseRaw = true
            try {
              value = convertProgress ? runInScope(ownerScope, () => convertProgress(rawProgress)) : rawProgress
              if (value === rawProgress || (isObjectLike(value) && value._obj === rawProgress)) {
                releaseRaw = false
              }
            } finally {
              if (releaseRaw && typeof rawProgress?.release === 'function') {
                try {
                  rawProgress.release()
                } catch {}
              }
            }
            for (const listener of [...listeners]) rejectThenableResult(listener(value), 'WinRT progress')
          })
          nativeProgressRegistered = true
        }
        listeners.push(bound)
        return this
      },
      toPromise() {
        return promise
      },
      waitTerminal(timeoutMs) {
        if (typeof op?.waitTerminal === 'function') {
          if (timeoutMs === 0 || attached || settled) {
            return timeoutMs === undefined ? op.waitTerminal() : op.waitTerminal(timeoutMs)
          }
          if (
            timeoutMs !== undefined &&
            (typeof timeoutMs !== 'number' ||
              !Number.isFinite(timeoutMs) ||
              timeoutMs < 0 ||
              timeoutMs > Number.MAX_SAFE_INTEGER)
          ) {
            return op.waitTerminal(timeoutMs)
          }
          return Promise.resolve().then(() =>
            timeoutMs === undefined ? op.waitTerminal() : op.waitTerminal(timeoutMs),
          )
        }
        return raceWithTimeout(
          promise.then(
            () => !cancelFailed,
            () => !cancelFailed,
          ),
          timeoutMs,
        )
      },
      cancel(options) {
        if (settled) return
        const force = Boolean(options && options.force)
        markCancelled()
        if (force) {
          let cancelSucceeded = false
          try {
            op.cancel({ force: true })
            cancelSucceeded = true
          } catch {
            cancelFailed = true
          }
          if (cancelSucceeded && typeof op?.isTerminal !== 'function' && typeof op?.waitTerminal !== 'function') {
            clearCancelled()
          }
          settled = true
          removeAbortListener()
          if (cancelSucceeded) releaseOp(2, -2147467260, true)
          const err = signal?.aborted
            ? signal.reason
            : Object.assign(new Error('Async operation was canceled (detached before native terminal completion)'), {
                code: 'ERR_WINRT_CANCELED',
              })
          rejectPromise(err)
          return
        }
        try {
          op.cancel()
        } catch {
          cancelFailed = true
        }
      },
    })
    Object.defineProperties(asyncObj, {
      id: { get: readAsyncId, enumerable: true, configurable: true },
      status: { get: readAsyncStatus, enumerable: true, configurable: true },
      errorCode: { get: readAsyncErrorCode, enumerable: true, configurable: true },
    })
    return asyncObj
  }
  const eventUnsubscribeSymbol = Symbol.for('dynwinrt.eventUnsubscribe')
  function createEventUnsubscribe(removeFn, token, target, eventName) {
    let unsubscribed = false,
      unsubscribing = false
    const unsub = () => {
      if (unsubscribed || unsubscribing) return
      unsubscribing = true
      try {
        removeFn(token)
        unsubscribed = true
        if (typeof token?.release === 'function') token.release()
      } finally {
        unsubscribing = false
      }
    }
    unsub[eventUnsubscribeSymbol] = { unsub, target, eventName }
    return unsub
  }
  function createOnceEvent(subscribeFn, callback, target, eventName) {
    assertSyncCallback(callback, eventName ? `WinRT event ${eventName}` : 'WinRT event')
    let unsub,
      fired = false
    unsub = subscribeFn((...args) => {
      if (fired) return
      fired = true
      if (unsub) unsub()
      return callback(...args)
    })
    if (fired) unsub()
    const cancel = () => {
      fired = true
      unsub()
    }
    cancel[eventUnsubscribeSymbol] = { unsub: cancel, target, eventName }
    return cancel
  }
  function removeEventToken(token, removeFn, errorMessage, target, eventName) {
    if (typeof token === 'function') {
      const entry = token[eventUnsubscribeSymbol]
      if (typeof entry === 'function') {
        entry()
        return
      }
      if (entry && typeof entry.unsub === 'function') {
        if (
          (entry.target !== undefined && entry.target !== target) ||
          (entry.eventName !== undefined && entry.eventName !== eventName)
        ) {
          throw new TypeError(
            errorMessage ||
              `off${eventName} expects the unsubscribe function returned by on${eventName}/once${eventName} or a raw DynWinRtValue registration token`,
          )
        }
        entry.unsub()
        return
      }
      throw new TypeError(
        errorMessage ||
          `off${eventName} expects the unsubscribe function returned by on${eventName}/once${eventName} or a raw DynWinRtValue registration token`,
      )
    }
    removeFn(token)
  }
  function subscribeEvent(addFn, removeFn, receiver, eventName, handler) {
    let token
    try {
      token = addFn(handler)
    } finally {
      handler.release()
    }
    return createEventUnsubscribe(removeFn, token, receiver, eventName)
  }
  function subscribeEventCast(receiver, iid, getMethod, addSlot, remSlot, eventName, handler) {
    const addFn = (h) => withTemporaryCast(receiver._obj, iid, (t) => getMethod(addSlot).invoke(t, [h]))
    const remFn =
      remSlot == null
        ? (tok) => receiver['off' + eventName](tok)
        : (tok) => withTemporaryCast(receiver._obj, iid, (t) => getMethod(remSlot).invoke(t, [tok]))
    return subscribeEvent(addFn, remFn, receiver, eventName, handler)
  }
  function makeLegacyEventHandler(
    DynWinRtValue,
    DynWinRtDelegate,
    callback,
    label,
    getIid,
    getParamTypes,
    wrappedCb,
    createFallback,
    guard,
  ) {
    if (typeof callback === 'function' && !(callback._obj instanceof DynWinRtValue)) {
      assertSyncCallback(callback, label)
      if (guard) guard()
      const owner = DynWinRtDelegate.create(getIid(), getParamTypes(), (...args) => {
        if (activeScopeCount) {
          for (const arg of args) {
            if (arg instanceof DynWinRtValue) trackProjectedValue(arg, label)
          }
        }
        return wrappedCb(...args)
      })
      try {
        return owner.toValue()
      } finally {
        owner.release()
      }
    }
    return createFallback(callback)
  }
  function subscribeLegacyEvent(
    addFn,
    removeFn,
    receiver,
    eventName,
    DynWinRtValue,
    DynWinRtDelegate,
    callback,
    label,
    getIid,
    getParamTypes,
    wrappedCb,
    createFallback,
    guard,
  ) {
    return subscribeEvent(
      addFn,
      removeFn,
      receiver,
      eventName,
      makeLegacyEventHandler(
        DynWinRtValue,
        DynWinRtDelegate,
        callback,
        label,
        getIid,
        getParamTypes,
        wrappedCb,
        createFallback,
        guard,
      ),
    )
  }
  function subscribeLegacyEventCast(
    receiver,
    iid,
    getMethod,
    addSlot,
    remSlot,
    eventName,
    DynWinRtValue,
    DynWinRtDelegate,
    callback,
    label,
    getIid,
    getParamTypes,
    wrappedCb,
    createFallback,
    guard,
  ) {
    return subscribeEventCast(
      receiver,
      iid,
      getMethod,
      addSlot,
      remSlot,
      eventName,
      makeLegacyEventHandler(
        DynWinRtValue,
        DynWinRtDelegate,
        callback,
        label,
        getIid,
        getParamTypes,
        wrappedCb,
        createFallback,
        guard,
      ),
    )
  }
  function removeEventTokenCast(receiver, iid, getMethod, remSlot, token, errorMessage, eventName) {
    removeEventToken(
      token,
      (tok) => withTemporaryCast(receiver._obj, iid, (t) => getMethod(remSlot).invoke(t, [tok])),
      errorMessage,
      receiver,
      eventName,
    )
  }
  function createWinRtMapIterMeta(DynWinRtType, DynWinRtMethodSig, WinGuid, keyAbi, valAbi) {
    const kvpType = DynWinRtType.parameterized(WinGuid.parse('02b51929-c1c4-4a7e-8940-0312b5c18500'), [keyAbi, valAbi])
    const iterType = DynWinRtType.parameterized(WinGuid.parse('6a79e863-4300-459a-9966-cbb660963ee1'), [kvpType])
    const iterableType = DynWinRtType.parameterized(WinGuid.parse('faa585ea-6214-4217-afda-7f46de5869b3'), [kvpType])
    const iterableIid = iterableType.iid()
    const kvp = DynWinRtType.registerInterface('IKeyValuePair', kvpType.iid())
      .addMethod('get_Key', new DynWinRtMethodSig().addOut(keyAbi))
      .addMethod('get_Value', new DynWinRtMethodSig().addOut(valAbi))
    const iterator = DynWinRtType.registerInterface('IIterator', iterType.iid())
      .addMethod('get_Current', new DynWinRtMethodSig().addOut(kvpType))
      .addMethod('get_HasCurrent', new DynWinRtMethodSig().addOut(DynWinRtType.boolType()))
      .addMethod('MoveNext', new DynWinRtMethodSig().addOut(DynWinRtType.boolType()))
      .addMethod(
        'GetMany',
        new DynWinRtMethodSig().addOutFill(DynWinRtType.arrayType(kvpType)).addOut(DynWinRtType.u32()),
      )
    const iterable = DynWinRtType.registerInterface('IIterable', iterableIid).addMethod(
      'First',
      new DynWinRtMethodSig().addOut(iterType),
    )
    const _first = iterable.method(6)
    const _current = iterator.method(6)
    const _hasCurrent = iterator.method(7)
    const _moveNext = iterator.method(8)
    const _kvpMethods = []
    const _kvp = {
      method(slot) {
        return (_kvpMethods[slot] ??= kvp.method(slot))
      },
    }
    return { _iterableIid: iterableIid, _first, _current, _hasCurrent, _moveNext, _kvp }
  }
  function* iterateWinRtMap(obj, getMeta, readEntry) {
    const { _iterableIid, _first, _current, _hasCurrent, _moveNext, _kvp } = getMeta()
    const src = obj.cast(_iterableIid)
    let it
    try {
      it = typeof _first.getObj === 'function' ? _first.getObj(src) : _first.invoke(src, [])
    } finally {
      src.release()
    }
    if (it.isNull()) return
    try {
      const hasCurrent =
        typeof _hasCurrent.getBool === 'function'
          ? () => _hasCurrent.getBool(it)
          : () => _hasCurrent.invoke(it, []).toBool()
      const getCurrent =
        typeof _current.getObj === 'function' ? () => _current.getObj(it) : () => _current.invoke(it, [])
      const moveNext =
        typeof _moveNext.getBool === 'function' ? () => _moveNext.getBool(it) : () => _moveNext.invoke(it, []).toBool()
      while (hasCurrent()) {
        const pair = getCurrent()
        let item
        try {
          if (pair.isNull()) break
          item = readEntry(_kvp, pair)
        } finally {
          pair.release()
        }
        yield item
        if (!moveNext()) break
      }
    } finally {
      it.release()
    }
  }
  function projectOwnedDelegate(value, fromValue) {
    if (value.isNull()) return null
    let projected
    try {
      projected = fromValue(value)
    } catch (error) {
      try {
        value.release()
      } catch {}
      throw error
    }
    try {
      value.release()
    } catch (error) {
      if (projected !== null) {
        try {
          releaseProjected(projected)
        } catch {}
      }
      throw error
    }
    return projected
  }
  // Key field acquisitions by their result so reentrant calls during Current stay independent.
  let pendingStep
  function releaseOutput(item, fields) {
    const owned = fields?.get(item)
    if (owned) {
      releaseOutput(owned)
    } else if (Array.isArray(item)) {
      for (const element of item) releaseOutput(element, fields)
    } else if (item?._obj || typeof item?.release === 'function') {
      try {
        releaseProjected(item)
      } catch {}
    }
  }
  function trackOwnedOutputs(items) {
    if (!activeScopeCount) return
    for (const item of items) {
      if (Array.isArray(item)) trackOwnedOutputs(item)
      else if (typeof item?.release === 'function' && !item._obj) trackProjectedValue(item, 'Object')
    }
  }
  function unboxed(source, result, Value, scope = getActiveScope()) {
    if (!scope || result === source) return result
    if (Array.isArray(result)) {
      for (const child of result) unboxed(source, child, Value, scope)
    } else if (result instanceof Value) {
      scope._track(result, 'Object')
    } else if (result && Object.hasOwn(result, 'propertyType')) {
      unboxed(source, result.value, Value, scope)
    }
    return result
  }
  function consumeMapValue(source, result, Value) {
    try {
      const owners = trackedScopes.get(source)
      if (owners) for (const scope of owners) unboxed(source, result, Value, scope)
    } finally {
      releaseProjected(source)
    }
  }
  function step(it) {
    if (!it.hasCurrent) return { value: undefined, done: true }
    const previous = pendingStep
    const pending = {}
    let value
    pendingStep = pending
    try {
      value = it.current
    } finally {
      pendingStep = previous
    }
    try {
      it.moveNext()
    } catch (error) {
      releaseOutput(value, pending.fields)
      throw error
    }
    return { value, done: false }
  }
  function iter(it) {
    function finish() {
      const current = it
      it = null
      if (current) releaseProjected(current)
    }
    return {
      [Symbol.iterator]() {
        return this
      },
      next() {
        try {
          if (it) {
            const step = it.next()
            if (!step.done) return step
          }
        } catch (error) {
          finish()
          throw error
        }
        return this.return()
      },
      return(value) {
        finish()
        return { value, done: true }
      },
      throw(error) {
        finish()
        throw error
      },
    }
  }
  // Generated unpackers share the enclosing result's rollback boundary.
  function projectStructFields(read, parent) {
    if (typeof parent === 'function') return read(parent)
    const fields = []
    try {
      const result = read((value) => {
        fields.push(value)
        return value
      })
      trackOwnedOutputs(fields)
      if (pendingStep) (pendingStep.fields ??= new Map()).set(result, fields)
      return result
    } catch (error) {
      while (fields.length) releaseOutput(fields.pop())
      throw error
    }
  }
  function projectOwnedValues(values, read, limit = values.length) {
    // A reader borrows its slot unless it returns the same handle or takes it for nested cleanup.
    const results = []
    const rollback = []
    const own = (value) => {
      rollback.push(value)
      return value
    }
    try {
      for (let i = 0; i < values.length && i < limit; i++) {
        const value = values[i]
        const before = rollback.length
        const item = read(value, i, own)
        if (rollback.length === before) own(item)
        else if (pendingStep) (pendingStep.fields ??= new Map()).set(item, rollback.slice(before))
        results.push(item)
        if (item === value || item?._obj === value) values[i] = undefined
      }
      trackOwnedOutputs(rollback)
      return results
    } catch (error) {
      while (rollback.length) releaseOutput(rollback.pop())
      throw error
    } finally {
      for (const value of values) {
        try {
          value?.release()
        } catch {}
      }
    }
  }
  function projectOwnedOutputs(values, readers, countIndex) {
    const result = projectOwnedValues(
      values,
      (v, i, own) => {
        const take = () => {
          values[i] = undefined
          return v
        }
        return readers[i](v, take, countIndex === undefined ? undefined : values[countIndex].toNumber(), own)
      },
      readers.length,
    )
    return result.length === 1 ? result[0] : result
  }
  function consumeOwnedArrayValue(raw, read) {
    let elements
    try {
      try {
        if (!read && typeof raw.arrayValues === 'function') elements = raw.arrayValues()
        else {
          const array = raw.asArray()
          try {
            if (read) return read(array)
            elements = array.toValues()
          } finally {
            array.release?.()
          }
        }
        return elements
      } finally {
        raw.release()
      }
    } catch (error) {
      releaseOutput(elements)
      throw error
    }
  }
  function projectOwnedArrayValue(raw, read, limit) {
    return projectOwnedValues(consumeOwnedArrayValue(raw), read, limit)
  }
  function projectOwnedDelegateArray(arrayValue, fromValue, limit) {
    return projectOwnedArrayValue(arrayValue, (v) => (v.isNull() ? null : fromValue(v)), limit)
  }
  function projectAs(value, type) {
    const source = isObjectLike(value) && '_obj' in value ? value._obj : value
    if (!isObjectLike(source)) throw new TypeError('projectAs requires a projected value or wrapper.')
    if (!isObjectLike(type) || typeof type._fromNativeBorrowed !== 'function') {
      throw new TypeError('projectAs requires a generated runtime class or interface type.')
    }
    const projected = type._fromNativeBorrowed(source)
    if (!isObjectLike(projected) || !('_obj' in projected)) {
      throw new TypeError('The generated type returned an invalid projection.')
    }
    return projected
  }
  function releaseOneProjected(value) {
    if (value === null || value === undefined) return
    if (!isObjectLike(value)) {
      throw new TypeError('releaseProjected requires a generated projected wrapper or DynWinRtValue.')
    }
    if ('_obj' in value) {
      const projected = value._obj
      if (!isObjectLike(projected) || typeof projected.release !== 'function') {
        throw new TypeError('The projected wrapper does not contain a releasable native value.')
      }
      projected.release()
      untrackProjectedValue(projected)
      return
    }
    if (typeof value.release === 'function') {
      value.release()
      untrackProjectedValue(value)
      return
    }
    throw new TypeError('releaseProjected requires a generated projected wrapper or DynWinRtValue.')
  }
  function releaseProjected(...values) {
    let firstError
    let hasError = false
    for (const value of values) {
      try {
        releaseOneProjected(value)
      } catch (error) {
        if (!hasError) {
          hasError = true
          firstError = error
        }
      }
    }
    if (hasError) throw firstError
  }
  const ProjectedLifetimeErrorCode = Object.freeze({
    SCOPE_DISPOSED: 'DYNWINRT_SCOPE_DISPOSED',
    SCOPE_LIFO_VIOLATION: 'DYNWINRT_SCOPE_LIFO_VIOLATION',
    SCOPE_PENDING_ASYNC: 'DYNWINRT_SCOPE_PENDING_ASYNC',
    SCOPE_ASYNC_TIMEOUT: 'DYNWINRT_SCOPE_ASYNC_TIMEOUT',
  })
  function createScopeError(code, message) {
    return Object.assign(new Error(message), { code })
  }
  function createProjectedLifetimeScopeImpl(activate, treeParent = null) {
    const previousScope = activate ? getActiveScope() : null
    const ownerRun = activate ? getActiveRun() : null
    const managed = !activate
    const registry = new Map()
    const pendingCancelled = new Set()
    const activeRuns = new Set()
    const lifoChildren = new Set()
    const treeChildren = new Set()
    let disposed = false
    let disposing = false
    let finalizePending = false
    let closed = false
    let parentTracked = false
    let runTracked = false
    let treeParentTracked = false
    let activeCounted = false
    let untrackScope
    const releaseActiveCount = () => {
      if (activeCounted) {
        activeCounted = false
        if (activeScopeCount > 0) activeScopeCount -= 1
        untrackScope?.(releaseActiveCount)
      }
    }
    const finalizeScope = () => {
      finalizePending = false
      releaseActiveCount()
      const parentToNotify = treeParentTracked ? treeParent : null
      if (treeParentTracked) {
        treeParentTracked = false
        treeParent._removeTreeChild(scope)
      }
      disposed = true
      parentToNotify?._tryFinalize?.()
    }
    const pruneOwnPendingCancelled = () => {
      for (const entry of [...pendingCancelled]) {
        let done = false
        try {
          done = entry.isSettled() === true
        } catch {
          done = false
        }
        if (done) {
          pendingCancelled.delete(entry)
          try {
            entry.release?.()
          } catch {}
        }
      }
      return pendingCancelled.size
    }
    const checkOwnLifo = () => {
      if (!managed && !closed && (getActiveScope() !== scope || lifoChildren.size > 0)) {
        throw createScopeError(
          ProjectedLifetimeErrorCode.SCOPE_LIFO_VIOLATION,
          'Projection lifetime scopes must be disposed in LIFO order.',
        )
      }
    }
    const checkLifo = () => {
      if (!closed && ((!managed && getActiveScope() !== scope) || scope._hasActiveLifoChild())) {
        throw createScopeError(
          ProjectedLifetimeErrorCode.SCOPE_LIFO_VIOLATION,
          'Projection lifetime scopes must be disposed in LIFO order.',
        )
      }
    }
    const assertNotInsideOwnRun = () => {
      for (let cur = getActiveRun(); cur; cur = cur.parentRun) {
        if (scope._containsRun(cur)) {
          throw createScopeError(
            ProjectedLifetimeErrorCode.SCOPE_PENDING_ASYNC,
            'Cannot call disposeAsync() on a projection lifetime scope from inside its own active scope.run() callback.',
          )
        }
      }
    }
    const drainOwnActiveRuns = async (deadline, onBeforeConsume) => {
      while (activeRuns.size > 0) {
        const snapshot = [...activeRuns]
        for (const entry of snapshot) {
          if (entry.isSettled()) {
            onBeforeConsume()
            activeRuns.delete(entry)
            continue
          }
          for (let cur = getActiveRun(); cur; cur = cur.parentRun) {
            if (cur === entry) {
              throw createScopeError(
                ProjectedLifetimeErrorCode.SCOPE_PENDING_ASYNC,
                'Cannot call disposeAsync() on a projection lifetime scope from inside its own active scope.run() callback.',
              )
            }
          }
          const remaining = deadline === undefined ? undefined : Math.max(0, deadline - nowMs())
          const settled = await entry.wait(remaining)
          onBeforeConsume()
          if (settled !== true) {
            throw createScopeError(
              ProjectedLifetimeErrorCode.SCOPE_ASYNC_TIMEOUT,
              'Timed out waiting for an active async callback in a projection lifetime scope to settle before disposing.',
            )
          }
          activeRuns.delete(entry)
        }
      }
    }
    const drainOwnPendingCancelled = async (deadline, onBeforeConsume) => {
      while (pendingCancelled.size > 0) {
        const snapshot = [...pendingCancelled]
        for (const entry of snapshot) {
          let alreadyDone = false
          try {
            alreadyDone = entry.isSettled() === true
          } catch {
            alreadyDone = false
          }
          if (alreadyDone) {
            onBeforeConsume()
            pendingCancelled.delete(entry)
            try {
              entry.release?.()
            } catch {}
            continue
          }
          const remaining = deadline === undefined ? undefined : Math.max(0, deadline - nowMs())
          const settled = await entry.wait(remaining)
          onBeforeConsume()
          if (settled !== true) {
            throw createScopeError(
              ProjectedLifetimeErrorCode.SCOPE_ASYNC_TIMEOUT,
              'Timed out waiting for a cancelled WinRT async operation to reach terminal state before disposing projection lifetime scope.',
            )
          }
          pendingCancelled.delete(entry)
          try {
            entry.release?.()
          } catch {}
        }
      }
    }
    const scope = {
      get disposed() {
        return disposed
      },
      get _disposing() {
        return disposing
      },
      get _closed() {
        return closed
      },
      get _parent() {
        return previousScope ?? treeParent ?? null
      },
      _tryFinalize() {
        if (
          !disposed &&
          !disposing &&
          finalizePending &&
          treeChildren.size === 0 &&
          registry.size === 0 &&
          lifoChildren.size === 0
        ) {
          finalizeScope()
        }
      },
      _pendingCancelledCount() {
        if (disposed) return 0
        let count = pruneOwnPendingCancelled()
        for (const child of [...treeChildren]) {
          count += child._pendingCancelledCount()
        }
        for (const child of [...lifoChildren]) {
          count += child._pendingCancelledCount()
        }
        return count
      },
      _activeRunCount() {
        if (disposed) return 0
        let count = activeRuns.size
        for (const child of [...treeChildren]) {
          count += child._activeRunCount()
        }
        for (const child of [...lifoChildren]) {
          count += child._activeRunCount()
        }
        return count
      },
      _containsRun(runEntry) {
        if (activeRuns.has(runEntry)) return true
        for (const child of treeChildren) {
          if (child._containsRun(runEntry)) return true
        }
        for (const child of lifoChildren) {
          if (child._containsRun(runEntry)) return true
        }
        return false
      },
      get pendingAsyncCount() {
        if (disposed) return 0
        return scope._pendingCancelledCount() + scope._activeRunCount()
      },
      get hasPendingAsync() {
        return scope.pendingAsyncCount > 0
      },
      _addChild(child) {
        lifoChildren.add(child)
      },
      _removeChild(child) {
        lifoChildren.delete(child)
      },
      _hasActiveLifoChild() {
        if (lifoChildren.size > 0) return true
        for (const child of treeChildren) {
          if (child._hasActiveLifoChild()) return true
        }
        return false
      },
      _hasActiveRun() {
        if (activeRuns.size > 0) return true
        for (const child of treeChildren) {
          if (child._hasActiveRun()) return true
        }
        for (const child of lifoChildren) {
          if (child._hasActiveRun()) return true
        }
        return false
      },
      _addTreeChild(child) {
        treeChildren.add(child)
      },
      _removeTreeChild(child) {
        treeChildren.delete(child)
      },
      _unwindLeakedLifo(fallbackParent) {
        for (const child of [...lifoChildren].reverse()) {
          child._unwindLeakedLifo(scope)
        }
        if (runTracked) {
          runTracked = false
          ownerRun.lifoChildren.delete(scope)
        }
        const adoptParent = previousScope && !previousScope.disposed ? previousScope : fallbackParent
        if (parentTracked) {
          parentTracked = false
          previousScope._removeChild(scope)
        }
        if (!treeParentTracked && adoptParent && adoptParent !== scope && !adoptParent.disposed) {
          treeParent = adoptParent
          treeParent._addTreeChild(scope)
          treeParentTracked = true
        }
        if (!closed) {
          const wasActive = getActiveScope() === scope
          closed = true
          if (!managed && wasActive) setActiveScope(previousScope)
          releaseActiveCount()
        }
        if (scope.pendingAsyncCount === 0 && !disposed && !disposing) {
          try {
            scope.dispose()
          } catch {}
        }
      },
      async _drainPendingAsync(deadline, onBeforeConsume) {
        if (disposed) return
        for (const child of [...treeChildren].reverse()) {
          await child._drainPendingAsync(deadline, onBeforeConsume)
        }
        for (const child of [...lifoChildren].reverse()) {
          await child._drainPendingAsync(deadline, onBeforeConsume)
        }
        await drainOwnActiveRuns(deadline, onBeforeConsume)
        await drainOwnPendingCancelled(deadline, onBeforeConsume)
      },
      createChildScope() {
        if (disposed || closed) {
          throw createScopeError(
            ProjectedLifetimeErrorCode.SCOPE_DISPOSED,
            'Cannot create a child scope on a disposed projection scope.',
          )
        }
        return createProjectedLifetimeScopeImpl(false, scope)
      },
      run(fn) {
        if (typeof fn !== 'function') {
          throw new TypeError('ProjectedLifetimeScope.run: expected a callback function')
        }
        if (disposed || closed) {
          throw createScopeError(
            ProjectedLifetimeErrorCode.SCOPE_DISPOSED,
            'Cannot run a callback in a disposed projection scope.',
          )
        }
        let runSettled = false
        let resolveRunDone
        const runDonePromise = new Promise((r) => {
          resolveRunDone = r
        })
        const runLifoChildren = new Set()
        const finishRun = () => {
          if (runSettled) return
          runSettled = true
          activeRuns.delete(runEntry)
          resolveRunDone(true)
        }
        const unwindRunLifo = () => {
          const leaked = [...runLifoChildren]
          for (let i = leaked.length - 1; i >= 0; i--) {
            leaked[i]._unwindLeakedLifo(scope)
          }
          runLifoChildren.clear()
          return leaked.length
        }
        const runEntry = {
          scope,
          parentRun: getActiveRun(),
          lifoChildren: runLifoChildren,
          get settled() {
            return runSettled
          },
          isSettled: () => runSettled,
          wait: (ms) => (runSettled ? Promise.resolve(true) : raceWithTimeout(runDonePromise, ms)),
        }
        activeRuns.add(runEntry)
        let result
        let trackedPromise = null
        let isAsync = false
        const invoke = () => {
          result = fn(scope)
          if (result !== null && (typeof result === 'object' || typeof result === 'function')) {
            if (isNativePromise(result)) {
              isAsync = true
              if (!scopeStorage || !runStorage) {
                observeNativePromise(result).then(undefined, () => {})
                throw new TypeError(
                  'ProjectedLifetimeScope.run: async/thenable callbacks require Node.js AsyncLocalStorage (node:async_hooks)',
                )
              }
              trackedPromise = observeNativePromise(result)
            } else {
              const then = result.then
              if (typeof then === 'function') {
                isAsync = true
                if (!scopeStorage || !runStorage) {
                  throw new TypeError(
                    'ProjectedLifetimeScope.run: async/thenable callbacks require Node.js AsyncLocalStorage (node:async_hooks)',
                  )
                }
                trackedPromise = new Promise((resolve, reject) => {
                  then.call(result, resolve, reject)
                })
              }
            }
          }
        }
        try {
          if (scopeStorage && runStorage) {
            runStorage.run(runEntry, () => scopeStorage.run(scope, invoke))
          } else {
            const previousScope = fallbackScope
            const previousRun = fallbackRun
            fallbackScope = scope
            fallbackRun = runEntry
            try {
              invoke()
            } finally {
              fallbackScope = previousScope
              fallbackRun = previousRun
            }
          }
        } catch (error) {
          unwindRunLifo()
          finishRun()
          throw error
        }
        if (!isAsync) {
          const leakedCount = unwindRunLifo()
          finishRun()
          if (leakedCount > 0) {
            throw createScopeError(
              ProjectedLifetimeErrorCode.SCOPE_LIFO_VIOLATION,
              'Projection lifetime scopes created inside scope.run() must be disposed before run() returns.',
            )
          }
          return result
        }
        return (async () => {
          let value
          let failed = false
          let failure
          let leakedCount = 0
          try {
            try {
              value = await trackedPromise
            } catch (error) {
              failed = true
              failure = error
            }
            leakedCount = unwindRunLifo()
          } finally {
            finishRun()
          }
          if (failed) throw failure
          if (leakedCount > 0) {
            throw createScopeError(
              ProjectedLifetimeErrorCode.SCOPE_LIFO_VIOLATION,
              'Projection lifetime scopes created inside scope.run() must be disposed before run() settles.',
            )
          }
          return value
        })()
      },
      _track(value, typeName) {
        if (disposed || closed) {
          throw createScopeError(
            ProjectedLifetimeErrorCode.SCOPE_DISPOSED,
            'Cannot track values in a disposed projection scope.',
          )
        }
        if (registry.has(value)) return
        registry.set(value, typeName)
        let scopes = trackedScopes.get(value)
        if (!scopes) trackedScopes.set(value, (scopes = new Set()))
        scopes.add(scope)
      },
      _untrack(value) {
        registry.delete(value)
        removeTracking(scope, value)
      },
      dispose() {
        if (disposed || disposing) return
        checkLifo()
        const cancelledCount = scope._pendingCancelledCount()
        const activeRunCount = scope._activeRunCount()
        if (cancelledCount > 0) {
          throw createScopeError(
            ProjectedLifetimeErrorCode.SCOPE_PENDING_ASYNC,
            'Cannot dispose projection lifetime scope while a cancelled WinRT async operation is still winding down; await completion or disposeAsync() and retry.',
          )
        }
        if (activeRunCount > 0) {
          throw createScopeError(
            ProjectedLifetimeErrorCode.SCOPE_PENDING_ASYNC,
            'Cannot dispose projection lifetime scope while an active scope.run() callback is still running; await completion or disposeAsync() and retry.',
          )
        }
        disposing = true
        try {
          if (!closed) {
            const wasActive = getActiveScope() === scope
            closed = true
            if (parentTracked) {
              parentTracked = false
              previousScope._removeChild(scope)
              if (!treeParentTracked && previousScope && !previousScope.disposed) {
                treeParent = previousScope
                treeParent._addTreeChild(scope)
                treeParentTracked = true
              }
            }
            if (runTracked) {
              runTracked = false
              ownerRun.lifoChildren.delete(scope)
            }
            if (!managed && wasActive) setActiveScope(previousScope)
            releaseActiveCount()
          }
          let hasError = false
          let firstError
          let hasDisposingChild = false
          for (const child of [...treeChildren].reverse()) {
            if (child._disposing) {
              hasDisposingChild = true
              continue
            }
            try {
              child.dispose()
            } catch (error) {
              if (!hasError) {
                hasError = true
                firstError = error
              }
            }
          }
          for (const [value] of [...registry].reverse()) {
            try {
              value.release()
              scope._untrack(value)
            } catch (error) {
              if (!hasError) {
                hasError = true
                firstError = error
              }
            }
          }
          if (hasError) throw firstError
          if (hasDisposingChild || treeChildren.size > 0) {
            finalizePending = true
          } else {
            finalizeScope()
          }
        } finally {
          disposing = false
        }
      },
      async disposeAsync(timeoutMs) {
        if (disposed || disposing) return
        assertNotInsideOwnRun()
        if (!scope._hasActiveRun()) checkLifo()
        else checkOwnLifo()
        if (
          timeoutMs !== undefined &&
          (typeof timeoutMs !== 'number' ||
            !Number.isFinite(timeoutMs) ||
            timeoutMs < 0 ||
            timeoutMs > Number.MAX_SAFE_INTEGER)
        ) {
          throw new RangeError(
            'disposeAsync: timeoutMs must be a non-negative finite number <= Number.MAX_SAFE_INTEGER.',
          )
        }
        const deadline = timeoutMs === undefined ? undefined : nowMs() + timeoutMs
        while (true) {
          checkOwnLifo()
          if (scope.pendingAsyncCount === 0) break
          await scope._drainPendingAsync(deadline, checkOwnLifo)
        }
        scope.dispose()
      },
    }
    scopePendingCancelled.set(scope, pendingCancelled)
    if (typeof Symbol !== 'undefined' && typeof Symbol.dispose === 'symbol') {
      scope[Symbol.dispose] = () => scope.dispose()
    }
    if (typeof Symbol !== 'undefined' && typeof Symbol.asyncDispose === 'symbol') {
      scope[Symbol.asyncDispose] = () => scope.disposeAsync()
    }
    if (treeParent) {
      treeParent._addTreeChild(scope)
      treeParentTracked = true
    }
    if (activate) {
      if (previousScope && !previousScope._closed) {
        previousScope._addChild(scope)
        parentTracked = true
      }
      if (ownerRun && !ownerRun.settled) {
        ownerRun.lifoChildren.add(scope)
        runTracked = true
      }
      setActiveScope(scope)
    }
    activeScopeCount += 1
    activeCounted = true
    untrackScope = trackScope?.(scope, releaseActiveCount)
    return scope
  }
  function createProjectedLifetimeScope() {
    return createProjectedLifetimeScopeImpl(true)
  }
  function withProjectedLifetimeScope(fn) {
    if (typeof fn !== 'function') {
      throw new TypeError('withProjectedLifetimeScope: expected a callback function')
    }
    const scope = createProjectedLifetimeScopeImpl(false)
    let result
    let assimilated = null
    let isAsync = false
    let failed = false
    let bodyError
    const invoke = () => {
      result = fn(scope)
      if (result !== null && (typeof result === 'object' || typeof result === 'function')) {
        if (isNativePromise(result)) {
          isAsync = true
          if (!scopeStorage) {
            try {
              Promise.prototype.then.call(result, undefined, () => {})
            } catch {}
            throw new TypeError(
              'withProjectedLifetimeScope: async/thenable callbacks require Node.js AsyncLocalStorage (node:async_hooks)',
            )
          }
          assimilated = result
        } else {
          const then = result.then
          if (typeof then === 'function') {
            isAsync = true
            if (!scopeStorage) {
              throw new TypeError(
                'withProjectedLifetimeScope: async/thenable callbacks require Node.js AsyncLocalStorage (node:async_hooks)',
              )
            }
            assimilated = new Promise((resolve, reject) => {
              then.call(result, resolve, reject)
            })
          }
        }
      }
    }
    try {
      if (scopeStorage) {
        scopeStorage.run(scope, invoke)
      } else {
        const previousScope = fallbackScope
        fallbackScope = scope
        try {
          invoke()
        } finally {
          fallbackScope = previousScope
        }
      }
    } catch (error) {
      failed = true
      bodyError = error
    }
    if (failed) {
      try {
        scope.dispose()
      } catch (disposeError) {
        throw combineDisposeErrors(bodyError, disposeError)
      }
      throw bodyError
    }
    if (isAsync) {
      return Promise.resolve(assimilated).then(
        async (value) => {
          await scope.disposeAsync()
          return value
        },
        async (error) => {
          try {
            await scope.disposeAsync()
          } catch (disposeError) {
            throw combineDisposeErrors(error, disposeError)
          }
          throw error
        },
      )
    }
    scope.dispose()
    return result
  }
  function implementationCheck(value, valid, label) {
    if (!valid) throw new TypeError(`${label}: invalid implementation result`)
    return value
  }
  function implementationField(value, name, label) {
    if (value === null || typeof value !== 'object') throw new TypeError(`${label}: expected a named result object`)
    const field = Object.getOwnPropertyDescriptor(value, name)
    if (!field || !Object.hasOwn(field, 'value')) throw new TypeError(`${label}: missing data field ${name}`)
    return field.value
  }
  function implementationArray(value, label, bytes = false, capacity = undefined) {
    if (!Array.isArray(value) && !(bytes && value instanceof Uint8Array))
      throw new TypeError(`${label}: expected an array`)
    if (capacity !== undefined && value.length !== capacity)
      throw new RangeError(`${label}: FillArray result must match capacity ${capacity}`)
    return Array.from(value)
  }
  function implementationReference(DynWinRtValue, value, label) {
    if (value === null) return DynWinRtValue.nullValue()
    const raw = value instanceof DynWinRtValue ? value : value?._obj
    if (!(raw instanceof DynWinRtValue)) throw new TypeError(`${label}: expected a managed WinRT value or null`)
    return raw
  }
  function implementationSync(value, label) {
    if (value !== null && (typeof value === 'object' || typeof value === 'function')) {
      if (isNativePromise(value)) {
        Promise.prototype.then.call(value, undefined, () => {})
      } else if (typeof value.then !== 'function') {
        return value
      }
      throw new TypeError(`${label}: implementation callbacks must return synchronously, not a Promise or thenable`)
    }
    return value
  }
  function implementationArgc(args, expected) {
    if (args.length !== expected) throw new TypeError('implementation argument count mismatch')
  }
  function implementationHandler(handlers, name, label) {
    if (handlers === null || (typeof handlers !== 'object' && typeof handlers !== 'function'))
      throw new TypeError(`${label}: expected a handler object`)
    let owner = handlers
    while (owner && owner !== Object.prototype && owner !== Function.prototype) {
      const property = Object.getOwnPropertyDescriptor(owner, name)
      if (property) {
        const callback = property.value
        if (typeof callback !== 'function')
          throw new TypeError(`${label}: missing synchronous handler ${name} (accessors are not handlers)`)
        if (
          Object.prototype.toString.call(callback) === '[object AsyncFunction]' ||
          Object.prototype.toString.call(callback) === '[object AsyncGeneratorFunction]'
        ) {
          throw new TypeError(`${label}.${name}: async handlers are not supported`)
        }
        return callback.bind(handlers)
      }
      owner = Object.getPrototypeOf(owner)
    }
    throw new TypeError(`${label}: missing synchronous handler ${name}`)
  }
  function implementationCallable(callback, label) {
    if (typeof callback !== 'function') throw new TypeError(`${label}: expected a callback`)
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
  function requireDelegateArrays(DynWinRtValue) {
    if (typeof DynWinRtValue.prototype.arrayValues !== 'function')
      throw new TypeError('Reference array handoff requires a matching dynwinrt runtime with arrayValues()')
  }
  function requireDelegateStructs(DynWinRtStruct) {
    if (typeof DynWinRtStruct.prototype.release !== 'function')
      throw new TypeError('Reference struct handoff requires a matching dynwinrt runtime with DynWinRtStruct.release()')
  }
  function projectDelegateValues(DynWinRtValue, raw, ownedSlots, arraySlots, project, descriptor = false) {
    const values = raw.slice()
    const owners = new Set()
    // Public descriptor calls borrow the input carriers, not extracted elements or views.
    const delivered = descriptor && Object.getOwnPropertyDescriptor(raw, '__dynwinrtOwnedImplementationArgs')?.value
    const borrowed = descriptor ? new Set(values.filter((v, i) => delivered?.[i] !== v)) : null
    const arrays = arraySlots.map((slot) => values[slot])
    const own = (value, read, adopt = true) => {
      const ownsSource = !borrowed?.has(value)
      if (ownsSource) owners.add(value)
      const item = read(value)
      const owner = adopt ? (item instanceof DynWinRtValue ? item : item?._obj) : undefined
      if (owner !== value) {
        if (owner instanceof DynWinRtValue && !borrowed?.has(owner)) owners.add(owner)
        if (ownsSource) {
          value.release()
          owners.delete(value)
        }
      }
      return item
    }
    try {
      for (const slot of ownedSlots) if (!borrowed?.has(values[slot])) owners.add(values[slot])
      for (const slot of arraySlots) {
        const elements = values[slot].arrayValues()
        for (const element of elements) owners.add(element)
        values[slot] = elements
      }
      const result = project(values, own)
      if (!descriptor && activeScopeCount) {
        for (const owner of owners) trackProjectedValue(owner, 'Object')
      }
      return result
    } catch (error) {
      for (const value of owners) {
        try {
          value.release()
        } catch {}
      }
      throw error
    } finally {
      for (const source of arrays) {
        if (borrowed?.has(source)) continue
        try {
          source.release()
        } catch {}
      }
    }
  }
  // Keep in sync with the embedded impl helper in lifetime.rs. Only native
  // capture invokes the hook; direct descriptor callers receive live values.
  function implementationOutputs(write) {
    const owned = []
    function release() {
      let failure
      while (owned.length) {
        try {
          owned.pop().release?.()
        } catch (error) {
          failure ??= error
        }
      }
      if (failure) throw failure
    }
    try {
      const outputs = write((value) => {
        owned.push(value)
        return value
      })
      if (owned.length) Object.defineProperty(outputs, '__dynwinrtReleaseOutputs', { value: release })
      return outputs
    } catch (error) {
      release()
      throw error
    }
  }
  function createImplementationDescriptor(plan, dispatch) {
    return Object.freeze({
      plan,
      dispatch(vtableIndex, args) {
        if (!Array.isArray(args)) throw new TypeError('implementation arguments must be an array')
        return dispatch(vtableIndex, args)
      },
    })
  }
  function implementInterface(DynWinRtImplementationHandle, iface, handlers, additional) {
    return DynWinRtImplementationHandle.create(
      {
        implementation: (h) => iface.implementation(h),
        fromImplementation: (owner) => withoutProjectedLifetimeScope(() => iface.fromImplementation(owner)),
      },
      handlers,
      additional,
      (view) => view._obj.release(),
    )
  }
  function fromImplementationOwner(DynWinRtImplementation, DynWinRtImplementationHandle, iface, owner) {
    if (!(owner instanceof DynWinRtImplementation) && !(owner instanceof DynWinRtImplementationHandle)) {
      throw new TypeError('fromImplementation requires a DynWinRtImplementation controller or handle')
    }
    const value = owner.toValue()
    try {
      return iface.from(value)
    } finally {
      value.release()
    }
  }
  const compositionOwners = new WeakMap()
  function getCompositionOwner(value) {
    return isObjectLike(value) ? (compositionOwners.get(value) ?? null) : null
  }
  function disposeCompositionOwner(value) {
    if (!isObjectLike(value)) return
    const owner = compositionOwners.get(value)
    if (!owner) return
    compositionOwners.delete(value)
    owner.dispose()
  }
  const disposeComposition = disposeCompositionOwner
  function disposeComposedInstance(value) {
    if (!isObjectLike(value)) return
    let hasFirstError = false
    let firstError
    const owner = compositionOwners.get(value)
    if (owner) {
      compositionOwners.delete(value)
      try {
        owner.dispose()
      } catch (error) {
        if (!hasFirstError) {
          hasFirstError = true
          firstError = error
        }
      }
    }
    try {
      const obj = value._obj
      if (isObjectLike(obj) && typeof obj.release === 'function') {
        obj.release()
        untrackProjectedValue(obj)
      }
    } catch (error) {
      if (!hasFirstError) {
        hasFirstError = true
        firstError = error
      }
    }
    if (hasFirstError) throw firstError
  }
  const disposedClosableComposed = new WeakSet()
  function disposeClosableComposedInstance(value) {
    if (!isObjectLike(value)) return
    let hasCloseError = false
    let closeError
    try {
      const obj = value._obj
      const objNull = isObjectLike(obj) && typeof obj.isNull === 'function' && obj.isNull()
      if (!disposedClosableComposed.has(value) && !objNull) {
        disposedClosableComposed.add(value)
        const closeFn = value.close
        if (typeof closeFn === 'function') closeFn.call(value)
      }
    } catch (error) {
      hasCloseError = true
      closeError = error
    }
    let hasDisposeError = false
    let disposeError
    try {
      disposeComposedInstance(value)
    } catch (error) {
      hasDisposeError = true
      disposeError = error
    }
    if (hasCloseError) throw closeError
    if (hasDisposeError) throw disposeError
  }
  function withBaseCast(obj, iid, fn) {
    const base = obj.castBase(iid)
    try {
      return fn(base)
    } finally {
      base.release()
    }
  }
  function collectNativeOverrides(targetProto, baseProto, allNames) {
    const overridden = new Set()
    let proto = targetProto
    while (proto && proto !== baseProto && proto !== Object.prototype) {
      for (const name of allNames) {
        if (!overridden.has(name) && Object.hasOwn(proto, name)) {
          const desc = Object.getOwnPropertyDescriptor(proto, name)
          if (!desc || typeof desc.value !== 'function') {
            throw new TypeError(
              `${name}: WinRT override must be a synchronous method, not an accessor or non-function property`,
            )
          }
          assertSyncCallback(desc.value, name)
          overridden.add(name)
        }
      }
      proto = Object.getPrototypeOf(proto)
    }
    return overridden
  }
  function assertNoNativeOverrides(self, baseCtor, className, allNames) {
    if (!allNames || allNames.length === 0) return
    const overridden = collectNativeOverrides(Object.getPrototypeOf(self), baseCtor.prototype, allNames)
    if (overridden.size > 0) {
      throw new TypeError(
        `${className} native overrides require composable construction: ${[...overridden].sort().join(', ')}`,
      )
    }
  }
  function composeWinRtSubclass(
    self,
    baseCtor,
    className,
    allNames,
    specs,
    PlanCtor,
    TypeCtor,
    factoryCall,
    projectValue,
  ) {
    const overridden =
      allNames && allNames.length > 0
        ? collectNativeOverrides(Object.getPrototypeOf(self), baseCtor.prototype, allNames)
        : new Set()
    if (overridden.size > 0) {
      const supported = new Set()
      const ambiguous = new Set()
      const memberConflicts = new Set()
      for (const spec of specs) {
        for (const m of spec.methods) {
          if (typeof m.name !== 'string') continue
          if (m.conflict === 'member') {
            memberConflicts.add(m.name)
            supported.delete(m.name)
          } else if (m.conflict === 'ambiguous' || m.ambiguous || supported.has(m.name)) {
            ambiguous.add(m.name)
            supported.delete(m.name)
          } else if (!ambiguous.has(m.name) && !memberConflicts.has(m.name)) {
            supported.add(m.name)
          }
        }
      }
      const memberColliding = [...overridden].filter((n) => memberConflicts.has(n)).sort()
      if (memberColliding.length > 0) {
        throw new TypeError(
          `${className} native override conflicts with an existing class member: ${memberColliding.join(', ')}`,
        )
      }
      const conflicting = [...overridden].filter((n) => ambiguous.has(n)).sort()
      if (conflicting.length > 0) {
        throw new TypeError(
          `${className} native override is ambiguous across multiple overridable interfaces: ${conflicting.join(', ')}`,
        )
      }
      const unsupported = [...overridden].filter((n) => !supported.has(n)).sort()
      if (unsupported.length > 0) {
        throw new TypeError(`${className} native override ABI is unsupported: ${unsupported.join(', ')}`)
      }
    }
    const overrideSpecs = []
    const dispatchers = []
    if (overridden.size > 0) {
      for (const spec of specs) {
        const slots = []
        const slotMap = new Map()
        for (const m of spec.methods) {
          if (typeof m.name === 'string' && !m.conflict && !m.ambiguous && overridden.has(m.name)) {
            slots.push(m.slot)
            slotMap.set(m.slot, m)
          }
        }
        if (slots.length === 0) continue
        if (spec.check) spec.check()
        if (!spec.planBox[0]) {
          spec.planBox[0] = PlanCtor.create(
            spec.name,
            TypeCtor.interface(spec.iid),
            spec.methods.map((m) => ({ name: m.abiName, vtableIndex: m.slot, signature: m.sig() })),
          )
        }
        overrideSpecs.push({ plan: spec.planBox[0], overriddenSlots: slots })
        dispatchers.push(slotMap)
      }
    }
    const dispatcher =
      overrideSpecs.length > 0
        ? (ifaceIndex, vtableIndex, args) => {
            const slotMap = dispatchers[ifaceIndex]
            const entry = slotMap?.get(vtableIndex)
            if (!entry) throw new RangeError(`Unknown override slot ${vtableIndex} on interface ${ifaceIndex}`)
            if (!Array.isArray(args) || args.length !== entry.arity) {
              throw new TypeError(`${entry.name}: override argument count mismatch`)
            }
            return entry.invoke(self, args)
          }
        : null
    const result = factoryCall(overrideSpecs, dispatcher)
    try {
      self._obj = projectValue(result.value)
    } catch (error) {
      try {
        result.owner?.dispose()
      } catch {}
      try {
        result.value?.release?.()
      } catch {}
      throw error
    }
    if (result.owner) {
      compositionOwners.set(self, result.owner)
    }
  }
  function ovrOwnedArray(value, label, bytes, capacity, elementType, writeElem, ArrayCtor) {
    const items = []
    const temps = []
    try {
      for (const v of implementationArray(value, label, bytes, capacity)) {
        const el = writeElem(v)
        if (v !== null && el !== v && el !== v?._obj) temps.push(el)
        items.push(el)
      }
      const array = ArrayCtor.fromObjectValues(items, elementType)
      try {
        return array.toValue()
      } finally {
        array.release?.()
      }
    } finally {
      for (let i = temps.length - 1; i >= 0; i--) {
        try {
          temps[i].release?.()
        } catch {}
      }
    }
  }
  function ovrSync(value, label) {
    rejectThenableResult(value, label)
    return value
  }
  const ev = /*#__PURE__*/ Object.freeze({
    sub: subscribeEvent,
    subCast: subscribeEventCast,
    subLegacy: subscribeLegacyEvent,
    subLegacyCast: subscribeLegacyEventCast,
    once: createOnceEvent,
    off: removeEventToken,
    offCast: removeEventTokenCast,
  })
  const impl = /*#__PURE__*/ Object.freeze({
    pack,
    tempValue,
    box,
    wrapRef,
    cast,
    unbox,
    check: implementationCheck,
    field: implementationField,
    array: implementationArray,
    ref: implementationReference,
    sync: implementationSync,
    argc: implementationArgc,
    handler: implementationHandler,
    callable: implementationCallable,
    reqArrays: requireDelegateArrays,
    reqStructs: requireDelegateStructs,
    project: projectDelegateValues,
    outputs: implementationOutputs,
    fields: projectStructFields,
    unboxed,
    consumeMapValue,
    step,
    iter,
    descriptor: createImplementationDescriptor,
    implement: implementInterface,
    fromOwner: fromImplementationOwner,
  })
  return {
    assertSyncCallback,
    defineSymbolDispose,
    trackProjectedValue,
    withoutProjectedLifetimeScope,
    castProjectedValue,
    castProjectedValueOwned,
    castProjectedValueBorrowed,
    withTemporaryCast,
    installInterfaceMixin,
    bindMethodHandle,
    bindFactoryMethodHandle,
    withOwnedInputs,
    withActivationFactory,
    boxOwnedObject,
    awaitAbortableAsync,
    createProgressAsync,
    createEventUnsubscribe,
    createOnceEvent,
    removeEventToken,
    ev,
    createWinRtMapIterMeta,
    iterateWinRtMap,
    projectOwnedDelegate,
    projectOwnedDelegateArray,
    projectOwnedArrayValue,
    consumeOwnedArrayValue,
    projectOwnedOutputs,
    projectAs,
    releaseProjected,
    ProjectedLifetimeErrorCode,
    createProjectedLifetimeScope,
    withProjectedLifetimeScope,
    isTypedArray,
    getCompositionOwner,
    disposeComposition,
    disposeCompositionOwner,
    disposeComposedInstance,
    disposeClosableComposedInstance,
    withBaseCast,
    assertNoNativeOverrides,
    composeWinRtSubclass,
    ovrOwnedArray,
    ovrSync,
    impl,
  }
}
