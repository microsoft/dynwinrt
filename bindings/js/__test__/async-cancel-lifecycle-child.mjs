// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { AsyncLocalStorage } from 'node:async_hooks'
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

  const als = new AsyncLocalStorage()
  const observedStores = []
  const tokens = []
  let cancelled = false
  let resolveFirst
  const firstToken = new Promise((resolve) => {
    resolveFirst = resolve
  })

  als.run('progress-als-ctx', () => {
    op.onProgress((value) => {
      observedStores.push(als.getStore())
      const text = value.toString()
      tokens.push(text)
      if (!cancelled) {
        resolveFirst()
      }
    })
  })

  const promise = op.toPromise()
  await firstToken
  const countAtCancel = tokens.length
  cancelled = true
  op.cancel()

  await assert.rejects(promise, (error) => {
    assert.match(error.message, /Async operation was canceled/)
    assert.equal(error.code, 'ERR_WINRT_CANCELED')
    assert.equal(error.hresult, undefined)
    return true
  })
  assert.ok(probe.cancelCount >= 1)
  assert.equal(probe.completedInvocations, 1)
  assert.ok(probe.postCancelProgressInvocations >= 1)
  assert.equal(resource.activeOps, 0)
  assert.ok(observedStores.length >= 1 && observedStores.every((s) => s === 'progress-als-ctx'))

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
  await assert.rejects(op.toPromise(), (error) => {
    assert.match(error.message, /Async operation failed/)
    assert.equal(error.hresult, -2147024891)
    assert.equal(error.code, 'GenericFailure')
    return true
  })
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

  assert.throws(() => op.onProgress(async () => {}), /synchronous/)

  const firstPromise = op.toPromise()
  // Second toPromise() fails with E_ILLEGAL_DELEGATE_ASSIGNMENT while op is still Started.
  await assert.rejects(op.toPromise(), (error) => {
    assert.match(error.message, /Async operation failed/)
    assert.equal(error.hresult, 0x80000018 | 0)
    assert.equal(error.code, 'GenericFailure')
    return true
  })

  // Multiple onProgress registrations swap the JS target cleanly without E_ILLEGAL_DELEGATE_ASSIGNMENT.
  op.onProgress(() => {})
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
  assert.equal(await op.waitTerminal(0), true)
  resource.close()
  assert.equal(resource.closedWhileActive, false)
  assert.equal(probe.waitWorkerExit(5000), true)
  result.release()
  op.release()
}

// 5. Non-cooperative cancel: cooperative cancel stays pending; cancel({ force: true }) detaches
// immediately while waitTerminal() tracks true native completion without blocking the event loop.
{
  const resource = new native.TestSlowCancelResource()
  const handle = resource.startOperation({
    mode: 'ignore_cancel',
    agile: true,
    progressIntervalMs: 5,
    resultText: 'never-delivered',
  })
  const op = handle.takeValue()
  const probe = handle.takeProbe()
  const promise = op.toPromise()

  op.cancel()
  assert.equal(await op.waitTerminal(25), false)
  op.cancel()
  assert.equal(await op.waitTerminal(0), false)

  op.cancel({ force: true })
  await assert.rejects(promise, (error) => {
    assert.equal(error.code, 'ERR_WINRT_CANCELED')
    assert.equal(error.hresult, undefined)
    assert.match(error.message, /detached before native terminal completion/)
    return true
  })
  assert.equal(op.isTerminal(), false)
  assert.equal(await op.waitTerminal(25), false)
  // Releasing the COM handle after force-cancel still keeps pure-Rust terminal tracking intact.
  op.release()
  assert.equal(op.isTerminal(), false)

  probe.releaseHung()
  assert.equal(await op.waitTerminal(5000), true)
  assert.equal(op.isTerminal(), true)
  assert.equal(probe.completedInvocations, 1)
  resource.close()
  assert.equal(resource.closedWhileActive, false)
  assert.equal(probe.waitWorkerExit(5000), true)
}

// 9. Re-review #2: explicit release() on an unobserved op must NOT fabricate terminal === true.
{
  const resource = new native.TestSlowCancelResource()
  const handle = resource.startOperation({
    mode: 'ignore_cancel',
    agile: true,
    progressIntervalMs: 5,
    resultText: 'released-unobserved',
  })
  const op = handle.takeValue()
  const probe = handle.takeProbe()
  op.release()
  assert.equal(op.isTerminal(), false)
  assert.throws(() => op.waitTerminal(0), /released before a completion observer/)
  probe.releaseHung()
  assert.equal(probe.waitWorkerExit(5000), true)
  resource.close()
}

// 10. Re-review #4 & #5: repeated timed waitTerminal polls must not accumulate waiters,
// large native timeouts (>= 2**32 ms) must not expire early or turn INFINITE,
// and > Number.MAX_SAFE_INTEGER must reject synchronously.
{
  const resource = new native.TestSlowCancelResource()
  const handle = resource.startOperation({
    mode: 'ignore_cancel',
    agile: true,
    progressIntervalMs: 10,
    resultText: 'waiter-poll',
  })
  const op = handle.takeValue()
  const probe = handle.takeProbe()
  for (let i = 0; i < 20; i += 1) {
    assert.equal(await op.waitTerminal(1), false)
  }
  assert.equal(native.testAsyncWaiterCount(op), 0)
  assert.throws(() => op.waitTerminal(1e20), /MAX_SAFE_INTEGER/)

  const largeWait = op.waitTerminal(2 ** 32)
  await new Promise((r) => setTimeout(r, 25))
  assert.equal(op.isTerminal(), false)
  probe.releaseHung()
  assert.equal(await largeWait, true)
  assert.equal(native.testAsyncWaiterCount(op), 0)
  assert.equal(probe.waitWorkerExit(5000), true)
  resource.close()
}

// 11. AsyncLocalStorage preservation across toPromise() settlement.
{
  const { AsyncLocalStorage } = await import('node:async_hooks')
  const als = new AsyncLocalStorage()
  const resource = new native.TestSlowCancelResource()
  await als.run({ tag: 'winrt-promise-als' }, async () => {
    const handle = resource.startOperation({
      mode: 'complete',
      agile: true,
      progressIntervalMs: 5,
      initialProgress: 1,
      resultText: 'als-ok',
    })
    const op = handle.takeValue()
    const probe = handle.takeProbe()
    const result = await op.toPromise()
    assert.equal(result.toString(), 'als-ok')
    assert.equal(als.getStore()?.tag, 'winrt-promise-als')
    assert.equal(probe.waitWorkerExit(5000), true)
  })
  resource.close()
}

assert.equal(native.testLiveAsyncPromiseResourceCount(), 0)
console.log('js-async-cancel-lifecycle-ok')
