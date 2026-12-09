// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import fs from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { Worker } from 'node:worker_threads'

const require = createRequire(import.meta.url)
const runtimeDir = join(dirname(fileURLToPath(import.meta.url)), '..', 'dist')
const native = require(join(runtimeDir, 'index.js'))

// Wait for the parent to close the read end of our stderr pipe before proceeding.
const signal = await new Promise((resolve, reject) => {
  let chunks = ''
  process.stdin.setEncoding('utf8')
  process.stdin.on('data', (chunk) => {
    chunks += chunk
  })
  process.stdin.on('end', () => resolve(chunks))
  process.stdin.on('error', reject)
})
assert.ok(signal.includes('go'), `unexpected stdin signal: ${JSON.stringify(signal)}`)

// Confirm stderr is genuinely broken so raw Rust `eprintln!` would panic.
assert.throws(() => fs.writeSync(2, 'probe\n'), 'expected stderr write to fail on a closed/broken pipe')

native.roInitialize(1)

// 1. Deterministic progress delivery under broken stderr + DYNWINRT_ASYNC_TRACE=1.
{
  const resource = new native.TestSlowCancelResource()
  const handle = resource.startOperation({
    mode: 'complete',
    agile: true,
    progressIntervalMs: 5,
    initialProgress: 3,
    resultText: 'broken-stderr-progress-done',
  })
  const op = handle.takeValue()
  const probe = handle.takeProbe()
  const tokens = []
  op.onProgress((value) => {
    tokens.push(value.toString())
  })

  const result = await op.toPromise()
  assert.equal(result.toString(), 'broken-stderr-progress-done')
  assert.equal(probe.waitWorkerExit(5000), true)
  assert.ok(tokens.length > 0, 'expected deterministic onProgress notifications under broken stderr')
  resource.close()
  result.release()
  op.release()
}

// 2. Worker termination while onProgress is actively firing (exercises napi::Status::Closing teardown under broken stderr).
{
  const workerCode = `
    const { parentPort, workerData } = require('node:worker_threads')
    const native = require(workerData.nativePath)
    native.roInitialize(1)
    const resource = new native.TestSlowCancelResource()
    const handle = resource.startOperation({
      mode: 'slow_cancel',
      agile: true,
      progressIntervalMs: 2,
      cancelDelayMs: 60,
      postCancelProgress: 8,
    })
    const op = handle.takeValue()
    let notified = false
    op.onProgress(() => {
      if (!notified) {
        notified = true
        parentPort.postMessage('progress-active')
      }
    })
    op.toPromise().catch(() => {})
  `

  const worker = new Worker(workerCode, {
    eval: true,
    workerData: { nativePath: join(runtimeDir, 'index.js') },
  })
  await new Promise((resolve, reject) => {
    worker.once('message', (msg) => {
      assert.equal(msg, 'progress-active')
      resolve()
    })
    worker.once('error', reject)
    worker.once('exit', (code) => reject(new Error(`worker exited early with code ${code}`)))
  })
  await worker.terminate()
}

console.log('broken-stderr-async-hooks-ok')
