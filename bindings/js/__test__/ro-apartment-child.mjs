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
    assert.match(error.message, /thread is already initialized with a different COM\/WinRT apartment model/)
    assert.match(error.message, /dedicated worker thread/)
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

{
  const apt = runtime.enterRoApartment(runtime.RO_INIT_MULTITHREADED)
  const raw = runtime.DynWinRtValue.fromBuffer(Buffer.from([7]))
  const projected = {
    get _obj() {
      assert.throws(() => apt.dispose(), /active native call/)
      return raw
    },
  }
  assert.equal(runtime.withByteView(projected, (view) => view[0]), 7)
  raw.release()
  apt.dispose()
}

for (const mode of [0, 1]) {
  const apt = runtime.enterRoApartment(mode)
  const { DynWinRtStruct: Struct, DynWinRtType: T, DynWinRtValue: V } = runtime
  const inner = T.structType('Tests.ObjectFields', [T.object(), T.object()])
  const outer = T.structType('Tests.NestedFields', [inner, T.hstring(), T.u8()])
  const source = V.fromBuffer(Buffer.from([7]))
  const projected = {
    get _obj() {
      assert.throws(() => apt.dispose(), /active native call/)
      return source
    },
  }
  assert.throws(() => Struct.fromFields(outer, [[projected, null], 'partial', 256]), /field 2/)
  const unsupported = T.interface(runtime.WinGuid.parse('e451882c-72b6-4e78-8c41-f8f90797b570'))
  const checked = T.structType('Tests.CheckedFields', [T.hstring(), T.object(), unsupported])
  assert.throws(() => Struct.fromFields(checked, ['partial', source, source]), /field 2/)
  const holder = Struct.fromFields(outer, [[projected, null], 'ok', 1])
  source.release()
  assert.throws(() => Struct.fromFields(inner, [source, null]), /field 0.*released/)
  const value = holder.toValue()
  const [[a, nil]] = holder.toFields()
  const [[b]] = value.toStructFields()
  assert.equal(nil.isNull(), true)
  assert.equal(runtime.withByteView(a, (view) => view[0]), 7)
  assert.equal(runtime.sameWinrtObject(a, b), true)
  apt.dispose()
  assert.equal(holder.isReleased(), true)
  for (const item of [value, a, b]) assert.equal(item.isNull(), true)
}

{
  const apt = runtime.enterRoApartment(1)
  const iid = runtime.WinGuid.parse('96369f54-8eb6-48f0-abce-c1b211e627c3')
  const signature = new runtime.DynWinRtMethodSig().addOut(runtime.DynWinRtType.hstring())
  const type = runtime.DynWinRtType.registerInterface('Windows.Foundation.IStringable', iid).addMethod('ToString', signature)
  const plan = runtime.DynWinRtInterfacePlan.create('Windows.Foundation.IStringable', type, [
    { name: 'ToString', vtableIndex: 6, signature },
  ])
  let failure
  const owner = runtime.DynWinRtImplementation.create([plan], () => {
    runtime.enterRoApartment(1).dispose()
    try {
      apt.dispose()
    } catch (error) {
      failure = error
    }
    return [runtime.DynWinRtValue.hstring('still active')]
  })
  const value = owner.toValue()
  assert.equal(type.method(6).getStringOnIid(value, iid), 'still active')
  assert.match(failure?.message, /synchronous native callback/)
  assert.equal(apt.disposed, false)
  assert.equal(owner.isClosed, false)
  apt.dispose()
  assert.equal(owner.isClosed, true)
  assert.equal(value.isNull(), true)
}

if (typeof native.tsfnTestRetainElementFactory === 'function') {
  const apt = runtime.enterRoApartment(1)
  const iid = runtime.WinGuid.parse('00000000-0000-0000-c000-000000000046')
  const arg = () => runtime.DynWinRtValue.activationFactory('Windows.Foundation.Uri')
  let failure
  const factory = runtime.DynWinRtElementFactory.create(iid, value => value, () => {
    try {
      apt.dispose()
    } catch (error) {
      failure = error
    }
  })
  native.tsfnTestRetainElementFactory(factory)
  try {
    assert.equal(native.tsfnTestInvokeRetainedElementFactoryRecycle(arg()), 0)
    assert.match(failure?.message, /synchronous native callback/)
    assert.equal(apt.disposed, false)
    apt.dispose()
    const next = runtime.enterRoApartment(1)
    const closed = 0x80000013 | 0
    assert.equal(native.tsfnTestInvokeRetainedElementFactoryRecycle(arg()), closed)
    assert.equal(native.tsfnTestInvokeRetainedElementFactoryGet(arg()), closed)
    next.dispose()
  } finally {
    native.tsfnTestReleaseRetainedElementFactory(false)
  }
}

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
