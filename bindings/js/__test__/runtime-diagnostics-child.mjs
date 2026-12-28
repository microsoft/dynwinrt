// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import * as rt from '../dist/winrt.js'
import * as com from '../dist/com-abi.js'
import { DynWin32, DynWin32Function } from '../dist/win32-abi.js'
import { DynWin32MessageWindow } from '../dist/win32.js'
import { createWinrtSupport } from '../dist/winrt-support-v1.mjs'
import { createWinrtSupport as createEsmSupport } from '../dist/winrt-support-v1.esm.mjs'
import { registerTestComI32SinkInterface } from './tsfn-com-sink-helpers.mjs'

const { getRuntimeDiagnostics: snapshot, DynWinRtType: Type, DynWinRtValue: Value, DynWinRtMethodSig: Sig } = rt
const baseline = snapshot()
assert.deepEqual(Object.keys(baseline), ['thread', 'winrt', 'com', 'win32'])
assert.ok(Object.isFrozen(baseline))
for (const section of Object.values(baseline)) {
  assert.ok(Object.isFrozen(section))
  for (const count of Object.values(section)) assert.equal(count, 0)
}
assert.throws(() => {
  baseline.thread.managedApartmentDepth = 3
}, TypeError)
for (const name of ['thread', 'values', 'cachedActivationFactories']) {
  let calls = 0
  Object.defineProperty(Object.prototype, name, {
    configurable: true,
    set() {
      calls++
    },
  })
  let result
  try {
    result = snapshot()
  } finally {
    delete Object.prototype[name]
  }
  assert.equal(calls, 0)
  assert.deepEqual(result, baseline)
}

const apartment = rt.enterRoApartment(1)
const nested = com.enterComApartment(1)
rt.roInitialize(1)
com.initializeCom(1)
assert.deepEqual(snapshot().thread, {
  ...baseline.thread,
  managedApartmentDepth: 4,
  manualWinrtApartmentDepth: 1,
  manualComApartmentDepth: 1,
})
com.coUninitialize()
rt.roUninitialize()
assert.equal(snapshot().thread.managedApartmentDepth, 2)

const a = createWinrtSupport(rt, 1)
const b = createEsmSupport(rt, 1)
await a.withProjectedLifetimeScope(async () => {
  assert.equal(snapshot().thread.activeProjectedScopes, 1)
  await Promise.resolve()
  const inner = b.createProjectedLifetimeScope()
  assert.equal(snapshot().thread.activeProjectedScopes, 2)
  inner.dispose()
  inner.dispose()
  assert.equal(snapshot().thread.activeProjectedScopes, 1)
})
assert.equal(snapshot().thread.activeProjectedScopes, 0)

const scalar = Value.i32(42)
const tokenType = Type.structType('Windows.Foundation.EventRegistrationToken', [Type.i64()])
const struct = rt.DynWinRtStruct.create(tokenType)
const token = struct.toValue()
const array = rt.DynWinRtArray.fromI32Values([1, 2])
assert.deepEqual(snapshot().winrt, { ...baseline.winrt, values: 2, structs: 1, eventTokens: 1, arrays: 1 })
for (const payload of [scalar, struct, token, array]) {
  payload.release()
  payload.release()
}
assert.deepEqual(snapshot().winrt, baseline.winrt)

const mallocIid = rt.WinGuid.parse('00000002-0000-0000-c000-000000000046')
const source = com.DynCom.coGetMalloc()
const cast = source.cast(mallocIid)
source.release()
assert.deepEqual(snapshot().com, { ...baseline.com, values: 1, references: 1 })
assert.equal(snapshot().winrt.values, 0)
const clone = rt.unwrapNativeValue(cast)
cast.release()
assert.deepEqual(snapshot().com, { ...baseline.com, values: 1, references: 1 })
assert.equal(snapshot().winrt.values, 0)
clone.release()
assert.deepEqual(snapshot().com, baseline.com)

const delegate = rt.DynWinRtDelegate.create(rt.WinGuid.parse('45396ba0-cd24-42d4-9685-6863e032d69d'), [], () => {})
const alias = delegate.toValue()
delegate.release()
assert.equal(snapshot().winrt.delegates, 1)
alias.release()
assert.equal(snapshot().winrt.delegates, 0)

const iid = rt.WinGuid.parse('fbc4dd2b-245b-11e4-af98-689423260cf8')
const factory = Value._cachedActivationFactory('Windows.Foundation.MemoryBuffer', iid)
const buffer = new Sig().addIn(Type.u32()).addOut(Type.object()).bindSlot(6).invoke(factory, [16])
assert.equal(snapshot().thread.cachedActivationFactories, 1)
assert.throws(
  () =>
    buffer.withByteView(() => {
      assert.equal(snapshot().winrt.memoryBufferPins, 1)
      throw new Error('leave view')
    }),
  /leave view/,
)
assert.equal(snapshot().winrt.memoryBufferPins, 0)
buffer.release()

const storage = Value._cachedActivationFactory(
  'Windows.Storage.StorageFile',
  rt.WinGuid.parse('5984c710-daf2-43c8-8bb4-a4d3eacfd03f'),
)
const fileType = Type.runtimeClass(
  'Windows.Storage.StorageFile',
  Type.interface(rt.WinGuid.parse('fa3f6186-4214-428c-a64c-14c9ac7315ea')),
)
const asyncType = Type.iAsyncOperation(fileType)
const getFile = (resultType) =>
  new Sig().addIn(Type.hstring()).addOut(resultType).bindSlot(6).invoke(storage, [process.execPath])
