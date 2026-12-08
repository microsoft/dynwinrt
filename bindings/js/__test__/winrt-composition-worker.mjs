// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import { createRequire } from 'node:module'
import { parentPort, workerData } from 'node:worker_threads'

const runtime = createRequire(import.meta.url)(workerData.runtimePath)
runtime.roInitialize(1)

const {
  DynWinRtInterfacePlan: Plan,
  DynWinRtMethodSig: MethodSig,
  DynWinRtType: Type,
  TestComposablePanelFixture,
} = runtime

const fixture = new TestComposablePanelFixture(true, true)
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

const { value } = factoryType
  .method(6)
  .invokeComposed(
    fixture.factory(),
    [],
    0,
    0,
    1,
    false,
    [{ plan: overridesPlan, overriddenSlots: [8] }],
    (_iface, _slot, _args) => [],
  )

runtime.winrtCompositionTestRetain(value)
value.release()
parentPort.postMessage('retained')
if (workerData.terminate) {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 10_000)
}
