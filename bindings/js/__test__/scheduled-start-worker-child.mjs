// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { fileURLToPath } from 'node:url'
import { Worker } from 'node:worker_threads'

const runtimePath = process.env.DYNWINRT_TEST_RUNTIME ?? fileURLToPath(new URL('../dist/winrt.js', import.meta.url))
createRequire(import.meta.url)(runtimePath)

async function runWorker(mode) {
  const worker = new Worker(new URL('./scheduled-start-worker.mjs', import.meta.url), {
    workerData: { runtimePath, mode },
  })
  const message = await new Promise((resolve, reject) => {
    worker.once('message', resolve)
    worker.once('error', reject)
  })
  if (mode === 'terminate-pending') {
    assert.equal(message, 'scheduled')
    await worker.terminate()
  } else if (mode === 'exit-pending') {
    assert.equal(message, 'exiting')
    const exitCode = await new Promise((resolve) => worker.once('exit', resolve))
    assert.equal(exitCode, 0)
  } else {
    assert.equal(message, 'completed')
    const exitCode = await new Promise((resolve) => worker.once('exit', resolve))
    assert.equal(exitCode, 0)
  }
}

await runWorker('complete')
await runWorker('terminate-pending')
await runWorker('exit-pending')
await runWorker('complete')

console.log('scheduled-start-worker-ok')
