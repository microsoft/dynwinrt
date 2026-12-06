// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { Worker } from 'node:worker_threads'

const runtimePath = process.env.DYNWINRT_TEST_RUNTIME
const runtime = createRequire(import.meta.url)(runtimePath)
runtime.roInitialize(1)

const finalizedBefore = runtime.tsfnTestFinalizedElementFactoryCount()
const worker = new Worker(new URL('./element-factory-worker.mjs', import.meta.url), {
  workerData: { runtimePath },
})

await new Promise((resolve, reject) => {
  worker.once('message', resolve)
  worker.once('error', reject)
})
await worker.terminate()

const finalizedAfter = runtime.tsfnTestFinalizedElementFactoryCount()
assert.equal(finalizedAfter, finalizedBefore + 1, 'env cleanup hook must finalize element factory callbacks')

const arg = runtime.DynWinRtValue.activationFactory('Windows.Foundation.Uri')
const RPC_E_WRONG_THREAD = 0x8001010e | 0
assert.equal(runtime.tsfnTestInvokeRetainedElementFactoryGet(arg, false), RPC_E_WRONG_THREAD)
assert.equal(runtime.tsfnTestInvokeRetainedElementFactoryRecycle(arg, false), RPC_E_WRONG_THREAD)
runtime.tsfnTestReleaseRetainedElementFactory(true)
arg.release()

console.log('element-factory-worker-ok')
