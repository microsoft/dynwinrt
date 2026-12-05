// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import asyncHooks, { AsyncLocalStorage } from 'node:async_hooks'
import { createRequire } from 'node:module'
import { parentPort, workerData } from 'node:worker_threads'

const runtime = createRequire(import.meta.url)(workerData.runtimePath)
const { DynWinRtMethodSig, DynWinRtType, DynWinRtValue, WinGuid, roInitialize } = runtime

roInitialize(0)

const factoryIid = WinGuid.parse('44a9796f-723e-4fdf-a218-033e75b0c084')
const uriIid = WinGuid.parse('9e365e57-48b2-4160-956f-c7385120bbfc')
const uriFactoryType = DynWinRtType.registerInterface('IScheduledStartTestUriFactory', factoryIid).addMethod(
  'CreateUri',
  new DynWinRtMethodSig().addIn(DynWinRtType.hstring()).addOut(DynWinRtType.object()),
)
const uriType = DynWinRtType.registerInterface('IScheduledStartTestUri', uriIid).addMethod(
  'get_AbsoluteUri',
  new DynWinRtMethodSig().addOut(DynWinRtType.hstring()),
)
const activation = DynWinRtValue.activationFactory('Windows.Foundation.Uri')
const factory = activation.cast(factoryIid)
const created = uriFactoryType
  .method(6)
  .invoke(factory, [DynWinRtValue.hstring('https://example.com/scheduled')])
const uri = created.cast(uriIid)

if (workerData.mode === 'complete') {
  const storage = new AsyncLocalStorage()
  // Attach a throwing Proxy prototype to the async_hooks resource so any
  // liveness probe touching resource or prototypes would fail and hang.
  const hook = asyncHooks.createHook({
    init(_asyncId, type, _triggerAsyncId, resource) {
      if (type === 'dynwinrt.winuiApplicationStart' && resource && typeof resource === 'object') {
        Object.setPrototypeOf(
          resource,
          new Proxy(
            {},
            {
              has() {
                throw new Error('unexpected prototype probe on async_hooks resource')
              },
            },
          ),
        )
      }
    },
  })
  hook.enable()
  try {
    const observed = await storage.run('scheduled-als-token', async () => {
      const resolved = await uriType.method(6).invokeScheduled(uri, [])
      assert.equal(resolved, undefined)
      return storage.getStore()
    })
    assert.equal(observed, 'scheduled-als-token')
    // Also verify rejection settlement path cleans up cleanly.
    await assert.rejects(
      uriType.method(6).invokeScheduled(DynWinRtValue.nullValue(), []),
      /Scheduled WinUI Start requires an Object target/,
    )
  } finally {
    hook.disable()
  }
  uri.release()
  created.release()
  factory.release()
  activation.release()
  parentPort.postMessage('completed')
} else if (workerData.mode === 'terminate-pending') {
  // Schedule multiple uv_async_t handles and block before libuv can pump them,
  // forcing termination teardown to abandon and close them cleanly.
  uriType.method(6).invokeScheduled(uri, [])
  uriType.method(6).invokeScheduled(uri, [])
  parentPort.postMessage('scheduled')
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 5_000)
} else if (workerData.mode === 'exit-pending') {
  // Exit the worker immediately while uv_async_t handles are still open so
  // env_cleanup_hook directly cleans up StartPromise and calls uv_close.
  uriType.method(6).invokeScheduled(uri, [])
  uriType.method(6).invokeScheduled(uri, [])
  parentPort.postMessage('exiting')
  process.exit(0)
} else {
  assert.fail(`Unknown worker mode: ${workerData.mode}`)
}
