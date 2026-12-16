// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { once } from 'node:events'
import { createRequire } from 'node:module'
import { setImmediate as tick } from 'node:timers/promises'
import { Worker } from 'node:worker_threads'

const runtimePath = process.env.DYNWINRT_TEST_RUNTIME
const runtime = createRequire(import.meta.url)(runtimePath)
const {
  DynWinRtInterfacePlan: Plan,
  DynWinRtMethodSig: MethodSig,
  DynWinRtStruct: Struct,
  DynWinRtType: Type,
  TestComposablePanelFixture,
} = runtime
runtime.roInitialize(Number(process.argv[3] ?? 1))

const mode = process.argv[2]
const sizeType = Type.structType('Windows.Foundation.Size', [Type.f32(), Type.f32()])
const i32Array = Type.arrayType(Type.i32())
const factoryType = Type.registerInterface('Tests.IPanelFactory', TestComposablePanelFixture.iidFactory())
  .addMethod('CreateInstance', new MethodSig().addIn(Type.object()).addOut(Type.object()).addOut(Type.object()))

const overridesPlan = Plan.create('Tests.IPanelOverrides', Type.interface(TestComposablePanelFixture.iidOverrides()), [
  { name: 'MeasureOverride', vtableIndex: 6, signature: new MethodSig().addIn(sizeType).addOut(sizeType) },
  { name: 'ArrangeOverride', vtableIndex: 7, signature: new MethodSig().addIn(sizeType).addOut(sizeType) },
  { name: 'OnApplyTemplate', vtableIndex: 8, signature: new MethodSig() },
  {
    name: 'GoToElementStateCore',
    vtableIndex: 9,
    signature: new MethodSig().addIn(Type.hstring()).addIn(Type.boolType()).addOut(Type.boolType()),
  },
  { name: 'Reserved10', vtableIndex: 10, signature: new MethodSig().addOut(Type.i32()) },
  { name: 'Reserved11', vtableIndex: 11, signature: new MethodSig().addOut(Type.i32()) },
  { name: 'Reserved12', vtableIndex: 12, signature: new MethodSig().addOut(Type.i32()) },
  { name: 'Reserved13', vtableIndex: 13, signature: new MethodSig().addOut(Type.i32()) },
  { name: 'Reserved14', vtableIndex: 14, signature: new MethodSig().addOut(Type.i32()) },
  {
    name: 'FormatAtSlot15',
    vtableIndex: 15,
    signature: new MethodSig().addIn(Type.i32()).addIn(Type.hstring()).addOut(Type.hstring()),
  },
  { name: 'TransformArray', vtableIndex: 16, signature: new MethodSig().addIn(i32Array).addOut(i32Array) },
  { name: 'EchoObject', vtableIndex: 17, signature: new MethodSig().addIn(Type.object()).addOut(Type.object()) },
  {
    name: 'FillAndSplit',
    vtableIndex: 18,
    signature: new MethodSig().addOut(Type.i32()).addOutFill(i32Array).addIn(Type.i32()).addOut(Type.boolType()),
  },
])

const stats = () => runtime.winrtCompositionTestStats()

async function collect(reference) {
  for (let i = 0; i < 100; i++) {
    await tick()
    global.gc()
    await tick()
    if (reference.deref() === undefined) return true
  }
  return false
}

