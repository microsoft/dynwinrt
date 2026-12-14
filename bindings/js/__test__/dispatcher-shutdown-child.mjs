// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import asyncHooks from 'node:async_hooks'
import { createRequire } from 'node:module'
import createOwnerAsync from './fixtures/owner-async.cjs'

const require = createRequire(import.meta.url)
const runtime = require(process.env.DYNWINRT_TEST_RUNTIME ?? '../dist/winrt.js')
const {
  DynWinRtMethodSig,
  DynWinRtType,
  DynWinRtValue,
  WinGuid,
  registerWinuiDispatcherQueue,
  roInitialize,
  unregisterWinuiDispatcherQueue,
} = runtime

const ASYNC_STATUS_STARTED = 0
const ASYNC_STATUS_COMPLETED = 1
const COMPLETION_WAIT_TIMEOUT_MS = 30_000
const COMPLETION_POLL_INTERVAL_MS = 10

async function waitForOperationsCompleted(operations, timeoutMs = COMPLETION_WAIT_TIMEOUT_MS) {
  const deadline = performance.now() + timeoutMs
  while (true) {
    let pending = 0
    for (const operation of operations) {
      const status = operation.asyncStatus()
      if (status === ASYNC_STATUS_STARTED) {
        pending += 1
      } else if (status !== ASYNC_STATUS_COMPLETED) {
        const errorCode = (operation.asyncErrorCode() >>> 0).toString(16).padStart(8, '0')
        throw new Error(
          `Expected GetFileFromPathAsync to complete (status=${ASYNC_STATUS_COMPLETED}), got status=${status} (hr=0x${errorCode})`,
        )
      }
    }
    if (pending === 0) {
      return
    }
    const remainingMs = Math.ceil(deadline - performance.now())
    if (remainingMs <= 0) {
      throw new Error(
        `Timed out after ${timeoutMs}ms waiting for ${pending}/${operations.length} GetFileFromPathAsync operations to complete`,
      )
    }
    await new Promise((resolve) => setTimeout(resolve, Math.min(COMPLETION_POLL_INTERVAL_MS, remainingMs)))
  }
}

roInitialize(0)

const staticsIid = WinGuid.parse('5984c710-daf2-43c8-8bb4-a4d3eacfd03f')
const storageFileIid = WinGuid.parse('fa3f6186-4214-428c-a64c-14c9ac7315ea')
const storageFileType = DynWinRtType.runtimeClass('Windows.Storage.StorageFile', DynWinRtType.interface(storageFileIid))
const staticsType = DynWinRtType.registerInterface('IStorageFileStaticsShutdownAsyncTest', staticsIid).addMethod(
  'GetFileFromPathAsync',
  new DynWinRtMethodSig().addIn(DynWinRtType.hstring()).addOut(DynWinRtType.iAsyncOperation(storageFileType)),
)
const statics = DynWinRtValue.activationFactory('Windows.Storage.StorageFile').cast(staticsIid)
const operations = Array.from({ length: 16 }, () =>
  staticsType.methodByName('GetFileFromPathAsync').invoke(statics, [DynWinRtValue.hstring(process.execPath)]),
)
// Wait on observable IAsyncInfo.Status before calling toPromise() so
// AsyncCompletion::attach sees Completed and synchronously enqueues every
// settlement onto the registered WinUI DispatcherQueue without fixed sleeps.
await waitForOperationsCompleted(operations)

registerWinuiDispatcherQueue()
const queuedAction = createOwnerAsync(runtime, { kind: 'action', completed: true })
const queuedOperation = createOwnerAsync(runtime, {
  kind: 'operationString',
  completed: true,
  resultText: 'queued-operation',
})
const lateAction = createOwnerAsync(runtime, { kind: 'action', fail: true })
const lateOperation = createOwnerAsync(runtime, {
  kind: 'operationString',
  resultText: 'late-operation',
})
const queuedActionPromise = queuedAction.operation.toPromise()
const queuedOperationPromise = queuedOperation.operation.toPromise()
const lateActionRejection = assert.rejects(lateAction.operation.toPromise(), /0x80004005/i)
const lateOperationPromise = lateOperation.operation.toPromise()
const settlementCounts = operations.map(() => 0)
const order = []
const asyncPromiseIds = new Set()
let insideUnregister = false
let directSettlementCallbacks = 0
const hook = asyncHooks.createHook({
  init(asyncId, type) {
    if (type === 'dynwinrt.asyncPromise') {
      asyncPromiseIds.add(asyncId)
    }
  },
  before(asyncId) {
    if (insideUnregister && asyncPromiseIds.has(asyncId)) {
      directSettlementCallbacks += 1
    }
  },
})
hook.enable()
const promises = operations.map((operation, index) =>
  operation.toPromise().then((file) => {
    settlementCounts[index] += 1
    order.push(index)
    file.cast(storageFileIid)
  }),
)
assert.deepEqual(
  settlementCounts,
  operations.map(() => 0),
)

insideUnregister = true
assert.equal(queuedAction.resultCalls, 0)
assert.equal(queuedOperation.resultCalls, 0)
unregisterWinuiDispatcherQueue()
insideUnregister = false
assert.equal(queuedAction.resultCalls, 1)
assert.equal(queuedOperation.resultCalls, 1)
lateAction.finish()
lateOperation.finish()
order.push('unregister-returned')
assert.equal(directSettlementCallbacks, operations.length)
assert.deepEqual(
  settlementCounts,
  operations.map(() => 0),
)
await Promise.all(promises)
assert.equal((await queuedActionPromise).toNumber(), 0)
assert.equal((await queuedOperationPromise).toString(), 'queued-operation')
await lateActionRejection
assert.equal((await lateOperationPromise).toString(), 'late-operation')
assert.equal(lateAction.resultCalls, 1)
assert.equal(lateOperation.resultCalls, 1)
queuedAction.dispose()
queuedOperation.dispose()
lateAction.dispose()
lateOperation.dispose()
await new Promise((resolve) => setImmediate(resolve))
hook.disable()
assert.deepEqual(
  settlementCounts,
  operations.map(() => 1),
)
assert.equal(order[0], 'unregister-returned')

console.log('dispatcher-shutdown-ok')
