// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { once } from 'node:events'
import { createRequire } from 'node:module'
import { Worker } from 'node:worker_threads'

const runtimePath = process.env.DYNWINRT_TEST_RUNTIME
const mode = process.argv[2] ?? 'terminate'
if (mode !== 'terminate' && mode !== 'natural-exit') {
  throw new Error(`Unknown COM sink worker mode: ${mode}`)
}
const terminate = mode === 'terminate'
const runtime = createRequire(import.meta.url)(runtimePath)
const worker = new Worker(new URL('./tsfn-worker-com-sink-worker.mjs', import.meta.url), {
  workerData: { runtimePath, terminate },
})

const exited = once(worker, 'exit')
const [message] = await once(worker, 'message')
assert.equal(message, 'retained')
if (terminate) {
  await worker.terminate()
}
const [exitCode] = await exited
if (!terminate) {
  assert.equal(exitCode, 0)
}

const hr = runtime.tsfnTestInvokeRetainedComSink()
console.log(`late-com-sink-hr:${hr}`)
assert.equal(hr, 0x8001010e | 0)
runtime.tsfnTestReleaseRetainedComSink()