if (mode === 'worker-teardown') {
  const before = stats()
  for (const terminate of [false, true]) {
    const worker = new Worker(new URL('./winrt-composition-worker.mjs', import.meta.url), {
      workerData: { runtimePath, terminate },
    })
    const exited = once(worker, 'exit')
    const [message] = await once(worker, 'message')
    assert.equal(message, 'retained')
    if (terminate) await worker.terminate()
    await exited

    const hr = runtime.winrtCompositionTestTriggerApplyTemplate(false)
    assert.ok(
      hr === (0x8001010e | 0) || hr === (0x80000013 | 0),
      `stale worker override must fail closed with RPC_E_WRONG_THREAD or RO_E_CLOSED, got ${hr}`,
    )
    runtime.winrtCompositionTestReleaseRetained(true)
  }
  assert.equal(stats().liveControls, 0)
  assert.equal(stats().environmentDisconnects, before.environmentDisconnects + 2)
  assert.equal(stats().finalizedCallbacks, before.finalizedCallbacks + 2)
} else if (mode === 'cycle-dispose') {
  const fixture = new TestComposablePanelFixture(true, false)
  function createCyclic() {
    const wrapper = {}
    const { value, owner } = factoryType
      .method(6)
      .invokeComposed(
        fixture.factory(),
        [],
        0,
        0,
        1,
        false,
        [{ plan: overridesPlan, overriddenSlots: [8] }],
        () => {
          void wrapper._obj
          return []
        },
      )
    wrapper._obj = value
    wrapper.owner = owner
    return { wrapper: new WeakRef(wrapper), owner: new WeakRef(owner) }
  }
  const refs = createCyclic()
  for (let i = 0; i < 5; i++) {
    await tick()
    global.gc()
  }
  assert.notEqual(refs.wrapper.deref(), undefined, 'cyclic wrapper+DynamicOuter stays alive until dispose')
  assert.equal(stats().liveControls, 1)
  refs.wrapper.deref().owner.dispose()
  refs.wrapper.deref()._obj.release()
  assert.equal(fixture.innerDrops, 1)
  assert.equal(await collect(refs.wrapper), true, 'dispose breaks cross-runtime JS<->DynamicOuter cycle')
  assert.equal(await collect(refs.owner), true)
  assert.equal(stats().liveControls, 0)
} else if (mode === 'apartment-drain') {
  const fixture = new TestComposablePanelFixture(true, false)
  const { value, owner } = factoryType.method(6).invokeComposed(
    fixture.factory(), [], 0, 0, 1, false, [{ plan: overridesPlan, overriddenSlots: [8] }], () => [],
  )
  assert.equal(owner.isClosed, false)
  runtime.roUninitialize()
  assert.equal(owner.isClosed, true)
  assert.equal(value.isNull(), true)
  assert.equal(fixture.innerDrops, 1)
  assert.equal(stats().liveControls, 0)
} else if (mode === 'natural-exit') {
  // Undisposed DynamicOuter with weak cleanup TSFN must NOT hang Node's event loop on natural exit.
  const fixture = new TestComposablePanelFixture(true, false)
  globalThis.retainedComposed = factoryType
    .method(6)
    .invokeComposed(
      fixture.factory(),
      [],
      0,
      0,
      1,
      false,
      [{ plan: overridesPlan, overriddenSlots: [6] }],
      (_iface, _slot, args) => {
        const s = Struct.create(sizeType)
        s.setF32(0, args[0].asStruct().getF32(0))
        s.setF32(1, args[0].asStruct().getF32(1))
        const v = s.toValue()
        s.release()
        return [v]
      },
    )
} else if (mode === 'retention') {
  const fixture = new TestComposablePanelFixture(true, false)
  function retain() {
    const sentinel = { calls: 0 }
    const { value, owner } = factoryType
      .method(6)
      .invokeComposed(
        fixture.factory(),
        [],
        0,
        0,
        1,
        false,
        [{ plan: overridesPlan, overriddenSlots: [8] }],
        () => {
          sentinel.calls += 1
          return []
        },
      )
    runtime.winrtCompositionTestRetain(value)
    value.release()
    return { owner: new WeakRef(owner), sentinel: new WeakRef(sentinel) }
  }
  const refs = retain()
  assert.equal(await collect(refs.owner), true, 'dropping DynWinRtCompositionOwner JS wrapper must not disconnect native overrides')
  assert.notEqual(refs.sentinel.deref(), undefined)
  assert.equal(runtime.winrtCompositionTestTriggerApplyTemplate(false), 0)
  assert.equal(refs.sentinel.deref().calls, 1)
  assert.equal(runtime.winrtCompositionTestTriggerApplyTemplate(true), 0x8001010e | 0)
  runtime.winrtCompositionTestReleaseRetained(true)
  assert.equal(fixture.innerDrops, 1)
  assert.equal(await collect(refs.sentinel), true, 'foreign COM release finalizes cleanup TSFN on owner thread')
  assert.equal(stats().liveControls, 0)
} else {
  throw new Error(`Unknown composition child mode: ${mode}`)
}
console.log(`winrt-composition-${mode}-ok`)
