// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import { AsyncLocalStorage, createHook } from 'node:async_hooks'
import { Worker } from 'node:worker_threads'

const require = createRequire(import.meta.url)
const runtimePath = process.env.DYNWINRT_COMPLETION_RUNTIME
const generatedRoot = process.env.DYNWINRT_COMPLETION_GENERATED
const native = require(runtimePath)
const com = require(join(dirname(runtimePath), 'com.js'))
const winrt = require(join(dirname(runtimePath), 'winrt.js'))
const { activateAudioInterfaceAsync, IAudioClient, IAudioEndpointVolume, IMMDevice } = require(
  join(generatedRoot, 'com', 'index.js'),
)
const path = 'dynwinrt-test-render'
const scenario = process.argv[2]

const stats = () => native.comCompletionTestStats()
const configure = (mode) => native.comCompletionTestConfigure(mode)
async function until(predicate) {
  const deadline = Date.now() + 10_000
  while (!predicate()) {
    assert.ok(Date.now() < deadline, JSON.stringify(stats()))
    await new Promise((resolve) => setTimeout(resolve, 2))
  }
}
async function clean(expectedResults) {
  await until(() => {
    const s = stats()
    return s.operationCreated === s.operationDropped && s.signalsLive === 0
  })
  const s = stats()
  assert.equal(s.pending, 0)
  assert.equal(s.resultCreated, expectedResults)
  assert.equal(s.resultDropped, expectedResults)
  assert.equal(s.wrongThread, 0)
  assert.equal(s.marshalingErrors, 0)
  assert.equal(s.callbackErrors, 0)
  assert.equal(native.tsfnTestRegisteredHandleCount(), 0)
}

