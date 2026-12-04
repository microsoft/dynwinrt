// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { fileURLToPath } from 'node:url'
import { dirname, join } from 'node:path'

const require = createRequire(import.meta.url)
const runtimeDir = join(dirname(fileURLToPath(import.meta.url)), '..', 'dist')
const native = require(join(runtimeDir, 'index.js'))

native.roInitialize(1)

// 1. Slow-canceling op with AbortSignal-style cancel + progress + immediate close()
{
  const resource = new native.TestSlowCancelResource()
  const handle = resource.startOperation({
    mode: 'slow_cancel',
    agile: true,
    progressIntervalMs: 3,
    cancelDelayMs: 80,
    postCancelProgress: 4,
  })
  const op = handle.takeValue()
  const probe = handle.takeProbe()

  const tokens = []
  let cancelled = false
  let resolveFirst
  const firstToken = new Promise((resolve) => {
    resolveFirst = resolve
  })

  op.onProgress((value) => {
    const text = value.toString()
    tokens.push(text)
    if (!cancelled) {
      resolveFirst()
    }
  })

  const promise = op.toPromise()
  await firstToken
  const countAtCancel = tokens.length
  cancelled = true
  op.cancel()

  await assert.rejects(promise, /Async operation was canceled/)
  assert.ok(probe.cancelCount >= 1)
  assert.equal(probe.completedInvocations, 1)
  assert.ok(probe.postCancelProgressInvocations >= 1)
  assert.equal(resource.activeOps, 0)

  // Immediate resource.close() after await rejects must not hit active worker.
  resource.close()
  assert.equal(resource.closedWhileActive, false)
  assert.equal(resource.useAfterCloseCount, 0)
  assert.equal(probe.waitWorkerExit(5000), true)
  // Any progress tokens already queued before cancel may drain, but no post-cancel tokens are queued.
  assert.ok(tokens.every((t) => !t.startsWith('post-cancel-')), `unexpected post-cancel tokens: ${tokens}`)
  assert.ok(countAtCancel >= 1)
  op.release()
}

// 2. Fast-completed op: onProgress() after completion must be a clean no-op
{
  const resource = new native.TestSlowCancelResource()
  const handle = resource.startOperation({
    mode: 'complete',
    agile: true,
    progressIntervalMs: 1,
    initialProgress: 1,
    resultText: 'done-fast',
  })
  const op = handle.takeValue()
  const probe = handle.takeProbe()
  const result = await op.toPromise()
  assert.equal(result.toString(), 'done-fast')
  assert.equal(probe.waitWorkerExit(5000), true)

  // Must not throw SetProgress failed after terminal state
  op.onProgress(() => {
    throw new Error('progress should not fire after completion')
  })
  resource.close()
  assert.equal(resource.closedWhileActive, false)
  result.release()
  op.release()
}

// 3. Error mode rejects with native failure
{
  const resource = new native.TestSlowCancelResource()
  const handle = resource.startOperation({
    mode: 'error',
    agile: true,
    progressIntervalMs: 1,
    initialProgress: 1,
    errorHresult: -2147024891, // E_ACCESSDENIED
  })
  const op = handle.takeValue()
  const probe = handle.takeProbe()
  await assert.rejects(op.toPromise(), /Async operation failed/)
  assert.equal(probe.completedInvocations, 1)
  resource.close()
  assert.equal(resource.closedWhileActive, false)
  assert.equal(probe.waitWorkerExit(5000), true)
  op.release()
}

// 4. Duplicate toPromise() while Started must NOT disable progress callbacks for the first promise
{
  const resource = new native.TestSlowCancelResource()
  const handle = resource.startOperation({
    mode: 'ignore_cancel',
    agile: true,
    progressIntervalMs: 4,
    resultText: 'dup-ok',
  })
  const op = handle.takeValue()
  const probe = handle.takeProbe()

  const firstPromise = op.toPromise()
  // Second toPromise() fails with E_ILLEGAL_DELEGATE_ASSIGNMENT while op is still Started.
  await assert.rejects(op.toPromise(), /Async operation failed/)

  let resolveProgress
  const progressSeen = new Promise((resolve) => {
    resolveProgress = resolve
  })
  const tokens = []
  op.onProgress((value) => {
    tokens.push(value.toString())
    resolveProgress()
  })

  await progressSeen
  assert.ok(tokens.length >= 1, 'progress callbacks must remain active after duplicate toPromise() failure')

  probe.releaseHung()
  const result = await firstPromise
  assert.equal(result.toString(), 'dup-ok')
  resource.close()
  assert.equal(resource.closedWhileActive, false)
  assert.equal(probe.waitWorkerExit(5000), true)
  result.release()
  op.release()
}

console.log('js-async-cancel-lifecycle-ok')
