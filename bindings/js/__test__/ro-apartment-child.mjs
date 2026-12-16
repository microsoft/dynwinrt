// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const require = createRequire(import.meta.url)
const distDir = join(dirname(fileURLToPath(import.meta.url)), '..', 'dist')
const runtime = require(join(distDir, 'winrt.js'))
const native = require(join(distDir, 'index.js'))

const RPC_E_CHANGED_MODE = 0x80010106 | 0

assert.equal(runtime.RO_INIT_SINGLETHREADED, 0)
assert.equal(runtime.RO_INIT_MULTITHREADED, 1)

// Unmatched roUninitialize() must fail before any roInitialize() call.
assert.throws(() => runtime.roUninitialize(), /requires a matching successful roInitialize/)

// STA -> same-mode re-entry (S_FALSE) succeeds; incompatible MTA fails with RPC_E_CHANGED_MODE.
runtime.roInitialize(runtime.RO_INIT_SINGLETHREADED)
runtime.roInitialize(runtime.RO_INIT_SINGLETHREADED)
assert.throws(
  () => runtime.roInitialize(runtime.RO_INIT_MULTITHREADED),
  (error) => {
    assert.equal(error.hresult, RPC_E_CHANGED_MODE)
    assert.equal(error.code, 'GenericFailure')
    assert.match(error.message, /0x80010106/i)
    return true
  },
)

// Failed roInitialize() must not alter the manual init count.
runtime.roUninitialize()
runtime.roUninitialize()
assert.throws(() => runtime.roUninitialize(), /requires a matching successful roInitialize/)

// enterRoApartment() returns a disposable RAII handle supporting [Symbol.dispose]().
const mta = runtime.enterRoApartment(runtime.RO_INIT_MULTITHREADED)
assert.equal(mta.apartmentType, runtime.RO_INIT_MULTITHREADED)
assert.equal(mta.disposed, false)
assert.throws(
  () => runtime.enterRoApartment(runtime.RO_INIT_SINGLETHREADED),
  (error) => error.hresult === RPC_E_CHANGED_MODE && error.code === 'GenericFailure',
)
assert.throws(() => runtime.roUninitialize(), /requires a matching successful roInitialize/)

if (typeof Symbol.dispose === 'symbol') {
  assert.equal(typeof mta[Symbol.dispose], 'function')
  mta[Symbol.dispose]()
} else {
  mta.dispose()
}
assert.equal(mta.disposed, true)
// Idempotent repeat dispose.
mta.dispose()

// After leaving MTA, entering STA via enterRoApartment() succeeds cleanly.
const sta = runtime.enterRoApartment(runtime.RO_INIT_SINGLETHREADED)
assert.equal(sta.apartmentType, runtime.RO_INIT_SINGLETHREADED)
assert.equal(sta.disposed, false)
sta.dispose()
assert.equal(sta.disposed, true)

// Teardown guard: leaving the final managed apartment fails closed while a cancelled
// async operation on this thread is still winding down, and succeeds once settled.
if (typeof native.TestSlowCancelResource === 'function') {
  const apt = runtime.enterRoApartment(runtime.RO_INIT_MULTITHREADED)
  const resource = new native.TestSlowCancelResource()
  const handle = resource.startOperation({
    mode: 'ignore_cancel',
    agile: true,
    progressIntervalMs: 5,
    resultText: 'apt-drain-ok',
  })
  const op = handle.takeValue()
  const probe = handle.takeProbe()
  const promise = op.toPromise()
  op.cancel({ force: true })
  await assert.rejects(promise, (error) => error.code === 'ERR_WINRT_CANCELED')

  assert.throws(() => apt.dispose(), /cancelled WinRT async operation/)
  assert.equal(apt.disposed, false)

  probe.releaseHung()
  assert.equal(await op.waitTerminal(5000), true)
  apt.dispose()
  assert.equal(apt.disposed, true)
  resource.close()
  assert.equal(resource.closedWhileActive, false)
  op.release()
}

if (typeof native.winrtImplementationTestInvokeAsyncHandlerForeign === 'function') {
  const apt = runtime.enterRoApartment(1)
  const iid = runtime.WinGuid.parse('a4ed5c81-76c9-40bd-8be6-b1d90fb20ae7')
  const status = await new Promise((resolve) => {
    const delegate = runtime.DynWinRtDelegate.create(
      iid,
      [runtime.DynWinRtType.object(), runtime.DynWinRtType.i32()],
      (_sender, value) => resolve(value),
    )
    native.winrtImplementationTestInvokeAsyncHandlerForeign(delegate.toValue(), iid, 1)
  })
  assert.equal(status.toNumber(), 1)
  apt.dispose()
  assert.equal(status.isNull(), true)
}

console.log('ro-apartment-ok')
