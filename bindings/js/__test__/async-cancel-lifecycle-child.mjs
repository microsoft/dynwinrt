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
const { inspectError } = require(join(runtimeDir, 'winrt.js'))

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

  assert.throws(() => native.unwrapNativeValue(op), /single-shot WinRT async operation/)
  const promise = op.toPromise()
  await firstToken
  const countAtCancel = tokens.length
  cancelled = true
  op.cancel()

  await assert.rejects(promise, (error) => {
    assert.match(error.message, /Async operation was canceled/)
    assert.equal(error.code, 'ERR_WINRT_CANCELED')
    assert.equal(error.dynwinrtCode, error.code)
    assert.equal(error.surface, 'winrt')
    assert.equal(inspectError(error).code, error.code)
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
    assert.equal(error.dynwinrtCode, 'ERR_ACCESS_DENIED')
    assert.equal(error.surface, 'winrt')
    assert.equal(error.win32Error, 5)
    assert.equal(error.hresultHex, '0x80070005')
    assert.equal(error.retryable, false)
    assert.equal(typeof error.remediation, 'string')
    assert.equal(inspectError(error).code, error.dynwinrtCode)
    assert.equal(error.code, undefined)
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
    assert.equal(error.code, undefined)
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

// 12. Customized Promise constructor retaining/re-invoking executor after return
// must be ignored safely (no stack UAF, no ref overwrite) and mutable Promise.resolve
// must not corrupt resolved_bool_promise fast paths.
{
  const OrigPromise = globalThis.Promise
  const origResolve = OrigPromise.resolve
  const resource = new native.TestSlowCancelResource()
  const handle = resource.startOperation({
    mode: 'complete',
    agile: true,
    progressIntervalMs: 5,
    resultText: 'executor-sealed',
  })
  const op = handle.takeValue()
  const probe = handle.takeProbe()
  // Mutate Promise.resolve to verify resolved_bool_promise doesn't trust it.
  OrigPromise.resolve = () => 'not-a-promise'
  try {
    assert.equal(await op.toPromise().then((v) => v.toString()), 'executor-sealed')
    assert.equal(await op.waitTerminal(0), true)
  } finally {
    OrigPromise.resolve = origResolve
  }
  assert.equal(probe.waitWorkerExit(5000), true)
  resource.close()

  // Fresh Worker with a customized globalThis.Promise that retains and re-invokes
  // the executor after toPromise() has returned.
  const { Worker } = await import('node:worker_threads')
  const worker = new Worker(
    `
    const { parentPort, workerData } = require('node:worker_threads');
    const Orig = globalThis.Promise;
    let savedExecutor = null;
    class WrappingPromise extends Orig {
      constructor(exec) {
        if (!savedExecutor) savedExecutor = exec;
        super(exec);
      }
    }
    globalThis.Promise = WrappingPromise;
    const native = require(workerData.runtimePath);
    native.roInitialize(1);
    const resource = new native.TestSlowCancelResource();
    const handle = resource.startOperation({
      mode: 'complete',
      agile: true,
      progressIntervalMs: 5,
      resultText: 'wrapped-ok',
    });
    const op = handle.takeValue();
    const probe = handle.takeProbe();
    const p = op.toPromise();
    // Late/repeated invocation after create_async_promise_raw returned must be a safe no-op.
    savedExecutor(() => { throw new Error('must not overwrite resolve'); }, () => {});
    p.then((v) => {
      const text = v.toString();
      probe.waitWorkerExit(5000);
      resource.close();
      parentPort.postMessage(text);
    }, (err) => parentPort.postMessage('ERR:' + err.message));
    `,
    { eval: true, workerData: { runtimePath: join(runtimeDir, 'index.js') } },
  )
  const workerResult = await new Promise((resolve, reject) => {
    worker.once('message', resolve)
    worker.once('error', reject)
  })
  await worker.terminate()
  assert.equal(workerResult, 'wrapped-ok')
}

// 13. Review #2 Medium #2: unobservable cancel (put_Completed registration fails) ->
// caller releases op -> apartment exit fails closed while op is running, then succeeds
// once native op reaches terminal state (owner-thread prune queries IAsyncInfo::Status).
{
  const { Worker } = await import('node:worker_threads')
  const worker = new Worker(
    `
    const { parentPort, workerData } = require('node:worker_threads');
    const assert = require('node:assert/strict');
    const native = require(workerData.runtimePath);
    const apt = native.enterRoApartment(native.RO_INIT_MULTITHREADED);
    const resource = new native.TestSlowCancelResource();
    const handle = resource.startOperation({
      mode: 'ignore_cancel',
      agile: true,
      progressIntervalMs: 5,
      resultText: 'unobs-apartment',
    });
    const op = handle.takeValue();
    const probe = handle.takeProbe();
    // Force put_Completed to fail with E_ILLEGAL_DELEGATE_ASSIGNMENT inside op.cancel().
    native.testPreattachCompletedHandler(op);
    assert.throws(() => op.cancel(), (err) => err.hresult === (0x80000018 | 0));
    // Caller releases its JS handle while native op is still hung.
    op.release();
    // Apartment teardown must fail closed while unobservable op is still active.
    assert.throws(() => apt.dispose(), /still winding down/);
    // Now finish the native op and verify owner-thread prune queries IAsyncInfo::Status
    // and unblocks clean apartment exit.
    probe.releaseHung();
    assert.equal(probe.waitWorkerExit(5000), true);
    apt.dispose();
    resource.close();
    parentPort.postMessage('unobs-apt-ok');
    `,
    { eval: true, workerData: { runtimePath: join(runtimeDir, 'index.js') } },
  )
  const unobsResult = await new Promise((resolve, reject) => {
    worker.once('message', resolve)
    worker.once('error', reject)
  })
  await worker.terminate()
  assert.equal(unobsResult, 'unobs-apt-ok')
}

// 14. External review Medium #1: observable cancelled op completing immediately before
// apartment teardown (with zero event-loop yield for TSFN pruning) must synchronously
// release all retained COM references in retained_cancelled before RoUninitialize() runs.
{
  const { Worker } = await import('node:worker_threads')
  const worker = new Worker(
    `
    const { parentPort, workerData } = require('node:worker_threads');
    const assert = require('node:assert/strict');
    const native = require(workerData.runtimePath);
    for (let i = 0; i < 10; i += 1) {
      const apt = native.enterRoApartment(native.RO_INIT_MULTITHREADED);
      const resource = new native.TestSlowCancelResource();
      const handle = resource.startOperation({
        mode: 'ignore_cancel',
        agile: true,
        progressIntervalMs: 5,
        resultText: 'teardown-race-' + i,
      });
      const op = handle.takeValue();
      const probe = handle.takeProbe();
      op.cancel({ force: true });
      // Release JS handle immediately; only dispatcher.retained_cancelled holds the COM ref.
      op.release();
      assert.equal(native.testRetainedCancelledCount(), 1);
      assert.throws(() => apt.dispose(), /still winding down/);
      // Complete native op and call apt.dispose() synchronously with ZERO event-loop turns
      // so the queued TSFN PruneCancelled work cannot run first.
      probe.releaseHung();
      assert.equal(probe.waitWorkerExit(5000), true);
      apt.dispose();
      assert.equal(
        native.testRetainedCancelledCount(),
        0,
        'round ' + i + ': retained_cancelled must be empty when RoUninitialize runs',
      );
      resource.close();
    }
    parentPort.postMessage('obs-apt-prune-ok');
    `,
    { eval: true, workerData: { runtimePath: join(runtimeDir, 'index.js') } },
  )
  const raceResult = await new Promise((resolve, reject) => {
    worker.once('message', resolve)
    worker.once('error', reject)
  })
  await worker.terminate()
  assert.equal(raceResult, 'obs-apt-prune-ok')
}

assert.equal(native.testLiveAsyncPromiseResourceCount(), 0)
console.log('js-async-cancel-lifecycle-ok')