if (scenario === 'render-smoke') {
  native.roInitialize(0)
  native.initializeCom(0)
  const { MediaDevice, AudioDeviceRole } = require(join(generatedRoot, 'index.js'))
  const renderPath = MediaDevice.getDefaultAudioRenderId(AudioDeviceRole.Default)
  assert.ok(renderPath, 'The opt-in smoke requires a default speaker endpoint')
  // Resolve only the render device. No capture ID, recording, or settings.
  const volume = await activateAudioInterfaceAsync(renderPath, IAudioEndpointVolume)
  try {
    assert.ok(volume instanceof IAudioEndpointVolume)
    const channels = volume.getChannelCount()
    assert.ok(Number.isInteger(channels) && channels > 0)
  } finally {
    volume.release()
  }
} else if (scenario === 'uninitialized') {
  configure('mta')
  await assert.rejects(activateAudioInterfaceAsync(path, IAudioClient), (error) => {
    assert.equal(error.stage, 'apartment')
    assert.equal(error.dynwinrtCode, 'ERR_COM_NOT_INITIALIZED')
    assert.equal(error.surface, 'com')
    assert.equal(winrt.inspectError(error).stage, error.stage)
    assert.equal(error.hresult, 0x800401f0 | 0)
    return true
  })
  await clean(0)
  assert.equal(stats().startCalls, 0)
} else if (scenario === 'sta' || scenario === 'mta') {
  native.initializeCom(scenario === 'sta' ? 0 : 1)
  assert.equal(winrt.DynComAsync, undefined)
  assert.equal(winrt.activateAudioInterfaceAsync, undefined)
  assert.equal(com.DynComAsync, undefined)
  assert.equal(com.__activateAudioInterfaceAsync, undefined)
  const context = new AsyncLocalStorage()
  for (const mode of ['mta', 'early', 'duplicate']) {
    configure(mode)
    await context.run({ mode }, async () => {
      const promise = activateAudioInterfaceAsync(path, IAudioClient)
      assert.equal(promise.cancel, undefined)
      assert.equal(stats().resultCalls, 0, 'result access must wait for owner dispatch')
      const result = await promise
      assert.equal(context.getStore().mode, mode)
      assert.ok(result instanceof IAudioClient)
      assert.equal(result.getBufferSize(), 384)
      const projected = com.projectAs(result, IAudioClient)
      assert.equal(projected.getBufferSize(), 384)
      projected.release()
      assert.throws(
        () => result._obj.cast(native.WinGuid.parse('94ea2b94-e9cc-49e0-c0ff-ee64ca8f5b90')),
        /interface|80004002/i,
      )
      assert.throws(
        () => result._obj.cast(native.WinGuid.parse('00000003-0000-0000-c000-000000000046')),
        /interface|80004002/i,
      )
      result.release()
    })
    await clean(1)
    const s = stats()
    assert.equal(s.startCalls, 1)
    assert.equal(s.validatedArguments, 1)
    assert.equal(s.signalQiChecks, 1)
    assert.equal(s.resultCalls, 1)
    assert.equal(s.callbacks, mode === 'mta' ? 1 : 2)
    assert.equal(s.mtaCallbacks, mode === 'early' ? 0 : s.callbacks)
    assert.equal(s.callbackHresult, 0)
  }
  configure('mta')
  const endpoint = await activateAudioInterfaceAsync(path, IAudioEndpointVolume)
  assert.ok(endpoint instanceof IAudioEndpointVolume)
  assert.equal(endpoint.getChannelCount(), 2)
  endpoint.release()
  await clean(1)

  // Replacing globalThis.Promise, poisoning Promise.prototype.constructor and
  // Promise.prototype.then with throwing getters, and defining an
  // Object.prototype.then throwing setter must not break intrinsic %Promise%
  // creation, microtask capture, native settlement, or AsyncLocalStorage.
  const OriginalPromise = globalThis.Promise
  const originalCtorDesc = Object.getOwnPropertyDescriptor(OriginalPromise.prototype, 'constructor')
  const originalThenDesc = Object.getOwnPropertyDescriptor(OriginalPromise.prototype, 'then')
  const customContext = new AsyncLocalStorage()
  const rawDescriptorSource = readFileSync(
    join(generatedRoot, 'com', 'windows', 'win32', 'media', 'audio', 'ActivateAudioInterfaceAsync.js'),
    'utf8',
  )
  const rawDescriptorJson = JSON.parse(rawDescriptorSource.match(/const descriptor = (.+);/)[1])
  try {
    globalThis.Promise = class CustomAwaitable {
      constructor(executor) {
        this._inner = new OriginalPromise(executor)
      }
      then(onFulfilled, onRejected) {
        return this._inner.then(onFulfilled, onRejected)
      }
    }
    Object.defineProperty(Object.prototype, 'then', {
      configurable: true,
      get() {
        return undefined
      },
      set() {
        throw new Error('Object.prototype.then setter must not be invoked')
      },
    })
    configure('mta')
    await customContext.run({ tag: 'custom-promise-host' }, async () => {
      const client = await activateAudioInterfaceAsync(path, IAudioClient)
      assert.equal(customContext.getStore().tag, 'custom-promise-host')
      assert.ok(client instanceof IAudioClient)
      assert.equal(client.getBufferSize(), 384)
      client.release()
    })
    await clean(1)

    // Keep Promise.prototype.constructor and Promise.prototype.then poisoned
    // across native creation, the then-capture microtask, and TSFN settlement.
    configure('mta')
    const { rawPromise } = await new OriginalPromise((resolveTest, rejectTest) => {
      const restoreProto = () => {
        if (originalCtorDesc) {
          Object.defineProperty(OriginalPromise.prototype, 'constructor', originalCtorDesc)
        }
        if (originalThenDesc) {
          Object.defineProperty(OriginalPromise.prototype, 'then', originalThenDesc)
        }
      }
      setImmediate(() => {
        try {
          Object.defineProperty(OriginalPromise.prototype, 'constructor', {
            configurable: true,
            get() {
              throw new Error('Promise.prototype.constructor must not be accessed')
            },
          })
          Object.defineProperty(OriginalPromise.prototype, 'then', {
            configurable: true,
            get() {
              throw new Error('Promise.prototype.then must not be accessed')
            },
          })
          const beforeResults = stats().resultCalls
          const pending = customContext.run({ tag: 'tampered-proto' }, () =>
            native.DynComAsync.activateAudioInterface(rawDescriptorJson, path, IAudioClient.IID),
          )
          assert.equal(Object.getPrototypeOf(pending), OriginalPromise.prototype)
          const poll = () => {
            try {
              if (stats().resultCalls > beforeResults) {
                restoreProto()
                resolveTest({ rawPromise: pending })
              } else {
                setTimeout(poll, 5)
              }
            } catch (error) {
              restoreProto()
              rejectTest(error)
            }
          }
          setTimeout(poll, 5)
        } catch (error) {
          restoreProto()
          rejectTest(error)
        }
      })
    })
    const rawValue = await rawPromise
    const projected = com.projectAs(rawValue, IAudioClient)
    assert.equal(projected.getBufferSize(), 384)
    projected.release()
    rawValue.release()
  } finally {
    delete Object.prototype.then
    if (originalCtorDesc) {
      Object.defineProperty(OriginalPromise.prototype, 'constructor', originalCtorDesc)
    }
    if (originalThenDesc) {
      Object.defineProperty(OriginalPromise.prototype, 'then', originalThenDesc)
    }
    globalThis.Promise = OriginalPromise
  }
  await clean(1)

  for (const [mode, stage, hresult, created] of [
    ['start-failure', 'start', 0x80070005 | 0, 0],
    ['early-start-failure', 'start', 0x80070005 | 0, 0],
    ['start-null', 'start', undefined, 0],
    ['outer-failure', 'result', 0x80004005 | 0, 0],
    ['outer-failure-written', 'result', 0x80004005 | 0, 1],
    ['inner-failure', 'activation', 0x80070005 | 0, 0],
    ['inner-failure-written', 'activation', 0x80070005 | 0, 1],
    ['null-result', 'result', undefined, 0],
    ['projection-failure', 'projection', 0x80004002 | 0, 1],
  ]) {
    configure(mode)
    await assert.rejects(activateAudioInterfaceAsync(path, IAudioClient), (error) => {
      assert.equal(error.stage, stage, mode)
      assert.equal(error.hresult, hresult, mode)
      if (hresult !== undefined) {
        assert.match(error.message, new RegExp(`0x${(hresult >>> 0).toString(16)}`, 'i'))
      } else {
        assert.match(error.message, /NULL/)
      }
      return true
    })
    await clean(created)
    assert.equal(stats().resultCalls, mode.startsWith('start') || mode === 'early-start-failure' ? 0 : 1)
  }

  configure('mta')
  for (const input of [path + '\0truncated', null, {}, 1]) {
    await assert.rejects(activateAudioInterfaceAsync(input, IAudioClient), /string|NUL/)
  }
  class Unregistered extends IAudioClient {}
  await assert.rejects(activateAudioInterfaceAsync(path, IAudioClient, {}), /custom activation parameters/)
  await assert.rejects(activateAudioInterfaceAsync(path, Unregistered), /registered/)
  await assert.rejects(activateAudioInterfaceAsync(path, { IID: IAudioClient.IID }), /registered/)
  await assert.rejects(activateAudioInterfaceAsync(path, IMMDevice), /Unsupported.*target/)
  await clean(0)
  assert.equal(stats().startCalls, 0)

  const source = readFileSync(
    join(generatedRoot, 'com', 'windows', 'win32', 'media', 'audio', 'ActivateAudioInterfaceAsync.js'),
    'utf8',
  )
  const descriptor = JSON.parse(JSON.parse(source.match(/const descriptor = (.+);/)[1]))
  for (const mutate of [
    (d) => {
      d.has_this = true
    },
    (d) => {
      d.library = 'other.dll'
    },
    (d) => {
      d.export = 'other'
    },
    (d) => {
      d.calling_convention = 'cdecl'
    },
    (d) => {
      d.start_parameters.pop()
    },
    (d) => {
      d.start_parameters[2] = 'arbitrary-pointer'
    },
    (d) => {
      d.handler.slot = 4
    },
    (d) => {
      d.handler.iid = IAudioClient.IID.toString()
    },
    (d) => {
      d.result.slot = 4
    },
    (d) => {
      d.result.outputs = ['hresult', 'required-owned-interface']
    },
    (d) => {
      d.allowed_targets.push(IMMDevice.IID.toString())
    },
    (d) => {
      d.allocator = 'some-release'
    },
  ]) {
    const changed = structuredClone(descriptor)
    mutate(changed)
    assert.throws(
      () => native.DynComAsync.activateAudioInterface(JSON.stringify(changed), path, IAudioClient.IID),
      /descriptor|contract/i,
    )
  }
  assert.equal(stats().startCalls, 0)
  configure('held')
  const live = native.DynCom.coGetMalloc()
  let completionId
  let blocked
  const hook = createHook({
    init(id, type) {
      if (type === 'dynwinrt.comCompletion') completionId = id
    },
    before(id) {
      if (id !== completionId) return
      try {
        native.coUninitialize()
      } catch (error) {
        blocked = error
      }
    },
  }).enable()
  try {
    const pending = activateAudioInterfaceAsync(path, IAudioClient)
    assert.throws(() => native.coUninitialize(), /Classic COM completion delivery is pending/)
    assert.equal(live.isNull(), false)
    native.comCompletionTestRelease()
    const delivered = await pending
    assert.match(blocked?.message, /Classic COM completion delivery is pending/)
    assert.equal(delivered.getBufferSize(), 384)
    native.coUninitialize()
    assert.equal(live.isNull(), true)
    assert.equal(delivered._obj.isNull(), true)
  } finally {
    hook.disable()
  }
  await clean(1)
} else if (scenario === 'bounds') {
  native.initializeCom(1)
  configure('held')
  const promises = Array.from({ length: 256 }, () => activateAudioInterfaceAsync(path, IAudioClient))
  await assert.rejects(activateAudioInterfaceAsync(path, IAudioClient), /limit.*256/)
  assert.equal(stats().pending, 256)
  native.comCompletionTestRelease()
  const values = await Promise.all(promises)
  for (const value of values) value.release()
  await clean(256)
  assert.equal(stats().resultCalls, 256)
} else if (scenario === 'liveness') {
  native.initializeCom(0)
  configure('mta')
  // No timer/worker/explicit event-loop keeper and no retained Promise.
  void activateAudioInterfaceAsync(path, IAudioClient).then((value) => {
    value.release()
    assert.equal(stats().resultCalls, 1)
    console.log(`native-completion:${scenario}:ok`)
  })
} else if (scenario === 'stale-token') {
  native.initializeCom(0)
  configure('early')
  void activateAudioInterfaceAsync(path, IAudioClient)
  assert.equal(stats().pending, 1)
  native.comCompletionTestCloseOwner()
  assert.equal(stats().pending, 0)
  assert.equal(stats().resultCalls, 0)
  // A new owner record in the same env must not receive the abandoned token,
  // fresh intrinsic %Promise% creation must survive globalThis.Promise +
  // Promise.prototype.constructor + Promise.prototype.then +
  // Object.prototype.then tampering, and an async_hooks PROMISE/init hook
  // re-entering native activateAudioInterface mid-call during first-call
  // OwnerEnv initialization must not overwrite or strand either completion.
  const source = readFileSync(
    join(generatedRoot, 'com', 'windows', 'win32', 'media', 'audio', 'ActivateAudioInterfaceAsync.js'),
    'utf8',
  )
  const descriptorJson = JSON.parse(source.match(/const descriptor = (.+);/)[1])
  const OriginalPromise = globalThis.Promise
  const originalCtorDesc = Object.getOwnPropertyDescriptor(OriginalPromise.prototype, 'constructor')
  const originalThenDesc = Object.getOwnPropertyDescriptor(OriginalPromise.prototype, 'then')
  const reentrantContext = new AsyncLocalStorage()
  let armReentry = false
  let reentered = false
  let innerPromise
  const hook = createHook({
    init(_asyncId, type) {
      if (type === 'PROMISE' && armReentry && !reentered) {
        reentered = true
        innerPromise = reentrantContext.run({ tag: 'inner-reentrant' }, () =>
          native.DynComAsync.activateAudioInterface(descriptorJson, path, IAudioEndpointVolume.IID),
        )
      }
    },
  })
  let outerRaw
  let innerRaw
  try {
    globalThis.Promise = class CustomAwaitable {
      constructor(executor) {
        this._inner = new OriginalPromise(executor)
      }
      then(onFulfilled, onRejected) {
        return this._inner.then(onFulfilled, onRejected)
      }
    }
    Object.defineProperty(Object.prototype, 'then', {
      configurable: true,
      get() {
        return undefined
      },
      set() {
        throw new Error('Object.prototype.then setter must not be invoked')
      },
    })
    const { outerPromise } = await new OriginalPromise((resolveTest, rejectTest) => {
      const restoreProto = () => {
        hook.disable()
        if (originalCtorDesc) {
          Object.defineProperty(OriginalPromise.prototype, 'constructor', originalCtorDesc)
        }
        if (originalThenDesc) {
          Object.defineProperty(OriginalPromise.prototype, 'then', originalThenDesc)
        }
      }
      setImmediate(() => {
        try {
          Object.defineProperty(OriginalPromise.prototype, 'constructor', {
            configurable: true,
            get() {
              throw new Error('Promise.prototype.constructor must not be accessed')
            },
          })
          Object.defineProperty(OriginalPromise.prototype, 'then', {
            configurable: true,
            get() {
              throw new Error('Promise.prototype.then must not be accessed')
            },
          })
          const beforeResults = stats().resultCalls
          hook.enable()
          const outer = reentrantContext.run({ tag: 'outer-reentrant' }, () => {
            armReentry = true
            try {
              return native.DynComAsync.activateAudioInterface(descriptorJson, path, IAudioClient.IID)
            } finally {
              armReentry = false
            }
          })
          assert.equal(reentered, true, 'PROMISE/init hook must have re-entered activateAudioInterface')
          assert.ok(innerPromise, 're-entrant inner completion promise must have been created')
          const poll = () => {
            try {
              if (stats().resultCalls >= beforeResults + 2) {
                restoreProto()
                resolveTest({ outerPromise: outer })
              } else {
                setTimeout(poll, 5)
              }
            } catch (error) {
              restoreProto()
              rejectTest(error)
            }
          }
          setTimeout(poll, 5)
        } catch (error) {
          restoreProto()
          rejectTest(error)
        }
      })
    })
    await reentrantContext.run({ tag: 'outer-await' }, async () => {
      outerRaw = await outerPromise
      assert.equal(reentrantContext.getStore().tag, 'outer-await')
    })
    innerRaw = await innerPromise
    const outerClient = com.projectAs(outerRaw, IAudioClient)
    const innerEndpoint = com.projectAs(innerRaw, IAudioEndpointVolume)
    assert.equal(outerClient.getBufferSize(), 384)
    assert.equal(innerEndpoint.getChannelCount(), 2)
    outerClient.release()
    innerEndpoint.release()
  } finally {
    hook.disable()
    delete Object.prototype.then
    if (originalCtorDesc) {
      Object.defineProperty(OriginalPromise.prototype, 'constructor', originalCtorDesc)
    }
    if (originalThenDesc) {
      Object.defineProperty(OriginalPromise.prototype, 'then', originalThenDesc)
    }
    globalThis.Promise = OriginalPromise
  }
  outerRaw.release()
  innerRaw.release()
  await clean(2)
  assert.equal(stats().startCalls, 3)
  assert.equal(stats().resultCalls, 2)
} else if (scenario.startsWith('teardown-')) {
  native.initializeCom(1)
  const worker = new Worker(new URL('./native-completion-worker.mjs', import.meta.url), {
    workerData: { runtimePath, generatedRoot, scenario },
  })
  await new Promise((resolve, reject) => {
    worker.once('message', resolve)
    worker.once('error', reject)
  })
  if (scenario === 'teardown-inflight') {
    await until(() => stats().callbackEntered)
  }
  await worker.terminate()
  const collectedBeforeCleanup = stats().resultCalls
  // Node may drain an already-queued callback on its still-valid owner
  // apartment before running cleanup hooks. Late callbacks must not collect.
  if (scenario === 'teardown-queued') assert.ok(collectedBeforeCleanup <= 1)
  else assert.equal(collectedBeforeCleanup, 0)
  native.comCompletionTestRelease()
  await until(() => stats().operationCreated === stats().operationDropped && stats().signalsLive === 0)
  const s = stats()
  assert.equal(s.callbacks, 1)
  assert.equal(s.mtaCallbacks, 1)
  assert.equal(s.callbackErrors, 0)
  assert.equal(s.callbackHresult, 0)
  assert.equal(s.resultCreated, collectedBeforeCleanup)
  assert.equal(s.resultDropped, collectedBeforeCleanup)
  assert.equal(s.resultCalls, collectedBeforeCleanup)
  assert.equal(s.wrongThread, 0)
  assert.equal(s.marshalingErrors, 0)
} else {
  throw new Error(`Unknown scenario ${scenario}`)
}

if (scenario !== 'liveness') console.log(`native-completion:${scenario}:ok`)