for (const project of [false, true]) {
  const before = snapshot()
  const raw = getFile(project ? Type.object() : asyncType)
  const operation = project ? com.DynCom.projectWinRtAsync(raw, asyncType) : raw
  if (project) raw.release()
  assert.equal(snapshot().winrt.asyncOperations, 1)
  assert.equal(snapshot().com.values, 0)
  const file = await operation.toPromise()
  assert.equal(snapshot().winrt.asyncPendingWaits, 0)
  assert.equal(snapshot().winrt.asyncOperations, 1)
  assert.equal(snapshot().com.values, 0)
  file.release()
  operation.release()
  assert.deepEqual(snapshot().winrt, before.winrt)
  assert.deepEqual(snapshot().com, before.com)
}

const variant = com.DynComVariant.i32(10)
const safeArray = com.DynComSafeArray.i32([1, 2])
const carrier = com.DynCom.variant(variant)
const sink = com.DynCom.createIUnknownSinkHandle(registerTestComI32SinkInterface(com), () => 0)
assert.deepEqual(snapshot().com, { ...baseline.com, values: 2, references: 1, variants: 1, safeArrays: 1, sinks: 1 })
assert.throws(() => com.DynCom.takeSafeArray(carrier))
assert.equal(snapshot().com.values, 2)
const taken = com.DynCom.takeVariant(carrier)
assert.equal(snapshot().com.values, 1)
assert.equal(snapshot().com.variants, 2)
taken.release()
carrier.release()
safeArray.release()
const sinkView = sink.toValue()
sink.release()
assert.equal(snapshot().com.sinks, 1)
sink.disconnect()
assert.equal(snapshot().com.sinks, 0)
sinkView.release()
sink.dispose()
sink.dispose()
assert.deepEqual(snapshot().com, { ...baseline.com, variants: 1 })

const allocator = com.DynCom.coGetMalloc()
const alloc = com.DynCom.registerIUnknownInterface('IMalloc', mallocIid)
  .addMethodAt(3, 'Alloc', new com.DynComMethodSig().addIn(com.DynCom.usizeType()).returns(com.DynCom.pointerType()))
  .method(3)
const size = com.DynCom.usize(16n)
const result = alloc.invoke(allocator, [size])
const memory = com.DynCom.takeMallocAllocation(allocator, result)
size.release()
allocator.release()
assert.deepEqual(snapshot().com, { ...baseline.com, variants: 1, allocations: 1 })
memory.release()
memory.release()
assert.equal(snapshot().com.allocations, 0)

const strings = rt.DynWinRtArray.fromStringValues(['a'])
nested.dispose()
assert.equal(snapshot().thread.managedApartmentDepth, 1)
assert.ok(snapshot().thread.apartmentOwnersLive > 0)
assert.equal(snapshot().thread.cachedActivationFactories, 2)
assert.equal(factory.isNull(), false)
apartment.dispose()
assert.equal(factory.isNull(), true)
assert.equal(strings.len(), 0)
assert.deepEqual(snapshot(), baseline)
variant.release()
strings.release()

const event = DynWin32Function.bind({
  dll: 'kernel32.dll',
  entryPoint: 'CreateEventW',
  returnType: 'handle',
  returnCleanup: 'closeHandle',
  successRule: 'nonnull',
  parameters: [
    { type: 'pointer', direction: 'in', nullable: true },
    { type: 'bool32', direction: 'in' },
    { type: 'bool32', direction: 'in' },
    { type: 'pointer', direction: 'in', nullable: true },
  ],
}).invoke([null, true, false, null])
const handle = DynWin32.toResource(event.returnValue)
const window = new DynWin32MessageWindow(() => {})
try {
  assert.deepEqual(snapshot().win32, { ...baseline.win32, resources: 1, messageWindows: 1 })
  DynWin32.toResource(DynWin32.handle(handle)).close()
  assert.equal(snapshot().win32.resources, 0)
} finally {
  handle.close()
  window.close()
}
assert.deepEqual(snapshot(), baseline)

const allocation = DynWin32Function.bind({
  dll: 'ole32.dll',
  entryPoint: 'CoTaskMemAlloc',
  parameters: [{ type: process.arch === 'ia32' ? 'u32' : 'u64', direction: 'in' }],
  returnType: 'pointer',
  returnCleanup: 'coTaskMemFree',
  successRule: 'nonnull',
}).invoke([16])
const owner = DynWin32.toResource(allocation.returnValue)
try {
  assert.deepEqual(snapshot().win32, { ...baseline.win32, resources: 1, allocations: 1 })
} finally {
  owner.close()
}

// A snapshot must neither retain a weak registration nor compact/drain its table.
const gcApartment = rt.enterRoApartment(1)
Value.hstring('finalizer only')
assert.equal(snapshot().winrt.values, 1)
// Abandon a scope in a different async context, not the context doing GC.
await new Promise((resolve) => {
  setImmediate(() => {
    a.createProjectedLifetimeScope()
    assert.equal(snapshot().thread.activeProjectedScopes, 1)
    resolve()
  })
})
for (let i = 0; i < 20; i++) {
  const { apartmentOwnersLive, activeProjectedScopes } = snapshot().thread
  if (!apartmentOwnersLive && !activeProjectedScopes) break
  global.gc()
  await new Promise((resolve) => setImmediate(resolve))
}
assert.equal(snapshot().thread.apartmentOwnersLive, 0)
assert.equal(snapshot().thread.activeProjectedScopes, 0)
assert.deepEqual(snapshot().winrt, baseline.winrt)
gcApartment.dispose()
assert.deepEqual(snapshot(), baseline)
console.log('runtime-diagnostics-ok')
